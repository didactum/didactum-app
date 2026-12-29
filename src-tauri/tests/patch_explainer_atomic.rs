use std::sync::Arc;

use didactum_desktop_lib::state::{AppState, AppStateConfig};
use didactum_desktop_lib::tutor_host::AppTutorHost;
use protocol::{Difficulty, ExplainerKind};
use tutor::{CreateExplainerRequest, PatchExplainerRequest, TutorHost};

#[tokio::test]
async fn patch_explainer_blob_failure_leaves_current_version_unchanged() {
    let dir = std::env::temp_dir().join(format!("didactum-patch-atomic-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.clone(),
            extra_app_origins: Vec::new(),
            external_server_url: Some("http://127.0.0.1:9".to_string()),
            external_server_api_key: None,
            local_engine_binary_override: None,
        })
        .await
        .expect("init state"),
    );
    let host = AppTutorHost::new(Arc::clone(&state));
    let created = host
        .create_explainer(CreateExplainerRequest {
            title: "Atomic".into(),
            slug: "atomic".into(),
            kind: ExplainerKind::Explainer,
            difficulty: Difficulty::Introductory,
            summary: "s".into(),
            subject_name: None,
            topic_name: None,
            tags: Vec::new(),
            html: "<!doctype html><html><body>v1</body></html>".into(),
            version_note: "first".into(),
        })
        .await
        .expect("create");

    // A symlink squatting on the next version directory makes the blob write refuse.
    let parent = state.profiles.active().blobs.root().join("explainers").join(&created.explainer_id);
    std::os::unix::fs::symlink(&dir, parent.join("v2")).expect("plant symlink");

    let patch = |html: &str| PatchExplainerRequest {
        explainer_id: created.explainer_id.clone(),
        title: None,
        summary: None,
        difficulty: None,
        tags: None,
        html: html.to_string(),
        version_note: "second".into(),
    };
    host.patch_explainer(patch("<!doctype html><html><body>v2</body></html>"))
        .await
        .expect_err("blob write must fail");
    let after = state.db().get_explainer(&created.explainer_id).expect("explainer");
    assert_eq!(after.summary.current_version, 1, "a failed blob write must not advance the version");

    let _ = std::fs::remove_dir_all(&dir);
}
