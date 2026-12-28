//! Guards for tool-first recall of past chats: where an artifact came from, and the bounded,
//! plain-text reads the tutor gets.

use db::{AppendMessageInput, CreateExplainerInput, DidactumDb};
use protocol::types::TrailOrigin;

fn say(db: &DidactumDb, chat: &str, role: &str, content: &str) -> String {
    db.append_message(AppendMessageInput {
        conversation_id: chat.to_string(),
        role: role.to_string(),
        content: content.to_string(),
        reasoning: None,
        tool_calls: Vec::new(),
        attachment_ids: Vec::new(),
    })
    .expect("append")
    .id
}

fn chat(db: &DidactumDb, title: &str) -> String {
    db.create_conversation(title, None, None).expect("chat").id
}

fn lesson(db: &DidactumDb, title: &str) -> (String, String) {
    let detail = db
        .create_explainer(CreateExplainerInput {
            title: title.to_string(),
            html_body: "<p>body</p>".to_string(),
            ..Default::default()
        })
        .expect("lesson");
    (detail.summary.id, detail.summary.slug)
}

#[test]
fn an_artifact_names_the_chat_and_reply_that_made_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = DidactumDb::open(&dir.path().join("didactum.db")).expect("db");
    let (id, _) = lesson(&db, "Tides");
    assert_eq!(db.get_explainer(&id).expect("detail").origin_chat, None);

    let looked = chat(&db, "Just looking");
    db.record_trail(&looked, &id, None, TrailOrigin::Opened).expect("opened");
    let origin = db.get_explainer(&id).expect("detail").origin_chat.expect("fallback");
    assert_eq!((origin.conversation_id.as_str(), origin.message_id), (looked.as_str(), None));

    let made = chat(&db, "Why tides?");
    say(&db, &made, "user", "teach me tides");
    db.record_trail(&made, &id, None, TrailOrigin::Made).expect("made");
    let reply = say(&db, &made, "assistant", "Here it is.");
    db.attach_trail_to_message(&made, &reply).expect("attach");
    let origin = db.get_explainer(&id).expect("detail").origin_chat.expect("origin");
    assert_eq!(origin.conversation_id, made);
    assert_eq!(origin.conversation_title, "Why tides?");
    assert_eq!(origin.message_id, Some(reply));

    db.delete_conversation(&made).expect("delete");
    let origin = db.get_explainer(&id).expect("detail").origin_chat.expect("live chat");
    assert_eq!(origin.conversation_id, looked, "a deleted chat is never offered");
}

#[test]
fn reading_a_chat_is_windowed_capped_and_free_of_pages() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = DidactumDb::open(&dir.path().join("didactum.db")).expect("db");
    let c = chat(&db, "Long chat");
    let ids: Vec<String> = (0..20)
        .map(|n| say(&db, &c, "user", &format!("turn {n} {}", "word ".repeat(300))))
        .collect();
    let page = say(
        &db,
        &c,
        "assistant",
        "Since a<b and Vec<T> hold, see:\n```html\n<div>FENCED</div>\n```\n<stage>\nput SECRETBOARD\n</stage>\n<script>SECRETSCRIPT()</script><p>Done.</p>",
    );

    let latest = db.read_conversation_window(&c, None, 0).expect("latest");
    assert_eq!(latest.total_messages, 21);
    assert_eq!(latest.messages.len(), 8);
    let total: usize = latest.messages.iter().map(|m| m.text.chars().count()).sum();
    assert!(total <= 4_000, "window carried {total} chars");
    let last = latest.messages.last().expect("last");
    assert_eq!(last.id, page);
    assert_eq!(last.text, "Since a<b and Vec<T> hold, see: [code] [board] Done.");

    let around = db.read_conversation_window(&c, Some(&ids[5]), 3).expect("around");
    let got: Vec<&str> = around.messages.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(got, [&ids[4], &ids[5], &ids[6]]);

    assert!(db.read_conversation_window(&c, Some("elsewhere"), 3).is_err());
}

#[test]
fn past_chats_are_found_by_words_and_by_artifact() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = DidactumDb::open(&dir.path().join("didactum.db")).expect("db");
    let (id, slug) = lesson(&db, "Buoyancy");
    let made = chat(&db, "Boats");
    db.record_trail(&made, &id, None, TrailOrigin::Made).expect("made");
    let reply = say(&db, &made, "assistant", "A hull floats by displacement.");
    db.attach_trail_to_message(&made, &reply).expect("attach");
    let other = chat(&db, "Elsewhere");
    say(&db, &other, "user", "what is displacement?");

    let by_words = db.search_conversations(Some("displacement"), None, 5).expect("words");
    assert_eq!(by_words.len(), 2);

    let both = db.search_conversations(Some("displacement"), Some(&slug), 5).expect("both");
    let by_artifact = db.search_conversations(None, Some(&id), 5).expect("artifact");
    for found in [both, by_artifact] {
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].conversation_id, made);
        assert_eq!(found[0].message_id.as_deref(), Some(reply.as_str()));
        assert!(found[0].snippet.contains("displacement"));
        assert_eq!(found[0].linked_explainers[0].explainer_id, id);
    }

    assert!(db.search_conversations(Some("?!"), None, 5).expect("noise").is_empty());
}
