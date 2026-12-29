//! Legacy input type for the removed `codemode` meta-tool.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Legacy input of the removed `codemode` meta-tool, kept so historical
/// `chat_history.jsonl` entries and permission/access parsing still deserialize.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct CodemodeInput {
    /// The JavaScript source stored by historical codemode tool calls.
    pub code: String,
}
