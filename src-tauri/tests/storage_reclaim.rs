use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use didactum_desktop_lib::commands::dispatch_command;
use didactum_desktop_lib::state::{AppState, AppStateConfig};
use serde_json::json;

async fn state_in(dir: &Path) -> Arc<AppState> {
    Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.to_path_buf(),
            extra_app_origins: Vec::new(),
            external_omlx_url: Some("http://127.0.0.1:9".to_string()),
            external_omlx_api_key: None,
            omlx_binary_override: None,
        })
        .await
        .expect("init AppState"),
    )
}

fn attachments_root(data_dir: &Path, profile_id: &str) -> PathBuf {
    data_dir
        .join("profiles")
        .join(profile_id)
        .join("blobs")
        .join("attachments")
}

fn attachment_dirs(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "didactum-{tag}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn delete_conversation_and_failed_ingests_leave_zero_attachment_dirs() {
    let tmp = TempDir::new("storage-reclaim");
    let state = state_in(tmp.path()).await;
    let att_dir = attachments_root(tmp.path(), &state.active_profile_id());

    let conv = dispatch_command(&state, "create_conversation", json!({ "title": "Clean" }))
        .await
        .unwrap();
    let conv_id = conv["id"].as_str().unwrap().to_string();

    // 1. Successful upload -> delete_conversation must remove its blob directory.
    dispatch_command(
        &state,
        "upload_attachment",
        json!({
            "conversationId": conv_id,
            "filename": "notes.txt",
            "mimeType": "text/plain",
            "dataBase64": base64::engine::general_purpose::STANDARD.encode(b"study notes"),
        }),
    )
    .await
    .unwrap();
    assert_eq!(attachment_dirs(&att_dir).len(), 1);

    dispatch_command(&state, "delete_conversation", json!({ "id": conv_id }))
        .await
        .unwrap();
    assert!(
        attachment_dirs(&att_dir).is_empty(),
        "delete_conversation leaked attachment dir: {:?}",
        attachment_dirs(&att_dir)
    );

    // 2. Processing failure (NUL byte in text attachment) -> blob must roll back.
    let err = dispatch_command(
        &state,
        "upload_attachment",
        json!({
            "filename": "corrupt.txt",
            "mimeType": "text/plain",
            "dataBase64": base64::engine::general_purpose::STANDARD.encode(b"bad\0payload"),
        }),
    )
    .await
    .unwrap_err();
    assert!(err.message.contains("NUL"), "unexpected error: {err:?}");
    assert!(
        attachment_dirs(&att_dir).is_empty(),
        "process_attachment_pages error leaked attachment dir: {:?}",
        attachment_dirs(&att_dir)
    );

    // 3. DB save failure (missing conversation FK) -> blob must roll back.
    let err = dispatch_command(
        &state,
        "upload_attachment",
        json!({
            "conversationId": "missing-conversation-id",
            "filename": "orphan.txt",
            "mimeType": "text/plain",
            "dataBase64": base64::engine::general_purpose::STANDARD.encode(b"valid text"),
        }),
    )
    .await
    .unwrap_err();
    assert!(!err.message.is_empty());
    assert!(
        attachment_dirs(&att_dir).is_empty(),
        "db.save_attachment error leaked attachment dir: {:?}",
        attachment_dirs(&att_dir)
    );

    state.shutdown().await;
}
