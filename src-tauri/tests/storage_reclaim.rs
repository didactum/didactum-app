use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use didactum_desktop_lib::commands::dispatch_command;
use didactum_desktop_lib::headless::HeadlessServer;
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

#[tokio::test]
async fn active_profile_orphan_sweep_reclaims_unreferenced_blobs_temps_and_superseded_dmgs() {
    let tmp = TempDir::new("profile-sweep");
    let cache_dir = tmp.path().join("share-cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let cur_ver = env!("CARGO_PKG_VERSION");
    std::fs::write(cache_dir.join("Didactum-0.0.1.dmg"), b"old-dmg").unwrap();
    std::fs::write(cache_dir.join("Didactum-0.0.1.stamp"), b"0.0.1:1").unwrap();
    std::fs::write(cache_dir.join(format!("Didactum-{cur_ver}.dmg")), b"cur-dmg").unwrap();

    let state = state_in(tmp.path()).await;
    state.set_share_cache_dir(cache_dir.clone());

    // Seed an orphan on profile 1 ("default") before switching away.
    let p1_blobs = state.blobs();
    p1_blobs.write_attachment("p1-orphan", "stale.txt", b"stale").unwrap();
    let p1_att_dir = attachments_root(tmp.path(), &state.active_profile_id());

    // Create and switch to profile 2.
    let created = dispatch_command(
        &state,
        "profiles_create",
        json!({ "name": "Maya", "color": "#2563eb" }),
    )
    .await
    .unwrap();
    let p2_id = created["profile"]["id"].as_str().unwrap().to_string();
    dispatch_command(&state, "profiles_switch", json!({ "id": p2_id }))
        .await
        .unwrap();

    // On profile 2: one referenced attachment, one orphan, and .tmp-/.trash- leftovers.
    dispatch_command(
        &state,
        "upload_attachment",
        json!({
            "filename": "keep.txt",
            "mimeType": "text/plain",
            "dataBase64": base64::engine::general_purpose::STANDARD.encode(b"keep me"),
        }),
    )
    .await
    .unwrap();
    let p2_blobs = state.blobs();
    p2_blobs.write_attachment("p2-orphan", "old.txt", b"orphan").unwrap();
    let p2_root = tmp.path().join("profiles").join(&p2_id).join("blobs");
    std::fs::create_dir_all(p2_root.join("explainers/e1/.tmp-crash")).unwrap();
    std::fs::create_dir_all(p2_root.join("explainers/e1/.trash-old")).unwrap();

    let report = state.sweep_active_profile_orphans().await.unwrap();
    assert_eq!(report.removed_attachments, 1);
    assert_eq!(report.removed_leftovers, 2);
    assert!(!p2_root.join("attachments/p2-orphan").exists());
    assert!(!p2_root.join("explainers/e1/.tmp-crash").exists());
    assert!(!p2_root.join("explainers/e1/.trash-old").exists());
    assert_eq!(attachment_dirs(&p2_root.join("attachments")).len(), 1);
    // Profile 1 was not active during that sweep.
    assert!(p1_att_dir.join("p1-orphan").exists());
    // Share DMG cache pruned superseded version only.
    assert!(!cache_dir.join("Didactum-0.0.1.dmg").exists());
    assert!(!cache_dir.join("Didactum-0.0.1.stamp").exists());
    assert!(cache_dir.join(format!("Didactum-{cur_ver}.dmg")).exists());

    // Switching back to profile 1 triggers its bounded orphan sweep automatically.
    dispatch_command(&state, "profiles_switch", json!({ "id": "default" }))
        .await
        .unwrap();
    for _ in 0..40 {
        if !p1_att_dir.join("p1-orphan").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !p1_att_dir.join("p1-orphan").exists(),
        "switching to profile 1 must sweep its orphaned attachments"
    );

    state.shutdown().await;
}

#[tokio::test]
async fn startup_sweep_runs_automatically_on_headless_boot() {
    let tmp = TempDir::new("headless-startup-sweep");
    let web_dist = tmp.path().join("web");
    std::fs::create_dir_all(&web_dist).unwrap();
    std::fs::write(web_dist.join("index.html"), "<!doctype html>").unwrap();

    // First boot creates the default profile; plant leftovers before the next boot.
    let initial = state_in(tmp.path()).await;
    let profile_id = initial.active_profile_id();
    initial
        .blobs()
        .write_attachment("boot-orphan", "leak.bin", b"leaked")
        .unwrap();
    let blobs_root = tmp.path().join("profiles").join(&profile_id).join("blobs");
    std::fs::create_dir_all(blobs_root.join("explainers/e1/.trash-boot")).unwrap();
    initial.shutdown().await;

    let server = HeadlessServer::spawn(
        "127.0.0.1:0",
        web_dist,
        AppStateConfig {
            data_dir: tmp.path().to_path_buf(),
            extra_app_origins: Vec::new(),
            external_omlx_url: Some("http://127.0.0.1:9".to_string()),
            external_omlx_api_key: None,
            omlx_binary_override: None,
        },
    )
    .await
    .unwrap();

    for _ in 0..40 {
        if !blobs_root.join("attachments/boot-orphan").exists()
            && !blobs_root.join("explainers/e1/.trash-boot").exists()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(!blobs_root.join("attachments/boot-orphan").exists());
    assert!(!blobs_root.join("explainers/e1/.trash-boot").exists());

    server.shutdown().await;
}
