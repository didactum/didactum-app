//! The stage edit tools, called as a model calls them.

use std::sync::Arc;

use didactum_mcp::backend::{ControlSockBackend, InMemoryBackend};
use didactum_mcp::ipc::ControlSockClient;
use didactum_mcp::{DidactumMcpServer, STAGE_COMMAND_TOOL_NAMES};
use serde_json::{json, Value};

async fn call(server: &DidactumMcpServer, name: &str, args: Value) -> (bool, Value) {
    let result = server.execute_tool(name, args).await.expect("tool call");
    let ok = result.is_error != Some(true);
    (ok, result.structured_content.unwrap_or(Value::Null))
}

#[tokio::test]
async fn an_explanation_is_added_to_an_express_sheet_then_undone_and_redone() {
    let server = DidactumMcpServer::new(Arc::new(InMemoryBackend::new()));
    let (ok, sheet) = call(&server, "express", json!({ "source": "put a \"Start\"" })).await;
    assert!(ok, "{sheet}");
    let id = sheet["sheet_id"].as_str().unwrap().to_string();

    let script = json!({ "sheet_id": id, "script": "show 3d-axes ax\nshow 3d-vector v (1,1,1) \"v\"", "camera": { "yaw": 60 } });
    let (ok, added) = call(&server, "stage_explainer", script).await;
    assert!(ok, "{added}");
    assert_eq!(added["forms"][1], json!({ "id": "explainer", "form": "explainer" }));

    let (ok, undone) = call(&server, "stage_undo", json!({ "sheet_id": id })).await;
    assert!(ok, "{undone}");
    assert_eq!(undone["forms"].as_array().unwrap().len(), 1);
    assert_eq!(undone["can_redo"], true);
    let (ok, redone) = call(&server, "stage_redo", json!({ "sheet_id": id })).await;
    assert!(ok, "{redone}");
    assert_eq!(redone["forms"], added["forms"]);

    // The history lists what happened without quoting any line of the sheet back.
    let (_, history) = call(&server, "stage_command_history", json!({ "sheet_id": id })).await;
    assert_eq!(history["commands"].as_array().unwrap().len(), 2, "{history}");
    assert!(!history["commands"].to_string().contains("3d-vector"), "{history}");

    let (ok, _) = call(&server, "stage_undo", json!({ "sheet_id": "nowhere" })).await;
    assert!(!ok);
}

#[tokio::test]
async fn a_refused_explainer_leaves_no_sheet_behind_and_evicts_none() {
    let server = DidactumMcpServer::new(Arc::new(InMemoryBackend::new()));
    for n in 0..stage::api::MAX_SESSIONS {
        let (ok, sheet) = call(&server, "stage_explainer", json!({ "sheet_id": format!("s{n}"), "script": "show box a" })).await;
        assert!(ok, "{sheet}");
    }
    // A script of headers alone has nothing to write.
    let (ok, why) = call(&server, "stage_explainer", json!({ "sheet_id": "empty", "script": "@explainer" })).await;
    assert!(!ok, "{why}");
    let (ok, _) = call(&server, "stage_command_history", json!({ "sheet_id": "empty" })).await;
    assert!(!ok, "no sheet was made");
    let (ok, oldest) = call(&server, "stage_command_history", json!({ "sheet_id": "s0" })).await;
    assert!(ok, "the oldest sheet is still held: {oldest}");
}

#[tokio::test]
async fn a_server_that_does_not_hold_the_sheets_offers_no_edit_tools() {
    let socket = std::env::temp_dir().join("didactum-no-such.sock");
    let server = DidactumMcpServer::new(Arc::new(ControlSockBackend::new(ControlSockClient::new(socket))));
    let shown: Vec<String> = server.visible_tools().iter().map(|t| t.name.to_string()).collect();
    assert!(!shown.iter().any(|n| STAGE_COMMAND_TOOL_NAMES.contains(&n.as_str())), "{shown:?}");
    let (ok, _) = call(&server, "stage_undo", json!({ "sheet_id": "s1" })).await;
    assert!(!ok);
}
