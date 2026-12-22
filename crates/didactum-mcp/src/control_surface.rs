//! Typed control surface tools (`see`, `act`, etc.) for `didactum-mcp`.

use rmcp::model::Tool;
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const SEE_DESC: &str = "See what the learner sees right now: one line of app state, an outline of what is on screen with short refs, and a picture. Use it before you point, open or act.";

pub const ACT_DESC: &str = "Use the app as the learner would: click, type, press a key, scroll, drag, or drop a file. Works after the learner allows it in Didactum. Returns what is on screen afterwards.";

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SeeArgs {
    #[serde(default)]
    pub of: Option<String>,
    #[serde(default)]
    pub image: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ActArgs {
    #[serde(default)]
    pub on: String,
    #[serde(rename = "do")]
    pub r#do: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub submit: Option<bool>,
}

pub fn control_tools() -> Vec<Tool> {
    let specs = vec![
        json!({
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
        }),
        json!({
            "name": "act",
            "description": ACT_DESC,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["do"],
                "properties": {
                    "on": {
                        "type": "string",
                        "description": "Target ref from a previous outline (e.g. 's3', 'm12', '#chat-input') or 'x,y' in window CSS pixels."
                    },
                    "do": {
                        "type": "string",
                        "enum": ["click", "double", "hover", "type", "key", "scroll", "drag", "drop"],
                        "description": "Action to perform."
                    },
                    "text": {
                        "type": "string",
                        "description": "Text to insert when do='type'."
                    },
                    "key": {
                        "type": "string",
                        "description": "Key name (e.g. 'Enter', 'Escape', 'Tab', 'ArrowRight', or 'Cmd+k') when do='key'."
                    },
                    "to": {
                        "type": "string",
                        "description": "Destination ref/'x,y' for do='drag', or scroll delta 'dx,dy' / 'up'|'down'|'left'|'right' for do='scroll'."
                    },
                    "path": {
                        "type": "string",
                        "description": "Local file path to import when do='drop'."
                    },
                    "submit": {
                        "type": "boolean",
                        "description": "Press Enter after typing when do='type'."
                    }
                }
            }
        }),
    ];
    specs
        .into_iter()
        .map(|val| serde_json::from_value::<Tool>(val).expect("static control tool spec must be valid rmcp Tool"))
        .collect()
}
