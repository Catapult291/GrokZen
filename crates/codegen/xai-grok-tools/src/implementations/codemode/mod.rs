//! Legacy `codemode` input type retained for session-history and replay
//! deserialization (`ToolInput::Codemode`). The codemode tool and its JS
//! sandbox have been removed; MCP tools route via `search_tool` + `use_tool`.

mod input;
pub use input::CodemodeInput;
