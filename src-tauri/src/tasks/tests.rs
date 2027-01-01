//! A whole task against a scripted engine and a real folder.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::state::AppStateConfig;

/// An app whose engine answers every question with `reply`, and a folder with two notes.
async fn app(reply: &str) -> (Arc<AppState>, tempfile::TempDir, PathBuf) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let delta = json!({"choices": [{"delta": {"content": reply}, "finish_reason": "stop"}]});
    let sse = format!("data: {delta}\n\ndata: [DONE]\n\n");
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = vec![0_u8; 64 * 1024];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let answer = if buf[..n].starts_with(b"POST ") {
                format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}", sse.len())
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
            };
            let _ = sock.write_all(answer.as_bytes()).await;
        }
    });
    let root = tempfile::tempdir().unwrap();
    let (data, work) = (root.path().join("data"), root.path().join("work"));
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("a.md"), "one\ntwo\n").unwrap();
    std::fs::write(work.join("b.md"), "bee\n").unwrap();
    let state = AppState::init(AppStateConfig {
        data_dir: data,
        extra_app_origins: Vec::new(),
        external_server_url: Some(url),
        external_server_api_key: None,
        local_engine_binary_override: None,
    })
    .await
    .expect("init state");
    let state = Arc::new(state);
    crate::commands::dispatch_command(&state, "update_settings", json!({ "activeModel": "mock" })).await.expect("set model");
    state.tasks.take_folder(Folder::open(&work).unwrap());
    (state, root, work)
}

async fn finished(state: &Arc<AppState>, kind: &str) -> TaskView {
    start(state, &json!({ "kind": kind, "instruction": "do it" })).unwrap();
    for _ in 0..400 {
        if !state.tasks.is_running() {
            return state.tasks.view();
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the task never ended: {:?}", state.tasks.view());
}

fn disk(work: &std::path::Path) -> Vec<(String, String)> {
    let listing = Folder::open(work).unwrap().list();
    let files = listing.entries.into_iter().filter(|e| !e.dir);
    files.map(|e| (e.path.clone(), std::fs::read_to_string(work.join(&e.path)).unwrap())).collect()
}

const REPLY: &str = "Here is what I would do.\n\
<file path=\"a.md\">\none\n2\n</file>\n\
<file path=\"new/c.md\">\nsea\n</file>\n\
<move from=\"b.md\" to=\"old/b.md\"/>\n\
<file path=\"../escape.md\">\nno\n</file>\n\
<move from=\"b.md\" to=\"/tmp/b.md\"/>";

#[tokio::test]
async fn nothing_is_written_before_the_person_agrees_and_all_of_it_can_be_undone() {
    let (state, root, work) = app(REPLY).await;
    let before = disk(&work);
    let view = finished(&state, "transform").await;

    assert_eq!((view.status, view.error.as_deref()), (Status::Review, None));
    assert_eq!(view.answer, "Here is what I would do.");
    let shown: Vec<_> = view.changes.iter().map(|c| (c.action, c.path.as_str(), c.added, c.removed)).collect();
    assert_eq!(shown, [("edit", "a.md", 1, 1), ("create", "new/c.md", 1, 0), ("move", "old/b.md", 0, 0)]);
    let skipped: Vec<_> = view.skipped.iter().map(|s| (s.path.as_str(), s.reason)).collect();
    assert_eq!(skipped, [("../escape.md", Refused::Outside), ("b.md", Refused::Outside)]);
    assert!(view.steps.iter().all(|s| s.state == StepState::Done));
    assert_eq!(disk(&work), before);

    // Only what was agreed to happens.
    let view = state.tasks.apply(&[0, 2]).unwrap();
    assert_eq!(view.changes.iter().map(|c| c.applied).collect::<Vec<_>>(), [true, false, true]);
    assert_eq!(disk(&work), [("a.md".into(), "one\n2\n".into()), ("old/b.md".into(), "bee\n".to_string())]);
    assert!(state.tasks.apply(&[1]).is_err(), "a proposal is applied once");

    let view = state.tasks.undo().unwrap();
    assert!(view.skipped.is_empty() && !view.can_undo);
    assert_eq!(disk(&work), before);
    assert!(!work.join("old").exists() && !root.path().join("escape.md").exists());
}

#[tokio::test]
async fn a_file_edited_meanwhile_is_left_alone() {
    let (state, _root, work) = app(REPLY).await;
    finished(&state, "transform").await;
    std::fs::write(work.join("a.md"), "mine\n").unwrap();
    let view = state.tasks.apply(&[0, 1]).unwrap();
    assert_eq!((view.changes[0].applied, view.changes[0].refused), (false, Some(Refused::Changed)));
    assert!(view.changes[1].applied);

    // Nor does undo take away what was written into a new file since.
    std::fs::write(work.join("new/c.md"), "sea and more\n").unwrap();
    let view = state.tasks.undo().unwrap();
    assert_eq!(view.skipped, [Skipped { path: "new/c.md".into(), reason: Refused::Changed }]);
    let texts: Vec<String> = disk(&work).into_iter().map(|(_, text)| text).collect();
    assert_eq!(texts, ["mine\n", "bee\n", "sea and more\n"]);
}

#[tokio::test]
async fn all_refused_changes_keep_status_in_review() {
    let (state, _root, work) = app("<file path=\"a.md\">\none\n2\n</file>").await;
    finished(&state, "transform").await;
    std::fs::write(work.join("a.md"), "edited elsewhere\n").unwrap();
    let view = state.tasks.apply(&[0]).unwrap();
    assert_eq!(view.status, Status::Review);
    assert!(!view.can_undo);
    assert_eq!((view.changes[0].applied, view.changes[0].refused), (false, Some(Refused::Changed)));
    assert_eq!(std::fs::read_to_string(work.join("a.md")).unwrap(), "edited elsewhere\n");
}

#[tokio::test]
async fn a_file_that_was_not_read_in_full_is_never_replaced() {
    let (state, _root, work) = app("<file path=\"a.md\">\nshort\n</file>").await;
    std::fs::write(work.join("a.md"), "long line\n".repeat(folder::MAX_TEXT_BYTES / 8)).unwrap();
    let view = finished(&state, "transform").await;
    assert_eq!(view.status, Status::Answered);
    assert_eq!(view.skipped, [Skipped { path: "a.md".into(), reason: Refused::Unread }]);
}
