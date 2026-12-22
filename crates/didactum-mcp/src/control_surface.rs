//! Typed control surface tools (`see`, `act`, etc.) for `didactum-mcp`.

use rmcp::model::Tool;
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const SEE_DESC: &str = "See what the learner sees right now: one line of app state, an outline of what is on screen with short refs, and a picture. Use it before you point, open or act.";

pub const SHOW_DESC: &str = "Put something in front of the learner: open an artifact, go to a slide, switch view, or point at a word or control on the page. Returns what is on screen afterwards.";

pub const WAIT_DESC: &str = "Wait for the learner to do something, for the tutor's turn to finish, or for the page to settle. Returns what happened, in order.";

pub const ACT_DESC: &str = "Use the app as the learner would: click, type, press a key, scroll, drag, or drop a file. Works after the learner allows it in Didactum. Returns what is on screen afterwards.";

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SeeArgs {
    #[serde(default)]
    pub of: Option<String>,
    #[serde(default)]
    pub image: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ShowArgs {
    #[serde(default)]
    pub artifact: Option<String>,
    #[serde(default)]
    pub version: Option<i64>,
    #[serde(default)]
    pub slide: Option<u32>,
    #[serde(default)]
    pub view: Option<String>,
    #[serde(default)]
    pub point: Option<String>,
    #[serde(default)]
    pub conversation: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WaitArgs {
    #[serde(rename = "for")]
    pub r#for: String,
    #[serde(default)]
    pub since: Option<u64>,
    #[serde(default)]
    pub timeout_s: Option<u64>,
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
            "name": "show",
            "description": SHOW_DESC,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "artifact": {
                        "type": "string",
                        "description": "Explainer/lesson/quiz/deck id or slug to put on stage."
                    },
                    "version": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional version number of the artifact to show."
                    },
                    "slide": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "1-based slide number to move to in the open deck."
                    },
                    "view": {
                        "type": "string",
                        "enum": ["studio", "review", "graph"],
                        "description": "Workspace view to switch to."
                    },
                    "point": {
                        "type": "string",
                        "description": "Short ref (e.g. 's3') or visible text on the lesson page to highlight."
                    },
                    "conversation": {
                        "type": "string",
                        "description": "Conversation id to open (requires Full control)."
                    },
                    "source": {
                        "type": "string",
                        "description": "Source attachment id to open (requires Full control)."
                    }
                }
            }
        }),
        json!({
            "name": "wait",
            "description": WAIT_DESC,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["for"],
                "properties": {
                    "for": {
                        "type": "string",
                        "enum": ["learner", "turn", "idle"],
                        "description": "What to wait for: 'learner' activity, 'turn' completion, or 'idle' (no turn running and page settled)."
                    },
                    "since": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Optional sequence number returned by a previous `wait` call; returns matching events after `since` immediately."
                    },
                    "timeout_s": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 120,
                        "description": "Maximum seconds to wait (default 30, max 120)."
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
