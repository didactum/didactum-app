//! Session checkpoints: the in-flight study state a relaunch must find exactly as it was left.

use db::{DidactumDb, CHECKPOINT_KINDS};

fn reopen(path: &std::path::Path) -> DidactumDb {
    DidactumDb::open(path).expect("reopen")
}

#[test]
fn session_checkpoint_all_kinds_survive_a_kill() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("didactum.db");
    let db = DidactumDb::open(&path).expect("open");
    for kind in CHECKPOINT_KINDS {
        db.save_session_checkpoint(kind, "a", &format!(r#"{{"kind":"{kind}"}}"#)).expect("save");
    }
    // The process dies without closing anything; the next launch opens the same file.
    std::mem::forget(db);
    let found = reopen(&path).take_session_checkpoints().expect("list");
    let mut kinds: Vec<_> = found.iter().map(|c| c.kind.as_str()).collect();
    kinds.sort_unstable();
    let mut want = CHECKPOINT_KINDS.to_vec();
    want.sort_unstable();
    assert_eq!(kinds, want);
    assert!(found.iter().all(|c| c.payload.contains(&c.kind)));
}

#[test]
fn session_checkpoint_replaces_and_clears() {
    let db = DidactumDb::open_in_memory().expect("open");
    db.save_session_checkpoint("chat_draft", "", r#"{"text":"he"}"#).unwrap();
    db.save_session_checkpoint("chat_draft", "", r#"{"text":"hello"}"#).unwrap();
    db.save_session_checkpoint("teachback_draft", "review", r#"{"text":"x"}"#).unwrap();
    db.save_session_checkpoint("teachback_draft", "stage:e1", r#"{"text":"y"}"#).unwrap();
    let all = db.take_session_checkpoints().unwrap();
    assert_eq!(all.len(), 3);
    assert!(all.iter().any(|c| c.kind == "chat_draft" && c.payload.contains("hello")));
    db.clear_session_checkpoint("teachback_draft", "review").unwrap();
    db.clear_session_checkpoint("teachback_draft", "review").unwrap();
    let left = db.take_session_checkpoints().unwrap();
    assert_eq!(left.len(), 2);
    assert!(left.iter().any(|c| c.scope == "stage:e1"));
}

#[test]
fn session_checkpoint_rejects_unknown_kinds_and_bad_payloads() {
    let db = DidactumDb::open_in_memory().expect("open");
    assert!(db.save_session_checkpoint("sneaky", "", "{}").is_err());
    assert!(db.save_session_checkpoint("chat_draft", "", "not json").is_err());
    assert!(db.save_session_checkpoint("chat_draft", "", &format!("\"{}\"", "x".repeat(600 * 1024))).is_err());
    assert!(db.take_session_checkpoints().unwrap().is_empty());
}
