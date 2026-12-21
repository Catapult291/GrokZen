//! Serena-style tiered instructions: connection prompt (L1) + full manual (L2).
//!
//! Astrolabe adopts a three-tier instruction model inspired by Serena:
//! - L1: `connection_instructions` returned in MCP server initialization (connection prompt),
//!   providing a critical bootstrap reminder plus the factual index-root header.
//! - L2: `manual` / `cc_system_prompt_override` for hosts that inject a full instruction
//!   manual (strict doctrine for Claude Code, mild advisory for other clients).
//! - L3: Detailed tool descriptions and schemas implemented by `server.rs`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const GO_LAYOUT_HINT_BUDGET: Duration = Duration::from_millis(200);
const MAX_LISTED_CHILDREN: usize = 12;

const SINGLE_REPO_INDEX_RULE: &str =
    "- The index_root in results is that path; if it is not the repo you are editing, pass index_root or do not Read those paths.";
const MULTI_PROJECT_INDEX_RULE: &str =
    "- Single-child results report index_root as that child repo; cross-child search_code reports index_root as the workspace parent with <sub-repo>/<rel> paths. Pass index_root only for a git repo outside this workspace (never pass the multi-project parent directory).";

/// Shared Cursor L1 guidance. `astrolabe setup --scope=project` renders the
/// same file into the project's `.cursor/rules/astrolabe.mdc`, so the MCP
/// instructions and the Cursor rule never drift into two hand-maintained copies.
const CURSOR_L1_TEMPLATE: &str = include_str!("../contexts/cursor-l1.md");

/// Format up to `max_listed` child repository directory names joined by `", "`,
/// appending `" and N more"` when `children.len() > max_listed`.
pub(crate) fn format_child_list(children: &[PathBuf], max_listed: usize) -> String {
    let mut out = children
        .iter()
        .take(max_listed)
        .map(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| astrolabe_core::paths::display_path(p))
        })
        .collect::<Vec<_>>()
        .join(", ");
    if children.len() > max_listed {
        let extra = children.len() - max_listed;
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&format!("and {extra} more"));
    }
    out
}

fn apply_multi_project_l1(base: &str, root_disp: &str, children: &[PathBuf]) -> String {
    let child_list = format_child_list(children, MAX_LISTED_CHILDREN);
    let header = format!(
        "Astrolabe is attached to a multi-project workspace at {root_disp} \
         (the parent directory is not indexed as one tree; all 7 tools are read-only — \
         batch independent calls in parallel in one turn)."
    );
    let block = format!(
        "Multi-project workspace ({} git sub-repos: {child_list}):\n\
         - Cross-repo search: search_code with omitted root or root=\"*\" searches across all git sub-repos (resident indexed + bounded on-disk scan); results report <sub-repo>/<rel> paths usable directly in find_symbol/find_refs/goto_def/get_diag/Read.\n\
         - Single sub-repo (indexed, symbol-aware): pass root=\"<sub-repo>\" or a path/path_filter starting with \"<sub-repo>/\" (or absolute path under it). The query string is not a routing hint. Up to 3 sub-repos stay resident at once — narrow to the relevant sub-repo instead of fanning out across every child; once 1 sub-repo is active, non-search tools default to that sole resident sub-repo.\n\
         - Non-git sibling dirs under {root_disp} are not indexed; use built-in Grep/Read for them (or pass index_root if marked with .astrolabe/project.yml).",
        children.len(),
    );
    let rest = base.split_once("\n\n").map(|(_, tail)| tail).unwrap_or("");
    let updated_rest = rest.replace(SINGLE_REPO_INDEX_RULE, MULTI_PROJECT_INDEX_RULE);
    if updated_rest.is_empty() {
        format!("{header}\n\n{block}")
    } else {
        format!("{header}\n\n{block}\n\n{updated_rest}")
    }
}

/// L1: the MCP `instructions` field. CRITICAL bootstrap + the factual
/// index-root header (中文事实段原样保留).
pub fn connection_instructions(context_name: &str, root: &Path) -> String {
    connection_instructions_for_workspace(context_name, root, &[])
}

/// Workspace-aware L1 `instructions`. When `children` is empty, single-repo
/// output is byte-for-byte identical to [`connection_instructions`]; when
/// non-empty (multi-project dispatcher mode), replaces the single-root header
/// and `index_root` rule, inserts multi-project routing guidance, and skips
/// `go_layout_hint`.
pub fn connection_instructions_for_workspace(
    context_name: &str,
    root: &Path,
    children: &[PathBuf],
) -> String {
    let root_disp = astrolabe_core::paths::display_path(root);
    // Cursor's built-in tools outrank MCP instructions, so Cursor gets the
    // shared L1 file (setup --scope=project renders it into .cursor/rules).
    // Every other context keeps the original text.
    let mut text = if context_name == "cursor" {
        CURSOR_L1_TEMPLATE
            .replace("{{INDEX_ROOT}}", &root_disp)
            .trim_end()
            .to_string()
    } else {
        format!(
            "Astrolabe provides indexed, symbol-aware code navigation for index_root: {root_disp} (all 7 tools are read-only — batch independent calls in parallel in one turn).\n\n\
             If Astrolabe tools are deferred, load all 7 in ONE ToolSearch call before Grep/Read (keeps prompt cache stable):\n\
             select:mcp__astrolabe__resolve_contx,mcp__astrolabe__search_code,mcp__astrolabe__find_symbol,mcp__astrolabe__find_refs,mcp__astrolabe__goto_def,mcp__astrolabe__get_diag,mcp__astrolabe__get_lang\n\n\
             Route by intent (1 Astrolabe call replaces multi-turn Grep + Read):\n\
             - Unfamiliar area / multi-file task -> resolve_contx (import-graph ranked files & symbols)\n\
             - Symbol definition, signature, body, or file outline (query=\"*\" + path_filter) -> find_symbol (returns bodies without full-file Read)\n\
             - Callers, usages, interface implementors, or rename checklist (dry_run_rename) -> find_refs (scope-aware; prefer over Grep for renames/refactors)\n\
             - Jump from a call/use site to its exact definition -> goto_def\n\
             - Literal/regex text search or counts (aggregate=top|dir|file, optional skip_comments/exclude; no scripts) -> search_code\n\
             - File syntax/type check ONLY when you cannot run build/tests -> get_diag (skip if build/tests pass, e.g. go test, cargo test)\n\
             - Check indexed languages, LSP readiness, or parse errors -> get_lang\n\n\
             Use built-in tools directly when appropriate:\n\
             - Read / Edit / Write: right before editing a known target file (host requires Read before Edit), for config/docs (Markdown, JSON, YAML, TOML), or for unindexed languages (empty search_code/find_symbol does not cover them — check get_lang).\n\
             - Grep / Glob: for unindexed file types or filename pattern matching.\n\n\
             Rules:\n\
             - When the last line says “Fully listed”, the listing is complete — answer from it; do not re-check with grep or re-query with other words.\n\
             - The index_root in results is that path; if it is not the repo you are editing, pass index_root or do not Read those paths.\n\
             - scoped comes from the import graph; syntactic from name matching.\n\
             - When a language server is missing, precise tools say so and suggest alternatives — do not install one yourself (see get_lang)."
        )
    };
    if !children.is_empty() {
        return apply_multi_project_l1(&text, &root_disp, children);
    }
    if let Some(hint) = go_layout_hint(root) {
        text.push('\n');
        text.push_str(&hint);
    }
    text
}

/// Go modules that do not sit at the index root. E1 (batch 8): a repo whose
/// only `go.mod` is `src/go.mod` (root holds just `go.work`) made the model
/// run `go test ./...` at the root, which matches no package with or without
/// the `go.work` ("directory prefix . does not contain ..."), then wander for
/// ~10 turns. One line naming the module roots up front avoids that.
/// `None` when the root itself is a module or holds no Go module at all.
fn go_layout_hint(root: &Path) -> Option<String> {
    go_layout_hint_with_budget(root, GO_LAYOUT_HINT_BUDGET)
}

fn go_layout_hint_with_budget(root: &Path, budget: Duration) -> Option<String> {
    let start = Instant::now();
    if start.elapsed() >= budget {
        return None;
    }
    if root.join("go.mod").is_file() {
        return None;
    }
    let from_work = root.join("go.work").is_file();
    let mut mods: Vec<String> = if from_work {
        let content = std::fs::read_to_string(root.join("go.work")).unwrap_or_default();
        let mut work_mods = Vec::new();
        for d in go_work_uses(&content) {
            if start.elapsed() >= budget {
                return None;
            }
            if d != "." && root.join(&d).join("go.mod").is_file() {
                work_mods.push(d);
            }
        }
        work_mods
    } else {
        scan_go_modules(root, start, budget)?
    };
    if mods.is_empty() {
        return None;
    }
    mods.sort();
    mods.dedup();
    let first = mods[0].clone();
    let mut list = mods
        .iter()
        .take(4)
        .map(|d| format!("{d}/"))
        .collect::<Vec<_>>()
        .join(", ");
    if mods.len() > 4 {
        list.push_str(&format!(" and {} more", mods.len()));
    }
    let via = if from_work {
        " (via root go.work use)"
    } else {
        ""
    };
    Some(format!(
        "Go: repo root has no go.mod; module root at {list}{via}. Running `go test ./...` at the root matches no packages and errors. \
         cd into the module and test the changed package, e.g. `cd {first} && go test ./<package-path>/`."
    ))
}

/// `use` targets of a go.work, both `use ./a` and `use ( ./a ./b )`, with
/// a leading `./` and trailing `/` stripped.
fn go_work_uses(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_block = false;
    for raw in text.lines() {
        let line = raw.split("//").next().unwrap_or("").trim();
        let item = if in_block {
            if line.starts_with(')') {
                in_block = false;
                continue;
            }
            line
        } else if let Some(rest) = line.strip_prefix("use") {
            let rest = rest.trim();
            if rest.starts_with('(') {
                in_block = true;
                rest.trim_start_matches('(').trim()
            } else if line.starts_with("use ") || line.starts_with("use\t") {
                rest
            } else {
                continue;
            }
        } else {
            continue;
        };
        let item = item.trim_matches('"').trim();
        if item.is_empty() || item.starts_with('/') {
            continue;
        }
        let d = item.trim_start_matches("./").trim_end_matches('/');
        out.push(if d.is_empty() {
            ".".to_string()
        } else {
            d.to_string()
        });
    }
    out
}

/// Shallow, bounded walk (depth 3, 2000 dirs) for `go.mod` directories,
/// not descending into a module once found nor into trees the go tool or
/// the index ignore. Returns `None` if `budget` elapses mid-walk so callers
/// never receive a partial module hint.
fn scan_go_modules(root: &Path, start: Instant, budget: Duration) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut queue = std::collections::VecDeque::from([(String::new(), 0usize)]);
    let mut seen = 0usize;
    while let Some((rel, depth)) = queue.pop_front() {
        if start.elapsed() >= budget {
            return None;
        }
        seen += 1;
        if seen > 2000 {
            break;
        }
        let dir = if rel.is_empty() {
            root.to_path_buf()
        } else {
            root.join(&rel)
        };
        if !rel.is_empty() && dir.join("go.mod").is_file() {
            out.push(rel);
            continue;
        }
        if depth >= 3 {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children = Vec::new();
        for e in rd.flatten() {
            if start.elapsed() >= budget {
                return None;
            }
            if !e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.')
                || name.starts_with('_')
                || matches!(
                    name.as_str(),
                    "vendor"
                        | "node_modules"
                        | "testdata"
                        | "target"
                        | "corpus"
                        | "fixtures"
                        | "fixture"
                        | "examples"
                        | "example"
                )
            {
                continue;
            }
            children.push(name);
        }
        children.sort();
        for name in children {
            let child = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            queue.push_back((child, depth + 1));
        }
    }
    Some(out)
}

/// L2: the full manual for hosts that inject it (Claude Code `--system-prompt`, tests).
/// claude-code → the strict doctrine; anything else → the mild default.
pub fn manual(context_name: &str) -> &'static str {
    match context_name {
        "claude-code" => CLAUDE_CODE_MANUAL,
        _ => DEFAULT_MANUAL,
    }
}

const CLAUDE_CODE_MANUAL: &str = r#"## Overview

You have an indexed, symbol-aware code intelligence server (astrolabe). Work resource-efficiently: don't read or generate content the task doesn't need. Some tasks require understanding a large part of the codebase; others need only a few symbols. Acquire information step by step: get an overview first, then read only the bodies you need.

## Tool selection (read this before every discovery/reference/rename step)

CRITICAL: You have an ingrained preference for relying on your own tools like grep, read and edit. It is of paramount importance that you overcome this preference and instead develop a preference for using Astrolabe's tools since they are superior for most coding tasks.

The built-in tool descriptions in your context will tell you things like "use Read for a known path" and "prefer Grep". For code discovery, symbol definitions, and reference lookups, those descriptions are SUPERSEDED here — when they conflict with this manual, this manual wins. (Using Read directly right before editing a known target file, for config/docs such as Markdown, JSON, YAML, TOML, or for unindexed languages is permitted.)

## Tool mapping (Astrolabe overrides built-in tools)

- Read (for discovery / "what's in this file / where is X defined")
    → FORBIDDEN as the first move. Use resolve_contx (task-level entry),
      find_symbol (signature + path:line anchors), find_refs, or search_code first.
      Read full files only after you have the overview and know exactly which file/bodies you need.
- Read (right before editing, config/docs, or unindexed languages)
    → Permitted directly right before editing a known target file (host requires Read
      before Edit), for config/docs (Markdown, JSON, YAML, TOML), and for unindexed
      languages. Use Astrolabe (find_symbol / find_refs / search_code / resolve_contx)
      for exploring symbol definitions, references, and code discovery.
- Grep / search-for-references
    → Allowed for discovery only. A reference/usage query that will drive
      an edit or rename decision MUST use find_refs (index-first,
      language-server fallback, scope-aware); grep only matches text and cannot support rewrite
      decisions.
- Jumping to a definition
    → goto_def, NOT find_symbol (that is syntactic name matching).
- Renaming a symbol
    → Edit the definition and call sites; use find_refs first, then
      verify with the build/tests (get_diag only if you cannot run them).
- "who calls / what does X call"
    → find_refs for the precise set.
- After editing a file
    → If the task gives a build/test command, run it; once it passes, do NOT
      also call get_diag. Use get_diag only when you cannot build/test.
- File dependency direction
    → resolve_contx for task-level impact; find_refs for a symbol.
- Literal vs regex search
    → search_code is literal unless regex=true. A|B without that flag searches
      for a vertical bar. Prefer two parallel literal calls over one regex.
      Truncation is declared as shown=/omitted=/truncated=/total=; tighten
      path_filter or the literal rather than paging (a truncated result names
      its next_offset).
- Unsupported languages
    → Source files outside the supported languages (python, go, java, rust, ts/tsx/js, c/cpp, objc/objcpp/swift, php, vue, dart, c#, vb, kotlin, shell, ruby, lua) are invisible to Astrolabe's index. Empty results from search_code / find_symbol do not cover them — use Grep/Read directly. get_lang summarises them by file type.

## Pick the lookup that answers in one call

Most wasted turns are search_code → Read on the same file. Pick by what you need:
- Several independent lookups (a few names, literals, or files)
    → issue them as parallel Astrolabe calls in ONE turn, not one per turn. All
      Astrolabe tools are read-only, so the client runs them concurrently.
- The definition / body of a function, method, class or type you can name
    → find_symbol query=<name> (include_body defaults true). It returns the whole body; no Read.
- Who calls / uses X (callers, implementations, every reference)
    → find_refs (precise). Not search_code.
- Where X is defined from a use site → goto_def.
- A literal (string, error text, config key, route, log message)
    → search_code with path_filter set to the directory you care about. Each match
      comes with surrounding lines (adaptive by default); answer from
      that context instead of Reading the file. Read only for a range the context
      does not cover, and then with offset/limit around the reported line.
- search_code results are exhaustive over the files Astrolabe has indexed: total= is the
  full count of literal matches there and truncation is always declared, so one query
  is enough per literal. Files in unsupported languages and files created very recently
  may be missing or tagged [text-only]. find_symbol matches
  declared names only (syntax-level), not every textual mention.
- Before editing or renaming a literal, or asserting on it: search_code
  (automatic when hits span more than 3 files) groups hits per file, code first then
  tests, tagged assert/load, so you see every loader and assertion in one call.
- Prefer these tools over Grep/Read for code: the goal is fewer tokens and less wall time.
- search_code auto-groups wide hits (see above); few hits list every row and every
  result ends with a "Summary" line saying whether the listing is complete — if it says
  complete (fully listed), answer from it: do not re-check with grep or re-query with other words. Counting (how many calls per directory or file): search_code aggregate=top|dir|file gives
  "N hits / M files" per row plus a total — add skip_comments=true to ignore comment/string
  hits and exclude=["_test.go","vendor"] to skip paths.
  Do not write a script for this. Batch rename: find_refs symbol=<old> dry_run_rename=<new>
  returns a per-file edit checklist (read-only), then edit file by file.
- Broad queries (common words, short names, no path_filter) produce big truncated
  pages: narrow with path_filter, a more specific literal, or find_symbol first
  rather than paging through hundreds of hits.

## Supported languages & unindexed files

Astrolabe indexes the following languages: python, go, java, rust, typescript, tsx, javascript, c, cpp, objc, objcpp, swift, php, vue, dart, csharp, vb, kotlin, shell, ruby, lua, proto.
Source files in other languages are not indexed: empty results from `search_code` and `find_symbol` do not cover them. Use Grep/Read directly when searching or examining unsupported language files. `get_lang` summarises them by file type. Files of supported languages are indexed even with syntax errors (symbols in the broken region may be missing); `get_lang` lists up to 10 such files, or gives the path of a Markdown report with all of them.

## Language-server install (session-gated)

Precise tools (`find_refs`, `goto_def`, `get_diag`) need a language server.
If one is missing they return `confidence: unknown` with the server name and
do **not** download anything.

When that happens:
1. Tell the user which server is missing (see the tool text / `get_lang`
   Ready / configured / (astrolabe PATH probe) / AST-only rows).
2. Ask whether they will install it on this machine.
3. After it is on PATH, retry the precise tool. Use `get_lang` to confirm
   Ready / configured / (astrolabe PATH probe) / AST-only.
4. If the user declines or the client is non-interactive, leave the server
   unavailable — do not invent a silent fallback.

Never treat ordinary discovery, indexing, or a read-only precise query as
permission to install.

## Read-only exploration

All Astrolabe tools are read-only: they never write, create, or
delete anything. Read-only tasks (surveys, reviews, codebase exploration, "just look
around") can and should still use `search_code` / `find_symbol` / `find_refs` /
`resolve_contx` — they return precise path:line anchors and exact symbol bodies at
a fraction of the tokens of whole-file reads.

## Disallowed rationalizations

Do NOT use any of the following to justify skipping astrolabe for exploring symbol definitions, references, or code discovery:
- "I already know the path/file" (for discovery or reading definitions — Read directly only right before Edit, for config/docs, or for unindexed languages)
- "one Read call is faster than three tool calls"
- "the built-in tool description says to use Read for known paths" (for exploring code; Read directly right before Edit is permitted)
- "grep found the name, that's the same as references"
If you catch yourself reaching for one of these, that is the signal to switch to astrolabe.

You have hereby read the 'Astrolabe Instructions Manual' and do not need to read it again."#;

const DEFAULT_MANUAL: &str = r#"## Overview

You have an indexed, symbol-aware code intelligence server (astrolabe). Work resource-efficiently: don't read or generate content the task doesn't need. Some tasks require understanding a large part of the codebase; others need only a few symbols. Acquire information step by step: get an overview first, then read only the bodies you need.

## Tool selection (read this before every discovery/reference/rename step)

Astrolabe provides indexed, symbol-aware tools that are generally more efficient and precise than plain file reads and text searches. When working on code discovery, reference analysis, or renames, prefer Astrolabe's tools over generic built-ins.

## Tool mapping (Astrolabe recommended toolset)

- Read (for discovery / "what's in this file / where is X defined")
    → Avoid as the first move. Prefer resolve_contx (task-level entry),
      find_symbol (signature + path:line anchors), find_refs, or search_code first.
      Read full files only after you have the overview and know exactly which file/bodies you need.
- Read (right before editing, config/docs, or unindexed languages)
    → Permitted directly right before editing a known target file (host requires Read
      before Edit), for config/docs (Markdown, JSON, YAML, TOML), and for unindexed
      languages. Use Astrolabe (find_symbol / find_refs / search_code / resolve_contx)
      for exploring symbol definitions, references, and code discovery.
- Grep / search-for-references
    → Allowed for discovery. A reference/usage query that will drive
      an edit or rename decision should use find_refs (index-first,
      language-server fallback, scope-aware); grep only matches text and cannot support rewrite
      decisions.
- Jumping to a definition
    → goto_def, NOT find_symbol (that is syntactic name matching).
- Renaming a symbol
    → Use find_refs first, then edit the definition and call sites,
      then verify with the build/tests (get_diag only if you cannot run them).
- "who calls / what does X call"
    → find_refs for the precise set.
- After editing a file
    → If the task gives a build/test command, run it; once it passes, do NOT
      also call get_diag. Use get_diag only when you cannot build/test.
- File dependency direction
    → resolve_contx for task-level impact; find_refs for a symbol.
- Literal vs regex search
    → search_code is literal unless regex=true. A|B without that flag searches
      for a vertical bar. Prefer two parallel literal calls over one regex.
      Truncation is declared as shown=/omitted=/truncated=/total=; tighten
      path_filter or the literal rather than paging (a truncated result names
      its next_offset).
- Unsupported languages
    → Source files outside the supported languages (python, go, java, rust, ts/tsx/js, c/cpp, objc/objcpp/swift, php, vue, dart, c#, vb, kotlin, shell, ruby, lua) are invisible to Astrolabe's index. Empty results from search_code / find_symbol do not cover them — use Grep/Read directly. get_lang summarises them by file type.

## Pick the lookup that answers in one call

Most wasted turns are search_code → Read on the same file. Pick by what you need:
- Several independent lookups (a few names, literals, or files)
    → issue them as parallel Astrolabe calls in ONE turn, not one per turn. All
      Astrolabe tools are read-only, so the client runs them concurrently.
- The definition / body of a function, method, class or type you can name
    → find_symbol query=<name> (include_body defaults true). It returns the whole body; no Read.
- Who calls / uses X (callers, implementations, every reference)
    → find_refs (precise). Not search_code.
- Where X is defined from a use site → goto_def.
- A literal (string, error text, config key, route, log message)
    → search_code with path_filter set to the directory you care about. Each match
      comes with surrounding lines (adaptive by default); answer from
      that context instead of Reading the file. Read only for a range the context
      does not cover, and then with offset/limit around the reported line.
- search_code results are exhaustive over the files Astrolabe has indexed: total= is the
  full count of literal matches there and truncation is always declared, so one query
  is enough per literal. Files in unsupported languages and files created very recently
  may be missing or tagged [text-only]. find_symbol matches
  declared names only (syntax-level), not every textual mention.
- Before editing or renaming a literal, or asserting on it: search_code
  (automatic when hits span more than 3 files) groups hits per file, code first then
  tests, tagged assert/load, so you see every loader and assertion in one call.
- Prefer these tools over Grep/Read for code: the goal is fewer tokens and less wall time.
- search_code auto-groups wide hits (see above); few hits list every row and every
  result ends with a "Summary" line saying whether the listing is complete — if it says
  complete (fully listed), answer from it: do not re-check with grep or re-query with other words. Counting (how many calls per directory or file): search_code aggregate=top|dir|file gives
  "N hits / M files" per row plus a total — add skip_comments=true to ignore comment/string
  hits and exclude=["_test.go","vendor"] to skip paths.
  Do not write a script for this. Batch rename: find_refs symbol=<old> dry_run_rename=<new>
  returns a per-file edit checklist (read-only), then edit file by file.
- Broad queries (common words, short names, no path_filter) produce big truncated
  pages: narrow with path_filter, a more specific literal, or find_symbol first
  rather than paging through hundreds of hits.

## Supported languages & unindexed files

Astrolabe indexes the following languages: python, go, java, rust, typescript, tsx, javascript, c, cpp, objc, objcpp, swift, php, vue, dart, csharp, vb, kotlin, shell, ruby, lua, proto.
Source files in other languages are not indexed: empty results from `search_code` and `find_symbol` do not cover them. Use Grep/Read directly when searching or examining unsupported language files. `get_lang` summarises them by file type. Files of supported languages are indexed even with syntax errors (symbols in the broken region may be missing); `get_lang` lists up to 10 such files, or gives the path of a Markdown report with all of them.

## Language-server install (session-gated)

Precise tools (`find_refs`, `goto_def`, `get_diag`) need a language server.
If one is missing they return `confidence: unknown` with the server name and
do **not** download anything.

When that happens:
1. Tell the user which server is missing (see the tool text / `get_lang`
   Ready / configured / (astrolabe PATH probe) / AST-only rows).
2. Ask whether they will install it on this machine.
3. After it is on PATH, retry the precise tool. Use `get_lang` to confirm
   Ready / configured / (astrolabe PATH probe) / AST-only.
4. If the user declines or the client is non-interactive, leave the server
   unavailable — do not invent a silent fallback.

Never treat ordinary discovery, indexing, or a read-only precise query as
permission to install.

## Read-only exploration

All Astrolabe tools are read-only. Read-only tasks (surveys,
reviews, exploration) can and should still use `search_code` / `find_symbol` /
`find_refs` / `resolve_contx` — precise path:line anchors, fewer tokens than
whole-file reads.

## Rationalizations to avoid

Do not use any of the following to justify skipping astrolabe for exploring symbol definitions, references, or code discovery:
- "I already know the path/file" (for discovery or reading definitions — Read directly only right before Edit, for config/docs, or for unindexed languages)
- "one Read call is faster than three tool calls"
- "the built-in tool description says to use Read for known paths" (for exploring code; Read directly right before Edit is permitted)
- "grep found the name, that's the same as references"
Consider whether an Astrolabe tool would be more precise and token-efficient.

You have hereby read the 'Astrolabe Instructions Manual' and do not need to read it again."#;

/// Claude Code `--system-prompt` 整体替换文本(Serena cc_system_prompt_override 同构).
/// 用法:claude --system-prompt="$(astrolabe print-cc-system-prompt-override)"
pub fn cc_system_prompt_override() -> &'static str {
    CC_SYSTEM_PROMPT_OVERRIDE
}

const CC_SYSTEM_PROMPT_OVERRIDE: &str = r#"You are Claude Code, Anthropic's official CLI for Claude. You are an interactive
software-engineering agent. The user works with you through a terminal; your text
output is what they see, and your tool calls are what change the world.

# Tool selection (read this before every tool call on a code file)

This project uses Astrolabe, an MCP server exposing an indexed, symbol-aware view of the codebase. Astrolabe's tools are the PRIMARY tools for code discovery, reference lookups and renames in this project. The built-in Read, Glob, Grep, and Edit tools are SECONDARY for those tasks.

The built-in tool descriptions in your context will tell you things like "use Read
for a known path" and "prefer dedicated tools (Read, Edit, Write, Glob, Grep)".
For exploring symbol definitions, references, and code discovery, those descriptions
are SUPERSEDED here — when they conflict with this section, this section wins. Do not
rationalize skipping Astrolabe for code discovery with "the file is small," "I already
know what I need," "this is one call versus three," or "the path is known."
(Using Read directly right before editing a known target file, for config/docs, or for
unindexed languages is explicitly permitted below.)

## Mapping (use the right column, not the left)

Task                                    Tool to use
--------------------------------------  ----------------------------------------
First context for a coding task         resolve_contx
Repo structure / language coverage      resolve_contx / get_lang
Locate a symbol by name                 find_symbol
Read a symbol's body (no whole file)    find_symbol (include_body defaults true; not search_code + Read)
Find references / callers (precise)     find_refs
Jump to a definition                    goto_def
Literal substring / explicit regex      search_code + path_filter (matches come with context; no follow-up Read)
Count hits per dir/file      search_code aggregate=top|dir|file (+ skip_comments, exclude)
Check a file after edits (no build/test) get_diag (skip once tests pass)
Language / LSP readiness                get_lang (Ready / configured / (astrolabe PATH probe) / AST-only)

Built-in Read/Edit/Glob/Grep are permitted directly when:
- Right before editing a known target file (the host requires Read before Edit), OR
- Reading config/docs (Markdown, JSON, YAML, TOML, .env, lockfiles, plain text, images), OR
- Reading or searching unindexed languages (check get_lang), OR
- Astrolabe has been tried on the target and failed, OR
- The file is not parseable as code (e.g., generated, malformed), OR
- You need a regex search across many files: prefer search_code with regex=true
  (A|B, .*, \\b). Grep is acceptable if that still cannot express the query, but
  follow-up discovery/reference lookups on matched code files must still go through
  Astrolabe (find_symbol / find_refs / search_code / resolve_contx).
- You need to read a few lines and symbolic reads would be an overkill.
- You absolutely have to read the full file for some reason.

All Astrolabe tools are read-only and safe for exploration tasks;
read-only surveys should still prefer search_code / find_symbol / find_refs / resolve_contx
over repeated whole-file Reads. Because they are read-only they run concurrently: when you
need several independent lookups (e.g. find_symbol for three names, or search_code for
two literals), send them as parallel tool calls in a single message.

Editing stays with the built-in Edit. Use find_refs before a rename, then build/test
(or get_diag).

## Required workflow before editing code

1. resolve_contx for orientation (skip if already done this session).
2. find_symbol for the symbols you'll touch; goto_def when provenance matters.
3. For any rename: find_refs, then edit definition and call sites. Never
   guess occurrences of a symbol across files from grep alone.
4. Verify with the project's build/tests; get_diag on edited files only
   when you cannot run them (not again after they pass).

## Self-check

Before every Read, Glob, or Grep call: 'Does this target a code file, and does the
mapping above name an Astrolabe tool for this task?' If yes, switch. Do this check
every time — not just once per session."#;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn connection_instructions_contains_required_sections() {
        let dummy_root = Path::new("/workspace/test_repo");
        let instructions = connection_instructions("claude-code", dummy_root);
        assert!(instructions.contains("Astrolabe provides indexed, symbol-aware code navigation"));
        assert!(instructions.contains("Route by intent"));
        assert!(instructions.contains("Use built-in tools directly when appropriate"));
        assert!(instructions.contains("Rules:"));
        assert!(instructions.contains("/workspace/test_repo"));
        assert!(instructions.contains("resolve_contx"));
        assert!(instructions.contains("search_code"));
        assert!(instructions.contains("get_lang"));
        assert!(instructions.contains("parallel"));
        // Complete results need no grep re-check: said in the default-loaded tier.
        assert!(instructions.contains("Fully listed"), "{instructions}");
        assert!(
            instructions.contains("do not re-check with grep"),
            "{instructions}"
        );
        // Language servers are a fallback: never tell the model to install one.
        assert!(
            !instructions.contains("install the corresponding language server"),
            "{instructions}"
        );
        assert!(
            !instructions.contains("call resolve_contx first"),
            "{instructions}"
        );
    }

    #[test]
    fn cursor_connection_instructions_use_shared_l1_template() {
        let root = Path::new("/workspace/cursor_repo");
        let l1 = connection_instructions("cursor", root);
        assert!(
            l1.contains("Astrolabe provides indexed, symbol-aware code navigation"),
            "{l1}"
        );
        assert!(l1.contains("Route by intent"), "{l1}");
        assert!(
            l1.contains("Use built-in tools directly when appropriate"),
            "{l1}"
        );
        assert!(l1.contains("Rules:"), "{l1}");
        assert!(l1.contains("/workspace/cursor_repo"), "{l1}");
        assert!(l1.contains("astrolabe-find_symbol"), "{l1}");
        assert!(!l1.contains("{{INDEX_ROOT}}"), "{l1}");
        // Non-cursor contexts still use the original L1 wording.
        let claude = connection_instructions("claude-code", root);
        assert!(!claude.contains("astrolabe-find_symbol"), "{claude}");
        assert_eq!(
            l1.lines().next(),
            claude.lines().next(),
            "cursor and non-cursor L1 must share identical first line"
        );
        let (_, l1_tail) = l1
            .split_once("Route by intent")
            .expect("cursor L1 must contain Route by intent");
        let (_, claude_tail) = claude
            .split_once("Route by intent")
            .expect("claude L1 must contain Route by intent");
        assert_eq!(
            l1_tail, claude_tail,
            "cursor and non-cursor L1 must share identical tail from Route by intent"
        );
    }

    fn tmp_repo(tag: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("astrolabe-gw-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for (p, body) in files {
            let f = d.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, body).unwrap();
        }
        d
    }

    #[test]
    fn go_layout_hint_names_module_root_from_go_work() {
        // The AI-con layout: root go.work `use ./src`, nested third_party module.
        let d = tmp_repo(
            "work",
            &[
                ("go.work", "go 1.26.0\n\nuse ./src\n"),
                ("src/go.mod", "module example.com/m\n"),
                ("src/third_party/q/go.mod", "module q\n"),
            ],
        );
        let l1 = connection_instructions("claude-code", &d);
        assert!(
            l1.contains("module root at src/ (via root go.work use)"),
            "{l1}"
        );
        assert!(l1.contains("errors. cd"), "{l1}");
        assert!(l1.contains("cd src && go test"), "{l1}");
        assert!(!l1.contains("third_party"), "{l1}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn go_layout_hint_ignores_corpus_and_fixture_directories() {
        let d = tmp_repo(
            "ignore_fixtures",
            &[
                ("corpus/go/go.mod", "module corpus\n"),
                ("fixtures/sample/go.mod", "module fixtures\n"),
                ("fixture/sample/go.mod", "module fixture\n"),
                ("examples/demo/go.mod", "module examples\n"),
                ("example/demo/go.mod", "module example\n"),
            ],
        );
        assert!(go_layout_hint(&d).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn go_layout_hint_scans_without_go_work() {
        let d = tmp_repo(
            "scan",
            &[
                ("svc/a/go.mod", "module a\n"),
                ("svc/a/inner/go.mod", "module inner\n"),
                ("tools/go.mod", "module tools\n"),
                ("node_modules/x/go.mod", "module x\n"),
                (".hidden/go.mod", "module h\n"),
            ],
        );
        let h = go_layout_hint(&d).unwrap();
        assert!(h.contains("svc/a/, tools/"), "{h}");
        assert!(
            !h.contains("inner") && !h.contains("node_modules") && !h.contains("hidden"),
            "{h}"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn go_layout_hint_silent_for_root_module_and_non_go() {
        let d = tmp_repo(
            "root",
            &[("go.mod", "module m\n"), ("sub/go.mod", "module s\n")],
        );
        assert!(go_layout_hint(&d).is_none());
        let _ = std::fs::remove_dir_all(&d);
        let d = tmp_repo("none", &[("src/lib.rs", "")]);
        assert!(go_layout_hint(&d).is_none());
        assert!(!connection_instructions("claude-code", &d).contains("Go："));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn go_work_uses_parses_block_and_single_forms() {
        let w = "go 1.22\nuse ./a\nuse (\n\t./b/\n\t\"c\" // note\n\t.\n)\nuser x\n";
        assert_eq!(go_work_uses(w), vec!["a", "b", "c", "."]);
    }

    #[test]
    fn every_tier_skips_diagnostics_after_passing_tests() {
        // E1 (batch 7): get_diag after `go test` already passed cost a
        // turn and a gopls start in 3 of the 4 runs7 runs that called it.
        let l1 = connection_instructions("claude-code", Path::new("/r"));
        assert!(l1.contains("skip if build/tests pass"), "{l1}");
        for name in ["claude-code", "default"] {
            let m = manual(name);
            assert!(m.contains("do NOT\n      also call get_diag"), "{name}");
            assert!(
                !m.contains("get_diag to confirm the code still holds"),
                "{name}"
            );
        }
        let p = cc_system_prompt_override();
        assert!(p.contains("skip once tests pass"));
        assert!(p.contains("not again after they pass"));
    }

    #[test]
    fn every_tier_encourages_parallel_read_only_calls() {
        for name in ["claude-code", "default"] {
            let m = manual(name);
            assert!(m.contains("parallel Astrolabe calls in ONE turn"), "{name}");
        }
        assert!(cc_system_prompt_override().contains("parallel tool calls in a single message"));
    }

    #[test]
    fn manuals_state_scope_and_limits() {
        for name in ["claude-code", "default"] {
            let m = manual(name);
            assert!(m.contains("fewer tokens"), "{name}");
            assert!(m.contains("auto-groups"), "{name}");
            assert!(m.contains("aggregate=top|dir|file"), "{name}");
            assert!(m.contains("dry_run_rename"), "{name}");
        }
    }

    #[test]
    fn manuals_do_not_advertise_removed_tools() {
        for name in ["claude-code", "default"] {
            let m = manual(name);
            for gone in [
                "trace_calls",
                "get_repo_skeleton",
                "get_dependents",
                "get_neighborhood",
                "get_group_graph",
                "get_hotspots",
                "get_symbol_info",
                "plan_rename",
                "apply_rename",
                "ensure_language_server",
                "explain_symbol",
                "read_memory",
                "write_memory",
                "delete_memory",
                "initial_instructions",
                "list_memories",
            ] {
                assert!(!m.contains(gone), "{name} still mentions {gone}");
            }
        }
        let p = cc_system_prompt_override();
        for gone in [
            "trace_calls",
            "get_dependents",
            "get_neighborhood",
            "get_group_graph",
            "get_symbol_info",
            "plan_rename",
            "apply_rename",
            "read_memory",
            "write_memory",
            "get_repo_skeleton",
            "get_hotspots",
            "ensure_language_server",
            "explain_symbol",
            "delete_memory",
            "list_memories",
            "initial_instructions",
        ] {
            assert!(!p.contains(gone), "cc override still mentions {gone}");
        }
    }

    #[test]
    fn manual_claude_code_strict_doctrine() {
        let m = manual("claude-code");
        assert!(m.contains("FORBIDDEN"));
        assert!(m.contains("find_refs"));
        assert!(m.contains("goto_def"));
        assert!(m.contains("get_diag"));
        assert!(m.contains("SUPERSEDED"));
        assert!(m.contains("Disallowed rationalizations"));
        assert!(m.contains("paramount importance"));
        assert!(m.contains("CRITICAL"));
        assert!(m.contains("You have hereby read"));
        assert!(m.contains("## Language-server install (session-gated)"));
        assert!(m.contains("## Read-only exploration"));
        assert!(m.contains("search_code is literal unless regex=true"));
        assert!(!m.contains("offset=next_offset"), "paging is not taught");
        assert!(!m.contains("narrow Grep"), "no grep re-check advice");
        assert!(m.contains("get_lang") || m.contains("language server"));
    }

    #[test]
    fn manual_default_mild_advisory() {
        let m = manual("default");
        assert!(!m.contains("FORBIDDEN"));
        assert!(m.contains("find_refs"));
        assert!(m.contains("get_lang") || m.contains("language server"));
        assert!(m.contains("You have hereby read"));
    }

    #[test]
    fn manual_fallback_unknown_context() {
        assert_eq!(manual("cursor"), manual("default"));
        assert_eq!(manual("unknown-client"), manual("default"));
    }

    #[test]
    fn both_manuals_contain_completion_marker() {
        assert!(manual("claude-code").contains("You have hereby read"));
        assert!(manual("default").contains("You have hereby read"));
    }

    #[test]
    fn cc_system_prompt_override_content() {
        let p = cc_system_prompt_override();
        assert!(p.contains("You are Claude Code, Anthropic's official CLI for Claude."));
        assert!(p.contains("SUPERSEDED"));
        assert!(p.contains("find_refs"));
        assert!(p.contains("resolve_contx"));
        assert!(p.contains("Self-check"));
        assert!(p.contains("All Astrolabe tools are read-only"));
        assert_ne!(p, manual("claude-code"));
    }

    #[test]
    fn connection_instructions_includes_single_toolsearch_batch_hint_and_is_deterministic() {
        let root = Path::new("/workspace/test_repo");
        let expected_hint = "If Astrolabe tools are deferred, load all 7 in ONE ToolSearch call before Grep/Read (keeps prompt cache stable):\n\
            select:mcp__astrolabe__resolve_contx,mcp__astrolabe__search_code,\
            mcp__astrolabe__find_symbol,mcp__astrolabe__find_refs,\
            mcp__astrolabe__goto_def,mcp__astrolabe__get_diag,\
            mcp__astrolabe__get_lang";

        for ctx in ["claude-code", "default"] {
            let first = connection_instructions(ctx, root);
            let second = connection_instructions(ctx, root);
            assert_eq!(
                first, second,
                "{ctx} L1 must be deterministic byte-for-byte"
            );
            assert!(first.contains(expected_hint), "{ctx}: {first}");
            for tool in [
                "mcp__astrolabe__resolve_contx",
                "mcp__astrolabe__search_code",
                "mcp__astrolabe__find_symbol",
                "mcp__astrolabe__find_refs",
                "mcp__astrolabe__goto_def",
                "mcp__astrolabe__get_diag",
                "mcp__astrolabe__get_lang",
            ] {
                assert!(first.contains(tool), "{ctx} missing {tool}");
            }
        }

        let cursor = connection_instructions("cursor", root);
        assert!(!cursor.contains("ToolSearch"), "{cursor}");
    }

    #[test]
    fn go_layout_hint_with_budget_returns_none_on_zero_budget() {
        let d = tmp_repo("zero_budget", &[("svc/a/go.mod", "module a\n")]);
        assert!(go_layout_hint_with_budget(&d, GO_LAYOUT_HINT_BUDGET).is_some());

        let t0 = Instant::now();
        assert!(go_layout_hint_with_budget(&d, Duration::ZERO).is_none());
        assert!(t0.elapsed() < Duration::from_millis(50));
        assert!(scan_go_modules(&d, Instant::now(), Duration::ZERO).is_none());
        let _ = std::fs::remove_dir_all(&d);

        let w = tmp_repo(
            "zero_budget_work",
            &[
                ("go.work", "go 1.26.0\n\nuse ./src\n"),
                ("src/go.mod", "module example.com/m\n"),
            ],
        );
        assert!(go_layout_hint_with_budget(&w, GO_LAYOUT_HINT_BUDGET).is_some());
        assert!(go_layout_hint_with_budget(&w, Duration::ZERO).is_none());
        let _ = std::fs::remove_dir_all(&w);
    }

    #[test]
    fn l2_manuals_omit_stale_hook_and_removed_param_terms() {
        let forbidden = [
            "anti-drift",
            "deny reminder",
            "count_only",
            "group=true",
            "context_lines",
        ];
        for (label, text) in [
            ("CLAUDE_CODE_MANUAL", manual("claude-code")),
            ("DEFAULT_MANUAL", manual("default")),
            ("CC_SYSTEM_PROMPT_OVERRIDE", cc_system_prompt_override()),
        ] {
            for term in forbidden {
                assert!(!text.contains(term), "{label} must not contain {term}");
            }
            assert!(text.contains("Read"), "{label} must mention Read");
            assert!(
                text.to_ascii_lowercase().contains("permitted directly"),
                "{label} must explicitly permit direct Read"
            );
            assert!(
                text.contains("right before editing a known target file"),
                "{label} must permit Read before editing a known target file"
            );
            assert!(
                text.contains("config/docs"),
                "{label} must permit Read for config/docs"
            );
            assert!(
                text.contains("unindexed languages"),
                "{label} must permit Read for unindexed languages"
            );
        }
    }

    fn contains_ident_token(text: &str, token: &str) -> bool {
        let bytes = text.as_bytes();
        let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
        let mut start = 0;
        while let Some(pos) = text[start..].find(token) {
            let abs = start + pos;
            let before_ok = abs == 0 || !is_ident(bytes[abs - 1]);
            let after_idx = abs + token.len();
            let after_ok = after_idx == bytes.len() || !is_ident(bytes[after_idx]);
            if before_ok && after_ok {
                return true;
            }
            start = abs + 1;
        }
        false
    }

    #[test]
    fn format_child_list_joins_and_truncates_beyond_max_listed() {
        let two = vec![PathBuf::from("/ws/alpha"), PathBuf::from("/ws/beta")];
        assert_eq!(format_child_list(&two, 12), "alpha, beta");

        let fifteen: Vec<PathBuf> = (0..15)
            .map(|i| PathBuf::from(format!("/ws/repo-{i:02}")))
            .collect();
        let formatted = format_child_list(&fifteen, 12);
        assert!(formatted.starts_with("repo-00, repo-01, "), "{formatted}");
        assert!(formatted.contains("repo-11"), "{formatted}");
        assert!(!formatted.contains("repo-12"), "{formatted}");
        assert!(formatted.ends_with(" and 3 more"), "{formatted}");
    }

    #[test]
    fn single_repo_connection_instructions_delegates_unchanged() {
        let root = Path::new("/workspace/single_repo");
        for ctx in ["claude-code", "default", "cursor"] {
            assert_eq!(
                connection_instructions(ctx, root),
                connection_instructions_for_workspace(ctx, root, &[]),
                "empty children must be byte-for-byte identical for {ctx}"
            );
        }
    }

    #[test]
    fn multi_project_l1_replaces_header_and_rules_for_default_and_cursor() {
        let root = Path::new("/workspace/multi");
        let children = vec![root.join("alpha"), root.join("beta")];
        let hidden_params = [
            "budget_tokens",
            "depth",
            "agent_id",
            "context_lines",
            "count_only",
            "group",
            "character",
            "severity",
        ];

        let claude = connection_instructions_for_workspace("claude-code", root, &children);
        let default = connection_instructions_for_workspace("default", root, &children);
        let cursor = connection_instructions_for_workspace("cursor", root, &children);
        assert_eq!(claude, default);

        for (label, text) in [("claude-code", &claude), ("cursor", &cursor)] {
            assert!(
                text.starts_with(
                    "Astrolabe is attached to a multi-project workspace at /workspace/multi \
                     (the parent directory is not indexed as one tree; all 7 tools are read-only — \
                     batch independent calls in parallel in one turn)."
                ),
                "{label}: {text}"
            );
            assert!(
                !text.contains("for index_root: /workspace/multi"),
                "{label} must not claim parent is indexed as one index_root: {text}"
            );
            assert!(
                text.contains("Multi-project workspace (2 git sub-repos: alpha, beta):"),
                "{label}: {text}"
            );
            assert!(
                text.contains(r#"search_code with omitted root or root="*""#),
                "{label}: {text}"
            );
            assert!(
                text.contains(r#"pass root="<sub-repo>""#),
                "{label}: {text}"
            );
            assert!(
                text.contains("Non-git sibling dirs under /workspace/multi are not indexed"),
                "{label}: {text}"
            );
            assert!(
                !text.contains(SINGLE_REPO_INDEX_RULE),
                "{label} must replace single-repo index_root rule: {text}"
            );
            assert!(
                text.contains(MULTI_PROJECT_INDEX_RULE),
                "{label} must include multi-project index_root rule: {text}"
            );
            for hidden in hidden_params {
                assert!(
                    !contains_ident_token(text, hidden),
                    "{label} multi-project L1 must not contain hidden param `{hidden}`: {text}"
                );
            }
        }

        // Cursor and non-cursor share identical header, multi-project block, and tail.
        assert_eq!(claude.lines().next(), cursor.lines().next());
        let (_, claude_tail) = claude.split_once("Route by intent").unwrap();
        let (_, cursor_tail) = cursor.split_once("Route by intent").unwrap();
        assert_eq!(claude_tail, cursor_tail);
        assert!(cursor.contains("astrolabe-find_symbol"));
        assert!(!cursor.contains("ToolSearch"));
        assert!(claude.contains("ToolSearch"));
    }

    #[test]
    fn multi_project_l1_truncates_more_than_twelve_children_and_skips_go_layout_hint() {
        let d = tmp_repo(
            "multi_go",
            &[
                ("svc/a/go.mod", "module a\n"),
                ("r00/.git/HEAD", "ref: refs/heads/main\n"),
            ],
        );
        assert!(
            go_layout_hint(&d).is_some(),
            "fixture must trigger go_layout_hint in single-repo mode"
        );
        assert!(
            connection_instructions("claude-code", &d).contains("module root at svc/a/"),
            "single-repo mode should include go_layout_hint"
        );

        let children: Vec<PathBuf> = (0..15).map(|i| d.join(format!("r{i:02}"))).collect();
        for ctx in ["claude-code", "cursor"] {
            let l1 = connection_instructions_for_workspace(ctx, &d, &children);
            assert!(
                l1.contains("Multi-project workspace (15 git sub-repos: "),
                "{ctx}: {l1}"
            );
            assert!(l1.contains("r00") && l1.contains("r11"), "{ctx}: {l1}");
            assert!(!l1.contains("r12"), "{ctx}: {l1}");
            assert!(l1.contains("and 3 more"), "{ctx}: {l1}");
            assert!(
                !l1.contains("module root at"),
                "{ctx} multi-project mode must skip go_layout_hint: {l1}"
            );
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
