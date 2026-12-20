use db::{
    AppendMessageInput, CreateExplainerInput, DidactumDb, NewFlashcard, SaveAttachmentInput,
    RETENTION_SECS,
};
use protocol::types::{
    DeletedItemKind, FlashcardRating, LinkRelation, SearchQuery, SearchScope,
};

#[test]
fn soft_delete_and_restore_preserves_cards_schedule_attempts_and_skips_queries() {
    let db = DidactumDb::open_in_memory().expect("open db");

    let prereq = db
        .create_explainer(CreateExplainerInput {
            title: "Algebra Basics".to_string(),
            subject: Some("Mathematics".to_string()),
            topic: Some("Foundations".to_string()),
            html_body: "<p>Algebra foundations</p>".to_string(),
            ..Default::default()
        })
        .expect("create prereq");

    let lesson = db
        .create_explainer(CreateExplainerInput {
            title: "Wave Interference".to_string(),
            subject: Some("Physics".to_string()),
            topic: Some("Optics".to_string()),
            tags: vec!["optics".to_string()],
            html_body: "<p>Constructive and destructive interference</p>".to_string(),
            ..Default::default()
        })
        .expect("create lesson");
    let id = lesson.summary.id.clone();

    db.link_explainers(&id, &prereq.summary.id, LinkRelation::Prerequisite)
        .expect("link");

    let new_cards: Vec<NewFlashcard> = (0..12)
        .map(|i| NewFlashcard {
            front: format!("Interference question {i}"),
            back: format!("Answer {i}"),
            hint: Some(format!("Hint {i}")),
        })
        .collect();
    let cards = db.add_flashcards(&id, new_cards).expect("add 12 cards");
    assert_eq!(cards.len(), 12);

    // Rate half the cards so they have varied SM-2 schedules and due_at timestamps.
    for (idx, card) in cards.iter().enumerate() {
        let rating = match idx % 4 {
            0 => FlashcardRating::Good,
            1 => FlashcardRating::Easy,
            2 => FlashcardRating::Hard,
            _ => continue,
        };
        db.rate_flashcard(&card.id, rating).expect("rate card");
    }

    let before_detail = db.get_explainer(&id).expect("detail before delete");
    let expected_due: Vec<(String, i64, i64, i64)> = before_detail
        .flashcards
        .iter()
        .map(|c| (c.id.clone(), c.due_at, c.interval_days, c.repetitions))
        .collect();

    let att1 = db
        .record_quiz_attempt(&id, 3, 5, vec!["phase shift".to_string()])
        .expect("attempt 1");
    let att2 = db
        .record_quiz_attempt(&id, 5, 5, Vec::new())
        .expect("attempt 2");
    db.record_misconception(&id, "phase shift", "adds amplitudes", "adds waves with phase")
        .expect("misconception");

    // Soft delete: disappears from every active query, appears in Recently Deleted.
    db.delete_explainer(&id).expect("soft delete");

    assert!(db.get_explainer(&id).is_err());
    assert!(db.list_explainers(&SearchQuery::default()).unwrap().iter().all(|e| e.id != id));
    assert!(db
        .search(&SearchQuery { q: "interference".to_string(), ..Default::default() })
        .unwrap()
        .is_empty());
    assert!(db
        .search(&SearchQuery {
            q: "Interference question".to_string(),
            scope: Some(SearchScope::Flashcards),
            ..Default::default()
        })
        .unwrap()
        .is_empty());
    assert!(db.list_due_flashcards(None, None).unwrap().is_empty());
    assert!(db.list_open_misconceptions(None).unwrap().is_empty());
    assert!(db.list_concept_graph(None).unwrap().edges.is_empty());
    let stats_deleted = db.get_study_stats().unwrap();
    assert_eq!(stats_deleted.total_explainers, 1);
    assert_eq!(stats_deleted.total_flashcards, 0);
    assert_eq!(stats_deleted.total_quizzes_taken, 0);

    let trash = db.list_recently_deleted().expect("trash list");
    assert_eq!(trash.len(), 1);
    assert_eq!(trash[0].item_type, DeletedItemKind::Explainer);
    assert_eq!(trash[0].id, id);
    assert_eq!(trash[0].item_count, 12);

    // Restore: all 12 cards keep exact due_at/schedule, both attempts and search return.
    let restored = db.restore_explainer(&id).expect("restore");
    assert_eq!(restored.flashcards.len(), 12);
    let actual_due: Vec<(String, i64, i64, i64)> = restored
        .flashcards
        .iter()
        .map(|c| (c.id.clone(), c.due_at, c.interval_days, c.repetitions))
        .collect();
    assert_eq!(actual_due, expected_due);

    assert_eq!(restored.recent_quizzes.len(), 2);
    let quiz_ids: Vec<&str> = restored.recent_quizzes.iter().map(|q| q.id.as_str()).collect();
    assert!(quiz_ids.contains(&att1.id.as_str()));
    assert!(quiz_ids.contains(&att2.id.as_str()));
    assert_eq!(restored.links.len(), 1);
    assert_eq!(db.list_open_misconceptions(Some(&id)).unwrap().len(), 1);
    assert_eq!(
        db.search(&SearchQuery {
            q: "interference".to_string(),
            scope: Some(SearchScope::Explainers),
            ..Default::default()
        })
        .unwrap()
        .len(),
        1
    );
    assert_eq!(
        db.search(&SearchQuery {
            q: "Interference question".to_string(),
            scope: Some(SearchScope::Flashcards),
            ..Default::default()
        })
        .unwrap()
        .len(),
        12
    );
    assert!(db.list_recently_deleted().unwrap().is_empty());
}

#[test]
fn conversation_soft_delete_restore_and_30_day_purge_boundary() {
    let db = DidactumDb::open_in_memory().expect("open db");

    let lesson = db
        .create_explainer(CreateExplainerInput {
            title: "Thermodynamics".to_string(),
            html_body: "<p>Entropy</p>".to_string(),
            ..Default::default()
        })
        .expect("create explainer");

    let conv = db
        .create_conversation("Thermo Q&A", None, Some(&lesson.summary.id))
        .expect("create conv");
    let att = db
        .save_attachment(SaveAttachmentInput {
            conversation_id: Some(conv.id.clone()),
            message_id: None,
            filename: "thermo.pdf".to_string(),
            mime_type: "application/pdf".to_string(),
            byte_size: 42,
            sha256: "a".repeat(64),
            storage_path: "attachments/blob-thermo/thermo.pdf".to_string(),
            extracted_text: Some("Carnot efficiency".to_string()),
            page_count: Some(1),
            source_app: None,
        })
        .expect("save att");
    db.append_message(AppendMessageInput {
        conversation_id: conv.id.clone(),
        role: "user".to_string(),
        content: "Explain Carnot cycle".to_string(),
        reasoning: None,
        tool_calls: Vec::new(),
        attachment_ids: vec![att.id.clone()],
    })
    .expect("append msg");

    db.delete_conversation(&conv.id).expect("delete conv");
    assert!(db.list_conversations(None).unwrap().is_empty());
    assert!(db.get_conversation(&conv.id).is_err());
    assert!(db.list_messages(&conv.id).is_err());
    assert!(db.list_attachments(None).unwrap().is_empty());
    assert!(db
        .search(&SearchQuery { q: "Carnot".to_string(), ..Default::default() })
        .unwrap()
        .is_empty());

    let trash = db.list_recently_deleted().expect("trash");
    assert_eq!(trash.len(), 1);
    assert_eq!(trash[0].item_type, DeletedItemKind::Conversation);
    assert_eq!(trash[0].id, conv.id);
    assert_eq!(trash[0].item_count, 1);

    let restored = db.restore_conversation(&conv.id).expect("restore conv");
    assert_eq!(restored.message_count, 1);
    assert_eq!(db.list_messages(&conv.id).unwrap().len(), 1);
    assert_eq!(db.list_attachments(None).unwrap().len(), 1);
    assert_eq!(
        db.search(&SearchQuery { q: "Carnot".to_string(), scope: Some(SearchScope::Messages), ..Default::default() })
            .unwrap()
            .len(),
        1
    );

    // Delete both and test 30-day purge boundary.
    db.delete_explainer(&lesson.summary.id).expect("delete lesson");
    db.delete_conversation(&conv.id).expect("delete conv again");
    let deleted_at = db
        .list_recently_deleted()
        .unwrap()
        .iter()
        .map(|i| i.deleted_at)
        .max()
        .unwrap();

    // Under 30 days: untouched.
    let under = db
        .purge_expired_deleted_at(deleted_at + RETENTION_SECS - 1)
        .expect("purge under 30d");
    assert!(under.explainer_ids.is_empty());
    assert!(under.conversation_ids.is_empty());
    assert_eq!(db.list_recently_deleted().unwrap().len(), 2);

    // At 30 days: hard-purged, including attachment IDs.
    let expired = db
        .purge_expired_deleted_at(deleted_at + RETENTION_SECS)
        .expect("purge at 30d");
    assert_eq!(expired.explainer_ids, vec![lesson.summary.id]);
    assert_eq!(expired.conversation_ids, vec![conv.id]);
    assert_eq!(expired.attachment_ids, vec!["blob-thermo".to_string()]);
    assert!(db.list_recently_deleted().unwrap().is_empty());
}
