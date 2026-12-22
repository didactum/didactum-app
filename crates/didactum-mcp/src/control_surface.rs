//! Typed control surface tools (`see`, etc.) for `didactum-mcp`.

use rmcp::model::Tool;
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const SEE_DESC: &str = "See what the learner sees right now: one line of app state, an outline of what is on screen with short refs, and a picture. Use it before you point, open or act.";

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SeeArgs {
    #[serde(default)]
    pub of: Option<String>,
    #[serde(default)]
    pub image: Option<bool>,
}

pub fn control_tools() -> Vec<Tool> {
    let specs = vec![json!({
        "name": "see",
        "description": SEE_DESC,
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "of": {
                    "type": "string",
                    "description": "What to inspect: 'stage' (default), 'window', or a short ref from a previous outline."
                },
                "image": {
                    "type": "boolean",
                    "description": "Include a PNG snapshot when a window is open (default true)."
                }
            }
        },
        "annotations": {
            "readOnlyHint": true
        }
    })];
    specs
        .into_iter()
        .map(|val| serde_json::from_value::<Tool>(val).expect("static control tool spec must be valid rmcp Tool"))
        .collect()
}
