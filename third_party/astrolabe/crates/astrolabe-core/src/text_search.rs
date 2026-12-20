//! Parallel line search over plain text files, built on ripgrep's crates
//! (`grep-regex` + `grep-searcher`) and `rayon`.
//!
//! Used for files that are scanned but not in the code graph (docs,
//! config, SQL, templates, unsupported languages). Semantics match the
//! in-memory `search_code` path: one line = one match, literal queries are
//! escaped, and the caller picks case sensitivity.
//!
//! - **Encoding**: UTF-8 is searched as-is. UTF-16 (BOM) and other non-UTF-8
//!   text (GBK, Shift-JIS, Latin-1 …) are transcoded via
//!   [`crate::text::decode_source`] before matching.
//! - **Binary**: a NUL byte stops the search of that file.
//! - **Size**: files larger than `max_file_bytes` at search time are skipped
//!   (the scanner already gates admission; this covers files that grew).
//! - **Order**: results come back in input-path order, so output is
//!   deterministic despite the parallel search.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use grep_matcher::LineTerminator;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{sinks, BinaryDetection, SearcherBuilder};
use rayon::prelude::*;

/// One matching line: 1-based line number and the line without its
/// terminator.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextHit {
    pub line: u64,
    pub text: String,
}

/// Compile a line matcher. `regex == false` escapes `query`.
pub fn build_matcher(
    query: &str,
    regex: bool,
    case_sensitive: bool,
) -> Result<RegexMatcher, grep_regex::Error> {
    let pattern = if regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    RegexMatcherBuilder::new()
        .case_insensitive(!case_sensitive)
        // `$` must match before `\r\n`, like `str::lines` in the cached path.
        .crlf(true)
        .build(&pattern)
}

/// Search `paths` (repo-relative, `/`-separated) under `root` in parallel.
/// Returns `(index into paths, hits)` for files with at least one hit, in
/// input order. Unreadable, binary or oversized files are skipped.
pub fn search_files<P: AsRef<str> + Sync>(
    root: &Path,
    paths: &[P],
    matcher: &RegexMatcher,
    max_file_bytes: u64,
) -> Vec<(usize, Vec<TextHit>)> {
    search_files_opts(root, paths, matcher, max_file_bytes, true)
}

/// Outcome of a cancellable / deadline-bounded parallel text search.
#[derive(Debug, Clone)]
pub struct TextSearchOutcome {
    pub hits: Vec<(usize, Vec<TextHit>)>,
    pub cancelled: bool,
    pub timed_out: bool,
}

/// Like [`search_files`]; with `keep_text == false` hits carry only the line
/// number (`text` is empty), so count-only callers never copy matched lines.
pub fn search_files_opts<P: AsRef<str> + Sync>(
    root: &Path,
    paths: &[P],
    matcher: &RegexMatcher,
    max_file_bytes: u64,
    keep_text: bool,
) -> Vec<(usize, Vec<TextHit>)> {
    paths
        .par_iter()
        .enumerate()
        .filter_map(|(idx, rel)| {
            let hits = search_one(&root.join(rel.as_ref()), matcher, max_file_bytes, keep_text);
            (!hits.is_empty()).then_some((idx, hits))
        })
        .collect()
}

/// Like [`search_files_opts`], with cooperative cancellation and an optional
/// deadline checked before touching each file.
///
/// Preserves input-path order in [`TextSearchOutcome::hits`]. When aborted,
/// remaining items short-circuit immediately without invoking `metadata` or
/// `read`.
pub fn search_files_cancellable<P: AsRef<str> + Sync>(
    root: &Path,
    paths: &[P],
    matcher: &RegexMatcher,
    max_file_bytes: u64,
    keep_text: bool,
    deadline: Option<Instant>,
    cancel: Option<&AtomicBool>,
) -> TextSearchOutcome {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return TextSearchOutcome {
            hits: Vec::new(),
            cancelled: true,
            timed_out: false,
        };
    }
    if deadline.is_some_and(|d| Instant::now() >= d) {
        return TextSearchOutcome {
            hits: Vec::new(),
            cancelled: false,
            timed_out: true,
        };
    }

    let cancelled_flag = AtomicBool::new(false);
    let timed_out_flag = AtomicBool::new(false);

    let hits = paths
        .par_iter()
        .enumerate()
        .filter_map(|(idx, rel)| {
            if cancelled_flag.load(Ordering::Relaxed) || timed_out_flag.load(Ordering::Relaxed) {
                return None;
            }
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                cancelled_flag.store(true, Ordering::Relaxed);
                return None;
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                timed_out_flag.store(true, Ordering::Relaxed);
                return None;
            }
            let file_hits =
                search_one(&root.join(rel.as_ref()), matcher, max_file_bytes, keep_text);
            (!file_hits.is_empty()).then_some((idx, file_hits))
        })
        .collect();

    TextSearchOutcome {
        hits,
        cancelled: cancelled_flag.load(Ordering::Relaxed),
        timed_out: timed_out_flag.load(Ordering::Relaxed),
    }
}

/// Longest line kept whole; longer lines (minified bundles, base64, lockfiles)
/// are cut to a window around the first match before being copied.
const MAX_HIT_LINE_BYTES: usize = 4096;

fn clip_long_line<'a>(matcher: &RegexMatcher, line: &'a str) -> &'a str {
    use grep_matcher::Matcher;
    if line.len() <= MAX_HIT_LINE_BYTES {
        return line;
    }
    let at = matcher
        .find(line.as_bytes())
        .ok()
        .flatten()
        .map_or(0, |m| m.start());
    let mut start = at.saturating_sub(MAX_HIT_LINE_BYTES / 2);
    let mut end = (start + MAX_HIT_LINE_BYTES).min(line.len());
    start = end.saturating_sub(MAX_HIT_LINE_BYTES).min(start);
    while !line.is_char_boundary(start) {
        start += 1;
    }
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    &line[start..end]
}

fn search_one(
    path: &Path,
    matcher: &RegexMatcher,
    max_file_bytes: u64,
    keep_text: bool,
) -> Vec<TextHit> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= max_file_bytes => {}
        _ => return Vec::new(),
    }
    let Ok(mut bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    // UTF-16 BOM files contain NULs by design; everything else with a NUL is
    // binary. Non-UTF-8 text (GBK, Shift-JIS, Latin-1 …) is detected and
    // transcoded instead of being searched as lossy bytes.
    let utf16_bom = bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]);
    let decoded: Option<String> = if utf16_bom || std::str::from_utf8(&bytes).is_err() {
        if !utf16_bom && bytes.contains(&0) {
            return Vec::new();
        }
        Some(crate::text::decode_source(std::mem::take(&mut bytes)))
    } else {
        None
    };
    if decoded.is_none() {
        // Classic-Mac `\r`-only files: same normalization as `decode_source`.
        crate::text::normalize_lone_cr_bytes(&mut bytes);
    }
    let haystack: &[u8] = match &decoded {
        Some(text) => text.as_bytes(),
        None => &bytes,
    };
    let mut searcher = SearcherBuilder::new()
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .line_terminator(LineTerminator::crlf())
        .line_number(true)
        .build();
    let mut hits = Vec::new();
    let result = searcher.search_slice(
        matcher,
        haystack,
        sinks::Lossy(|line, text| {
            let text = if keep_text {
                clip_long_line(matcher, text.trim_end_matches(['\n', '\r'])).to_string()
            } else {
                String::new()
            };
            hits.push(TextHit { line, text });
            Ok(true)
        }),
    );
    if result.is_err() {
        return Vec::new();
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "astrolabe-text-search-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn lone_cr_file_has_real_line_numbers() {
        let d = tmp();
        std::fs::write(d.join("old.txt"), "one\rhello two\rthree\rhello four\r").unwrap();
        let m = build_matcher("hello", false, false).unwrap();
        let got = search_files(&d, &["old.txt"], &m, 100);
        let lines: Vec<(usize, &str)> = got[0]
            .1
            .iter()
            .map(|h| (h.line as usize, h.text.as_str()))
            .collect();
        assert_eq!(lines, vec![(2, "hello two"), (4, "hello four")]);
    }

    #[test]
    fn literal_regex_case_binary_size_and_encoding() {
        let d = tmp();
        std::fs::write(d.join("a.md"), "Hello World\nfoo.bar\r\nhello again\n").unwrap();
        std::fs::write(d.join("bin.dat"), b"hello\0world\n").unwrap();
        std::fs::write(d.join("big.txt"), "hello\n".repeat(100)).unwrap();
        // UTF-16LE with BOM.
        let mut utf16 = vec![0xFF, 0xFE];
        for u in "x\nhello utf16\n".encode_utf16() {
            utf16.extend_from_slice(&u.to_le_bytes());
        }
        std::fs::write(d.join("u16.txt"), utf16).unwrap();
        // GBK bytes are transcoded, not dropped or searched as mojibake.
        let (gbk, _, _) = encoding_rs::GBK.encode("hello 你好，这是中文注释\n");
        std::fs::write(d.join("gbk.txt"), &gbk).unwrap();
        let paths = [
            "a.md",
            "bin.dat",
            "big.txt",
            "u16.txt",
            "gbk.txt",
            "missing.txt",
        ];

        let m = build_matcher("hello", false, false).unwrap();
        let got = search_files(&d, &paths, &m, 100);
        let idx: Vec<usize> = got.iter().map(|(i, _)| *i).collect();
        assert_eq!(idx, vec![0, 3, 4], "{got:?}");
        assert_eq!(
            got[0].1,
            vec![
                TextHit {
                    line: 1,
                    text: "Hello World".into()
                },
                TextHit {
                    line: 3,
                    text: "hello again".into()
                },
            ]
        );
        assert_eq!(got[1].1[0].text, "hello utf16");
        assert_eq!(got[1].1[0].line, 2);

        // Case-sensitive literal.
        let m = build_matcher("Hello", false, true).unwrap();
        let got = search_files(&d, &["a.md"], &m, 100);
        assert_eq!(got[0].1.len(), 1);
        // Literal dot is escaped; regex dot is not.
        let m = build_matcher("foo.bar", false, true).unwrap();
        assert_eq!(search_files(&d, &["a.md"], &m, 100)[0].1[0].text, "foo.bar");
        let m = build_matcher("foo.ba", false, true).unwrap();
        assert_eq!(search_files(&d, &["a.md"], &m, 100).len(), 1);
        let m = build_matcher("f.o\\.bar$", true, true).unwrap();
        assert_eq!(search_files(&d, &["a.md"], &m, 100).len(), 1);
        let m = build_matcher("你好", false, true).unwrap();
        let got = search_files(&d, &["gbk.txt"], &m, 100);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].1[0].text.contains("你好"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn count_mode_keeps_lines_but_not_text() {
        let d = tmp();
        std::fs::write(d.join("a.md"), "x\nhello\n".repeat(3)).unwrap();
        let m = build_matcher("hello", false, true).unwrap();
        let got = search_files_opts(&d, &["a.md"], &m, 1000, false);
        let lines: Vec<u64> = got[0].1.iter().map(|h| h.line).collect();
        assert_eq!(lines, vec![2, 4, 6]);
        assert!(got[0].1.iter().all(|h| h.text.is_empty()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn overlong_lines_are_clipped_around_the_match() {
        let d = tmp();
        let long = format!("{}NEEDLE{}", "中".repeat(20_000), "x".repeat(20_000));
        std::fs::write(d.join("min.js"), format!("{long}\nshort NEEDLE\n")).unwrap();
        let m = build_matcher("NEEDLE", false, true).unwrap();
        let got = search_files(&d, &["min.js"], &m, 10_000_000);
        let hits = &got[0].1;
        assert_eq!(hits.len(), 2);
        assert!(
            hits[0].text.len() <= MAX_HIT_LINE_BYTES,
            "{}",
            hits[0].text.len()
        );
        assert!(hits[0].text.contains("NEEDLE"));
        assert_eq!(hits[1].text, "short NEEDLE");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cancellable_normal_match_and_order_preservation() {
        let d = tmp();
        std::fs::write(d.join("z.txt"), "first NEEDLE\nother\n").unwrap();
        std::fs::write(d.join("no_match.txt"), "nothing here\n").unwrap();
        std::fs::write(d.join("a.txt"), "line1\nsecond NEEDLE\n").unwrap();
        std::fs::write(d.join("bin.dat"), b"NEEDLE\0binary\n").unwrap();
        std::fs::write(d.join("m.txt"), "third NEEDLE\n").unwrap();

        let paths = ["z.txt", "no_match.txt", "a.txt", "bin.dat", "m.txt"];
        let m = build_matcher("NEEDLE", false, true).unwrap();
        let out = search_files_cancellable(&d, &paths, &m, 1024, true, None, None);

        assert!(!out.cancelled);
        assert!(!out.timed_out);
        let idx: Vec<usize> = out.hits.iter().map(|(i, _)| *i).collect();
        assert_eq!(idx, vec![0, 2, 4]);
        assert_eq!(
            out.hits[0].1,
            vec![TextHit {
                line: 1,
                text: "first NEEDLE".into(),
            }]
        );
        assert_eq!(
            out.hits[1].1,
            vec![TextHit {
                line: 2,
                text: "second NEEDLE".into(),
            }]
        );
        assert_eq!(
            out.hits[2].1,
            vec![TextHit {
                line: 1,
                text: "third NEEDLE".into(),
            }]
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cancellable_keep_text_false() {
        let d = tmp();
        std::fs::write(d.join("a.md"), "x\nhello\n".repeat(3)).unwrap();
        let m = build_matcher("hello", false, true).unwrap();
        let out = search_files_cancellable(&d, &["a.md"], &m, 1024, false, None, None);

        assert!(!out.cancelled);
        assert!(!out.timed_out);
        assert_eq!(out.hits.len(), 1);
        let lines: Vec<u64> = out.hits[0].1.iter().map(|h| h.line).collect();
        assert_eq!(lines, vec![2, 4, 6]);
        assert!(out.hits[0].1.iter().all(|h| h.text.is_empty()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cancellable_pre_set_cancel_returns_empty() {
        let d = tmp();
        std::fs::write(d.join("a.txt"), "hello world\n").unwrap();
        let m = build_matcher("hello", false, true).unwrap();
        let cancel = AtomicBool::new(true);

        let out = search_files_cancellable(&d, &["a.txt"], &m, 1024, true, None, Some(&cancel));
        assert!(out.cancelled);
        assert!(!out.timed_out);
        assert!(out.hits.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cancellable_pre_expired_deadline_sets_timed_out() {
        let d = tmp();
        std::fs::write(d.join("a.txt"), "hello world\n").unwrap();
        let m = build_matcher("hello", false, true).unwrap();
        let expired = Instant::now()
            .checked_sub(std::time::Duration::from_secs(1))
            .unwrap_or_else(Instant::now);

        let out = search_files_cancellable(&d, &["a.txt"], &m, 1024, true, Some(expired), None);
        assert!(out.timed_out);
        assert!(!out.cancelled);
        assert!(out.hits.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
