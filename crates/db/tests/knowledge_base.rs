use std::time::Instant;

use db::{
    export_standalone_html, extract_plain_text, parse_search_query, AppendMessageInput,
    CreateExplainerInput, DbError, DidactumDb, MasteryBand, NewFlashcard, OrganizeExplainerInput,
    SaveAttachmentInput, SaveSourceWorkInput, ExportAppearance, ExportAssets, EASE_FLOOR,
};
use protocol::locale::resolve_locale;
use protocol::types::{
    Difficulty, ExplainerKind, FlashcardRating, LinkRelation, SearchQuery, SearchScope,
    ToolCallRecord,
};
use serde_json::json;
use tempfile::tempdir;

#[test]
fn wal_db_taxonomy_explainer_lifecycle_and_fts_sync() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("didactum.sqlite");
    let db = DidactumDb::open(&db_path).expect("open wal db");

    // Auto-creates subject & topic, extracts HTML text, deduplicates slugs.
    let e1 = db
        .create_explainer(CreateExplainerInput {
            title: "Wave-Particle Duality".to_string(),
            kind: ExplainerKind::Explainer,
            difficulty: Difficulty::Intermediate,
            summary: "Photons exhibit both wave interference and particle quanta.".to_string(),
            subject: Some("Physics".to_string()),
            topic: Some("Quantum Mechanics".to_string()),
            tags: vec!["optics".to_string(), "quanta".to_string()],
            pinned: true,
            html_body: "<html><head><style>.h{color:red}</style><script>bad()</script></head>\
                        <body><h1>Double Slit</h1><p>Interference fringes emerge.</p></body></html>"
                .to_string(),
            ..Default::default()
        })
        .expect("create e1");
    assert_eq!(e1.summary.slug, "wave-particle-duality");
    assert_eq!(e1.summary.current_version, 1);
    assert_eq!(e1.versions.len(), 1);

    let e2 = db
        .create_explainer(CreateExplainerInput {
            title: "Wave-Particle Duality".to_string(),
            subject: Some("Physics".to_string()),
            topic: Some("Quantum Mechanics".to_string()),
            html_body: "<p>Second edition</p>".to_string(),
            ..Default::default()
        })
        .expect("create e2");
    assert_eq!(e2.summary.slug, "wave-particle-duality-2");

    // Version update refreshes FTS body.
    let e1_v2 = db
        .record_explainer_version(
            &e1.summary.id,
            "<p>Photoelectric threshold frequency proves photon quanta.</p>",
            "Added photoelectric section",
            None,
            None,
        )
        .expect("record version");
    assert_eq!(e1_v2.summary.current_version, 2);
    assert_eq!(e1_v2.versions.len(), 2);

    let hits = db
        .search(&SearchQuery {
            q: "photoelectric".to_string(),
            scope: Some(SearchScope::Explainers),
            ..Default::default()
        })
        .expect("search v2 body");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, e1.summary.id);
    assert!(hits[0].snippet.contains("<mark>"));

    // Subject rename updates explainer_fts immediately; summary still mentions interference,
    // and v2 body mentions photoelectric. Old subject name no longer matches.
    let sub_id = e1.summary.subject_id.clone().expect("subject id");
    db.rename_subject(&sub_id, "Modern Physics")
        .expect("rename subject");
    let old_sub = db
        .search(&SearchQuery {
            q: "sub:Physics photoelectric".to_string(),
            scope: Some(SearchScope::Explainers),
            ..Default::default()
        })
        .expect("search old subject");
    assert!(old_sub.is_empty());
    let after_rename = db
        .search(&SearchQuery {
            q: "sub:\"Modern Physics\" interference".to_string(),
            scope: Some(SearchScope::Explainers),
            ..Default::default()
        })
        .expect("search renamed subject");
    assert_eq!(after_rename.len(), 1);
    let after_rename2 = db
        .search(&SearchQuery {
            q: "sub:\"Modern Physics\" photoelectric".to_string(),
            scope: Some(SearchScope::Explainers),
            ..Default::default()
        })
        .expect("search renamed subject v2");
    assert_eq!(after_rename2.len(), 1);

    // Organize explainer moves subject/topic/tags/kind and re-syncs FTS.
    let organized = db
        .organize_explainer(
            &e1.summary.slug,
            OrganizeExplainerInput {
                subject: Some(Some("Chemistry".to_string())),
                topic: Some(Some("Spectroscopy".to_string())),
                kind: Some(ExplainerKind::Lesson),
                tags: Some(vec!["spectroscopy".to_string()]),
                ..Default::default()
            },
        )
        .expect("organize");
    assert_eq!(organized.summary.subject_name.as_deref(), Some("Chemistry"));
    assert_eq!(organized.summary.kind, ExplainerKind::Lesson);

    let chem_hits = db
        .search(&SearchQuery {
            q: "sub:chemistry tag:spectroscopy photoelectric".to_string(),
            scope: Some(SearchScope::Explainers),
            ..Default::default()
        })
        .expect("search after organize");
    assert_eq!(chem_hits.len(), 1);

    // State optimistic concurrency & store patch.
    let rev1 = db
        .update_explainer_state(&e1.summary.id, json!({"step": 2}), Some(0))
        .expect("update state rev 0->1");
    assert_eq!(rev1, 1);
    let conflict = db.update_explainer_state(&e1.summary.id, json!({"step": 3}), Some(0));
    assert!(matches!(conflict, Err(DbError::Conflict(_))));

    let store = db
        .patch_explainer_store(
            &e1.summary.id,
            &[
                ("score".into(), Some("95".into())),
                ("temp".into(), Some("x".into())),
            ],
        )
        .expect("patch store set");
    assert_eq!(store["score"], "95");
    let store2 = db
        .patch_explainer_store(&e1.summary.id, &[("temp".into(), None)])
        .expect("patch store delete");
    assert!(store2.get("temp").is_none());

    // Delete explainer removes its FTS rows too.
    db.delete_explainer(&e1.summary.id).expect("delete e1");
    let gone = db
        .search(&SearchQuery {
            q: "photoelectric".to_string(),
            scope: Some(SearchScope::Explainers),
            ..Default::default()
        })
        .expect("search after delete");
    assert!(gone.is_empty());

    // Tree reflects remaining explainers; rename/delete topic & subject keep FTS synchronized.
    let tree = db.list_subjects_tree().expect("subjects tree");
    let modern = tree.iter().find(|s| s.name == "Modern Physics").unwrap();
    assert_eq!(modern.explainer_count, 1);
    let qm_topic_id = modern.topics[0].id.clone();
    db.rename_topic(&qm_topic_id, "Wave Optics")
        .expect("rename topic");
    let topic_listed = db
        .list_explainers(&SearchQuery {
            q: "topic:\"Wave Optics\"".to_string(),
            ..Default::default()
        })
        .expect("list_explainers by topic facet");
    assert_eq!(topic_listed.len(), 1);
    db.delete_topic(&qm_topic_id).expect("delete topic");
    db.delete_subject(&modern.id).expect("delete subject");
    let after_sub_del = db
        .search(&SearchQuery {
            q: "sub:\"Modern Physics\" second".to_string(),
            scope: Some(SearchScope::Explainers),
            ..Default::default()
        })
        .expect("search after subject delete");
    assert!(after_sub_del.is_empty());
}

#[test]
fn faceted_search_parser_and_punctuation_escaping() {
    let db = DidactumDb::open_in_memory().expect("in-memory db");

    let cpp = db
        .create_explainer(CreateExplainerInput {
            title: "C++ Move Semantics & Templates".to_string(),
            kind: ExplainerKind::Cheatsheet,
            summary: "Rvalue references and O(n^2) vs O(n log n) sorting.".to_string(),
            subject: Some("Computer Science".to_string()),
            topic: Some("Algorithms".to_string()),
            tags: vec!["cpp".to_string(), "complexity".to_string()],
            pinned: true,
            html_body: "<p>Avoid O(n^2) loops in C++ hot paths; use \"std::move\".</p>".to_string(),
            ..Default::default()
        })
        .expect("create cpp");

    // Add a due flashcard so `due:today` matches.
    db.add_flashcards(
        &cpp.summary.id,
        vec![NewFlashcard {
            front: "Complexity of std::sort in C++?".to_string(),
            back: "O(n log n) worst-case via Introsort.".to_string(),
            hint: Some("Avoids O(n^2) quicksort pivot worst case".to_string()),
        }],
    )
    .expect("add flashcard");

    // Create a second explainer with high mastery to test `mastery:low`.
    let mastered = db
        .create_explainer(CreateExplainerInput {
            title: "Mastered C++ Basics".to_string(),
            kind: ExplainerKind::Lesson,
            subject: Some("Computer Science".to_string()),
            topic: Some("Algorithms".to_string()),
            tags: vec!["cpp".to_string()],
            html_body: "<p>C++ fundamentals</p>".to_string(),
            ..Default::default()
        })
        .expect("create mastered");
    db.log_mastery(&mastered.summary.id, 0.9).expect("log mastery");

    // Verify parser extracts all facets cleanly.
    let q = SearchQuery {
        q: "sub:\"Computer Science\" kind:cheatsheet tag:cpp due:today mastery:low is:pinned C++ O(n^2)"
            .to_string(),
        ..Default::default()
    };
    let parsed = parse_search_query(&q);
    assert_eq!(parsed.subject.as_deref(), Some("Computer Science"));
    assert_eq!(parsed.kind, Some(ExplainerKind::Cheatsheet));
    assert_eq!(parsed.tag.as_deref(), Some("cpp"));
    assert!(parsed.due_only);
    assert!(parsed.pinned_only);
    assert_eq!(parsed.mastery_band, Some(MasteryBand::Low));
    assert_eq!(parsed.text_tokens, vec!["C++", "O(n^2)"]);

    // Execute full faceted + punctuation search without FTS5 syntax errors.
    let hits_all = db.search(&q).expect("faceted punctuation search all");
    assert!(hits_all.iter().any(|h| h.hit_type == "explainer" && h.id == cpp.summary.id));
    assert!(hits_all.iter().any(|h| h.hit_type == "flashcard"));

    let mut q_exp = q.clone();
    q_exp.scope = Some(SearchScope::Explainers);
    let hits = db.search(&q_exp).expect("faceted punctuation search explainers");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, cpp.summary.id);
    assert!(hits[0].snippet.contains("<mark>"));

    // Hostile punctuation-only / operator-heavy queries must NEVER throw FTS5 syntax errors.
    for hostile in [
        "+++ --- *** ???",
        "\"unclosed quote C++",
        "AND OR NOT NEAR \"\" () ^foo",
        "O(n^2) \"std::move\" --fast",
    ] {
        let res = db.search(&SearchQuery {
            q: hostile.to_string(),
            ..Default::default()
        });
        assert!(res.is_ok(), "hostile query failed: {hostile} -> {res:?}");
    }
}

#[test]
fn benchmark_1000_explainers_fts5_under_50ms() {
    let dir = tempdir().expect("tempdir");
    let db = DidactumDb::open(&dir.path().join("bench.sqlite")).expect("open bench db");

    db.upsert_subject("Algorithms", None, None, None)
        .expect("subject");
    db.upsert_subject("Physics", None, None, None)
        .expect("subject");

    for i in 0..1000 {
        let is_target = i == 776;
        let subject = if i % 2 == 0 { "Algorithms" } else { "Physics" };
        let title = if is_target {
            "Eigenvalue Spectral Clustering Guide".to_string()
        } else {
            format!("Concept Module {i} on Stochastic Dynamics")
        };
        let body = if is_target {
            "<p>Principal component eigenvalue decomposition converges rapidly.</p>".to_string()
        } else {
            format!("<p>Lesson body number {i} discussing differential operators and entropy.</p>")
        };
        db.create_explainer(CreateExplainerInput {
            title,
            kind: ExplainerKind::Explainer,
            summary: format!("Summary note {i}"),
            subject: Some(subject.to_string()),
            tags: vec![if is_target { "spectral" } else { "general" }.to_string()],
            html_body: body,
            ..Default::default()
        })
        .expect("seed explainer");
    }

    let start = Instant::now();
    let hits = db
        .search(&SearchQuery {
            q: "sub:algorithms eigenvalue".to_string(),
            scope: Some(SearchScope::Explainers),
            ..Default::default()
        })
        .expect("fts5 benchmark query");
    let elapsed = start.elapsed();
    let elapsed_ms = elapsed.as_secs_f64() * 1000.0;
    eprintln!("[bench] 1000-explainer FTS5 faceted query took {elapsed_ms:.2} ms");

    assert_eq!(hits.len(), 1);
    assert!(hits[0].title.contains("Eigenvalue"));
    assert!(
        elapsed_ms < 50.0,
        "1,000-explainer FTS5 query exceeded 50ms budget: {elapsed_ms:.2}ms"
    );
}

#[test]
fn sm2_progression_ease_floor_and_mastery_rollup() {
    let db = DidactumDb::open_in_memory().expect("in-memory db");
    let exp = db
        .create_explainer(CreateExplainerInput {
            title: "Spaced Repetition Theory".to_string(),
            subject: Some("Cognitive Science".to_string()),
            topic: Some("Memory".to_string()),
            html_body: "<p>Active recall strengthens synapses.</p>".to_string(),
            ..Default::default()
        })
        .expect("create exp");

    let cards = db
        .add_flashcards(
            &exp.summary.id,
            vec![
                NewFlashcard {
                    front: "Card A".to_string(),
                    back: "Answer A".to_string(),
                    hint: None,
                },
                NewFlashcard {
                    front: "Card B".to_string(),
                    back: "Answer B".to_string(),
                    hint: Some("Hint B".to_string()),
                },
            ],
        )
        .expect("add cards");
    assert_eq!(cards.len(), 2);

    let due = db
        .list_due_flashcards(Some(&exp.summary.id), None)
        .expect("due cards");
    assert_eq!(due.len(), 2);

    // Repeated Again drives ease down to floor 1.3 and never below.
    let mut card_a = cards[0].clone();
    for expected_lapses in 1..=5 {
        card_a = db
            .rate_flashcard(&card_a.id, FlashcardRating::Again)
            .expect("rate Again");
        assert_eq!(card_a.repetitions, 0);
        assert_eq!(card_a.lapses, expected_lapses);
        assert!(card_a.ease_factor >= EASE_FLOOR);
    }
    assert!((card_a.ease_factor - EASE_FLOOR).abs() < 1e-9);

    // Progress Card B across Hard -> Good -> Easy.
    let hard = db
        .rate_flashcard(&cards[1].id, FlashcardRating::Hard)
        .expect("rate Hard");
    assert_eq!(hard.repetitions, 1);
    assert_eq!(hard.interval_days, 1);
    assert!(hard.ease_factor < 2.5);

    let good = db
        .rate_flashcard(&cards[1].id, FlashcardRating::Good)
        .expect("rate Good");
    assert_eq!(good.repetitions, 2);
    assert_eq!(good.interval_days, 6);

    let easy = db
        .rate_flashcard(&cards[1].id, FlashcardRating::Easy)
        .expect("rate Easy");
    assert_eq!(easy.repetitions, 3);
    assert!(easy.interval_days > good.interval_days);
    assert!(easy.ease_factor > good.ease_factor);

    // Parent explainer mastery_score & last_studied_at rolled up; due cards now 0.
    let refreshed = db.get_explainer(&exp.summary.id).expect("get exp");
    assert!(refreshed.summary.mastery_score > 0.0);
    assert!(refreshed.summary.last_studied_at.is_some());
    assert_eq!(refreshed.summary.due_cards, 0);

    // Topic mastery_pct populated in tree.
    let tree = db.list_subjects_tree().expect("tree");
    assert!(tree[0].topics[0].mastery_pct > 0.0);

    // Quiz attempt updates stats and recent_quizzes.
    let attempt = db
        .record_quiz_attempt(&exp.summary.id, 4, 5, vec!["Forgetting curve".into()])
        .expect("quiz attempt");
    assert!((attempt.score - 0.8).abs() < 1e-9);

    let stats = db.get_study_stats().expect("stats");
    assert_eq!(stats.total_explainers, 1);
    assert_eq!(stats.total_flashcards, 2);
    assert_eq!(stats.due_flashcards, 0);
    assert_eq!(stats.total_quizzes_taken, 1);
}

#[test]
fn prerequisite_dag_cycle_guard_and_related_edges() {
    let db = DidactumDb::open_in_memory().expect("in-memory db");
    let a = db
        .create_explainer(CreateExplainerInput {
            title: "Node A".into(),
            ..Default::default()
        })
        .unwrap();
    let b = db
        .create_explainer(CreateExplainerInput {
            title: "Node B".into(),
            ..Default::default()
        })
        .unwrap();
    let c = db
        .create_explainer(CreateExplainerInput {
            title: "Node C".into(),
            ..Default::default()
        })
        .unwrap();

    // Valid chain A -> B -> C and diamond A -> C.
    db.link_explainers(&a.summary.id, &b.summary.id, LinkRelation::Prerequisite)
        .expect("A -> B");
    db.link_explainers(&b.summary.id, &c.summary.id, LinkRelation::Prerequisite)
        .expect("B -> C");
    db.link_explainers(&a.summary.id, &c.summary.id, LinkRelation::Prerequisite)
        .expect("A -> C diamond allowed");

    // Cycle C -> A must be rejected with CycleDetected.
    let cycle_err = db.link_explainers(&c.summary.id, &a.summary.id, LinkRelation::Prerequisite);
    assert!(matches!(cycle_err, Err(DbError::CycleDetected(_))));

    // Self-loop rejected.
    let self_err = db.link_explainers(&a.summary.id, &a.summary.id, LinkRelation::Prerequisite);
    assert!(matches!(self_err, Err(DbError::InvalidInput(_))));

    // Related edges permit mutual/cyclic references.
    db.link_explainers(&c.summary.id, &a.summary.id, LinkRelation::Related)
        .expect("C related A");
    db.link_explainers(&a.summary.id, &c.summary.id, LinkRelation::Related)
        .expect("A related C");

    let graph = db.list_concept_graph(None).expect("graph");
    assert_eq!(graph.nodes.len(), 3);
    assert_eq!(graph.edges.len(), 5);
}

#[test]
fn transitive_prerequisite_cycle_without_diamond_is_rejected() {
    let db = DidactumDb::open_in_memory().expect("in-memory db");
    let a = db
        .create_explainer(CreateExplainerInput {
            title: "Hop 1".into(),
            ..Default::default()
        })
        .unwrap();
    let b = db
        .create_explainer(CreateExplainerInput {
            title: "Hop 2".into(),
            ..Default::default()
        })
        .unwrap();
    let c = db
        .create_explainer(CreateExplainerInput {
            title: "Hop 3".into(),
            ..Default::default()
        })
        .unwrap();

    // Pure chain A -> B -> C (no direct A -> C edge), so detecting C -> A requires multi-hop BFS.
    db.link_explainers(&a.summary.id, &b.summary.id, LinkRelation::Prerequisite)
        .expect("A -> B");
    db.link_explainers(&b.summary.id, &c.summary.id, LinkRelation::Prerequisite)
        .expect("B -> C");
    let err = db.link_explainers(&c.summary.id, &a.summary.id, LinkRelation::Prerequisite);
    assert!(
        matches!(err, Err(DbError::CycleDetected(_))),
        "expected transitive CycleDetected for C -> A via A -> B -> C, got {err:?}"
    );
}

#[test]
fn conversations_messages_attachments_settings_and_fts_cleanup() {
    let db = DidactumDb::open_in_memory().expect("in-memory db");
    let conv = db
        .create_conversation("Thermodynamics Tutoring", None, None)
        .expect("create conv");

    let att = db
        .save_attachment(SaveAttachmentInput {
            conversation_id: Some(conv.id.clone()),
            message_id: None,
            filename: "carnot-notes.pdf".to_string(),
            mime_type: "application/pdf".to_string(),
            byte_size: 2048,
            sha256: "deadbeef".to_string(),
            storage_path: "blobs/carnot-notes.pdf".to_string(),
            extracted_text: Some("Adiabatic expansion and isothermal compression.".to_string()),
            page_count: Some(3),
            source_app: None,
        })
        .expect("save attachment");

    let msg = db
        .append_message(AppendMessageInput {
            conversation_id: conv.id.clone(),
            role: "user".to_string(),
            content: "Explain Carnot efficiency limits.".to_string(),
            reasoning: None,
            tool_calls: vec![ToolCallRecord {
                id: "tc1".into(),
                name: "search_knowledge".into(),
                summary: "Searched thermodynamics".into(),
                explainer_id: None,
                ok: true,
                build: None,
            }],
            attachment_ids: vec![att.id.clone()],
        })
        .expect("append message");
    assert_eq!(msg.attachments.len(), 1);
    assert_eq!(msg.attachments[0].message_id.as_deref(), Some(msg.id.as_str()));

    let msg_hits = db
        .search(&SearchQuery {
            q: "Carnot".to_string(),
            scope: Some(SearchScope::Messages),
            ..Default::default()
        })
        .expect("search messages");
    assert_eq!(msg_hits.len(), 1);

    let att_hits = db
        .search(&SearchQuery {
            q: "adiabatic".to_string(),
            scope: Some(SearchScope::Attachments),
            ..Default::default()
        })
        .expect("search attachments");
    assert_eq!(att_hits.len(), 1);
    assert_eq!(att_hits[0].id, att.id);

    // Settings roundtrip.
    db.set_setting("theme", &json!("forest")).expect("set setting");
    assert_eq!(db.get_setting("theme").unwrap(), Some(json!("forest")));

    // Delete (soft-delete) conversation cleans up messages_fts and attachments_fts while keeping
    // the attachment row recoverable; purge permanently deletes it and returns its blob ID.
    assert_eq!(
        db.list_attachment_storage_paths().unwrap(),
        vec!["blobs/carnot-notes.pdf"]
    );
    db.delete_conversation(&conv.id).expect("delete conv");
    assert_eq!(
        db.list_attachment_storage_paths().unwrap(),
        vec!["blobs/carnot-notes.pdf"]
    );
    assert!(db
        .search(&SearchQuery {
            q: "Carnot".to_string(),
            scope: Some(SearchScope::Messages),
            ..Default::default()
        })
        .unwrap()
        .is_empty());
    assert!(db
        .search(&SearchQuery {
            q: "adiabatic".to_string(),
            scope: Some(SearchScope::Attachments),
            ..Default::default()
        })
        .unwrap()
        .is_empty());
    let purged_ids = db.purge_conversation(&conv.id).expect("purge conv");
    assert_eq!(purged_ids, vec![att.id]);
    assert!(db.list_attachment_storage_paths().unwrap().is_empty());
}

#[test]
fn html_plain_text_and_offline_standalone_export_have_zero_external_urls() {
    let text = extract_plain_text(
        "<html><head><style>.x{display:none}</style><script>const u='https://evil.test'</script></head>\
         <body><!-- hidden --><h2>Euler&apos;s Identity</h2><p>e^(i&pi;)</p><p>a &amp; b</p></body></html>",
    );
    assert!(!text.contains("evil.test"));
    assert!(!text.contains("display:none"));
    assert!(text.contains("Euler's Identity"));
    assert!(text.contains("a & b"));

    let db = DidactumDb::open_in_memory().expect("in-memory db");
    let detail = db
        .create_explainer(CreateExplainerInput {
            title: "Euler's Identity </script><script>alert(1)".to_string(),
            summary: "Beautiful math".to_string(),
            html_body: "<!DOCTYPE html><html><head><title>Euler</title></head><body><h1>Euler</h1></body></html>".to_string(),
            state: Some(json!({"theta": 1.25})),
            store: Some(json!({"completed": "true"})),
            ..Default::default()
        })
        .expect("create explainer");

    let raw_html = "<!DOCTYPE html><html><head><title>Euler</title></head><body><main>Euler</main></body></html>";
    let exported = export_standalone_html(
        &detail,
        raw_html,
        &ExportAssets {
            kit_css: "body { font-family: sans-serif; }</style>",
            runtime_js: "window.__RUNTIME_READY__ = true;",
            kit_js: "window.__KIT_READY__ = true;</script>",
            siblings: &[],
        },
        &ExportAppearance { theme: "dark", skin: "modern", locale: resolve_locale("ar") },
    );

    // Zero external URLs or external script/link tags.
    let lower = exported.to_ascii_lowercase();
    assert!(!lower.contains("http://"), "exported HTML leaked http://");
    assert!(!lower.contains("https://"), "exported HTML leaked https://");
    assert!(!lower.contains("<script src="), "exported HTML has external script src");
    assert!(!lower.contains("<link "), "exported HTML has external link tag");

    // Inlined kit + localStorage shim + active appearance + XSS-safe escaped JSON/tags.
    assert!(exported.contains("data-theme=\"dark\""));
    assert!(exported.contains("data-skin=\"modern\""));
    assert!(exported.contains("\"theme\":\"dark\""));
    assert!(exported.contains("\"skin\":\"modern\""));
    assert!(exported.contains("window.__DIDACTUM__"));
    assert!(exported.contains("\"offline\":true"));
    assert!(exported.contains("\"locale\":\"ar\"") && exported.contains("\"dir\":\"rtl\""));
    assert!(exported.contains("connect-src 'none'"));
    assert!(exported.contains("window.__RUNTIME_READY__ = true;"));
    assert!(exported.contains("window.__KIT_READY__ = true;"));
    assert!(exported.contains("font-family: sans-serif;"));
    assert!(!exported.contains("</script><script>alert(1)"));
    assert!(exported.contains("\\u003c/script>"));
}

#[test]
fn export_inlines_only_the_lazy_siblings_the_page_uses() {
    let db = DidactumDb::open_in_memory().expect("in-memory db");
    let detail = db
        .create_explainer(CreateExplainerInput {
            title: "Solve".to_string(),
            html_body: "<p>x</p>".to_string(),
            ..Default::default()
        })
        .expect("create explainer");
    let siblings = [("solve", "window.__SOLVE__=1;"), ("labs", "window.__LABS__=1;")];
    let run = |html: &str| {
        let assets = ExportAssets { kit_css: "", runtime_js: "", kit_js: "window.__KIT__=1;", siblings: &siblings };
        let appearance = ExportAppearance { theme: "dark", skin: "modern", locale: resolve_locale("en") };
        export_standalone_html(&detail, html, &assets, &appearance)
    };
    let used = run("<html><head></head><body><didactum-scratchpad></didactum-scratchpad></body></html>");
    assert!(used.contains("window.__SOLVE__=1;") && !used.contains("window.__LABS__=1;"));
    let plain = run("<html><head></head><body><p>hi</p></body></html>");
    assert!(!plain.contains("window.__SOLVE__=1;") && !plain.contains("window.__LABS__=1;"));
}

#[test]
fn cjk_and_arabic_search_match_substrings_across_scopes() {
    let db = DidactumDb::open_in_memory().expect("in-memory db");
    let make = |title: &str, subject: &str, body: &str| {
        db.create_explainer(CreateExplainerInput {
            title: title.to_string(),
            subject: Some(subject.to_string()),
            html_body: format!("<p>{body}</p>"),
            ..Default::default()
        })
        .expect("create explainer")
    };
    let zh = make("量子力学入门", "物理学", "量子纠缠是一种 quantum gate 现象。");
    let ja = make("光合成のしくみ", "生物", "植物は光エネルギーを使う。");
    let ko = make("미적분학 기초", "수학", "도함수는 변화율이다.");
    let ar = make("مقدمة في الفيزياء", "الفيزياء", "الطاقة الحركية تعتمد على السرعة.");
    let chem = make("مقدمة في الكيمياء", "الكيمياء", "الذرة هي وحدة المادة.");

    // Two Arabic subjects must stay two subjects (they shared one slug before).
    assert_ne!(ar.summary.subject_id, chem.summary.subject_id);

    let ids = |q: &str, scope: SearchScope| -> Vec<String> {
        db.search(&SearchQuery {
            q: q.to_string(),
            scope: Some(scope),
            ..Default::default()
        })
        .expect("search")
        .into_iter()
        .map(|h| h.explainer_id.unwrap_or(h.id))
        .collect()
    };

    // A word inside an unsegmented Han/Kana/Hangul run.
    assert_eq!(ids("量子", SearchScope::Explainers), vec![zh.summary.id.clone()]);
    assert_eq!(ids("光エネルギー", SearchScope::Explainers), vec![ja.summary.id.clone()]);
    assert_eq!(ids("도함수", SearchScope::Explainers), vec![ko.summary.id.clone()]);
    // Arabic word without its ال prefix.
    assert_eq!(ids("فيزياء", SearchScope::Explainers), vec![ar.summary.id.clone()]);
    assert_eq!(ids("الذرة", SearchScope::Explainers), vec![chem.summary.id.clone()]);
    // Mixed query: the FTS token and the substring term are ANDed.
    assert_eq!(ids("量子 gate", SearchScope::Explainers), vec![zh.summary.id.clone()]);
    assert!(ids("量子 photon", SearchScope::Explainers).is_empty());
    // Facets still apply alongside a substring term.
    assert_eq!(ids("sub:الفيزياء طاقة", SearchScope::Explainers), vec![ar.summary.id.clone()]);
    assert!(ids("sub:الكيمياء طاقة", SearchScope::Explainers).is_empty());
    // LIKE wildcards in the query are literal.
    assert!(ids("量%", SearchScope::Explainers).is_empty());
    // The library list uses the same parser.
    let listed = db
        .list_explainers(&SearchQuery { q: "力学".to_string(), ..Default::default() })
        .expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, zh.summary.id);

    db.add_flashcards(
        &zh.summary.id,
        vec![NewFlashcard {
            front: "什么是量子纠缠？".to_string(),
            back: "两个粒子的状态相互关联。".to_string(),
            hint: None,
        }],
    )
    .expect("add flashcard");
    assert_eq!(ids("纠缠", SearchScope::Flashcards), vec![zh.summary.id.clone()]);

    let conv = db.create_conversation("学习", None, None).expect("conv");
    let att = db
        .save_attachment(SaveAttachmentInput {
            conversation_id: Some(conv.id.clone()),
            message_id: None,
            filename: "ノート.pdf".to_string(),
            mime_type: "application/pdf".to_string(),
            byte_size: 10,
            sha256: "00".to_string(),
            storage_path: "blobs/n.pdf".to_string(),
            extracted_text: Some("熱力学の第二法則".to_string()),
            page_count: Some(1),
            source_app: None,
        })
        .expect("attachment");
    let msg = db
        .append_message(AppendMessageInput {
            conversation_id: conv.id.clone(),
            role: "user".to_string(),
            content: "엔트로피가 뭐예요?".to_string(),
            reasoning: None,
            tool_calls: Vec::new(),
            attachment_ids: Vec::new(),
        })
        .expect("message");
    assert_eq!(ids("엔트로피", SearchScope::Messages), vec![msg.id.clone()]);
    assert_eq!(ids("第二法則", SearchScope::Attachments), vec![att.id.clone()]);
    // Scope All reaches messages and attachments for substring-only queries too.
    let all: Vec<String> = db
        .search(&SearchQuery { q: "엔트로피".to_string(), ..Default::default() })
        .expect("search all")
        .into_iter()
        .map(|h| h.id)
        .collect();
    assert_eq!(all, vec![msg.id]);
}

#[test]
fn due_flashcards_filter_by_subject_topic_and_explainer_in_sql() {
    use db::DueScope;

    let db = DidactumDb::open_in_memory().expect("in-memory db");
    let mut ids = Vec::new();
    for (title, subject, topic) in [
        ("Memory Basics", "Cognitive Science", "Memory"),
        ("Attention", "Cognitive Science", "Attention"),
        ("Cells", "Biology", "Cell Biology"),
    ] {
        let exp = db
            .create_explainer(CreateExplainerInput {
                title: title.to_string(),
                subject: Some(subject.to_string()),
                topic: Some(topic.to_string()),
                html_body: format!("<p>{title}</p>"),
                ..Default::default()
            })
            .expect("create explainer");
        db.add_flashcards(
            &exp.summary.id,
            vec![NewFlashcard {
                front: format!("{title} front"),
                back: "back".to_string(),
                hint: None,
            }],
        )
        .expect("add card");
        ids.push(exp.summary.id);
    }
    let due = |scope: DueScope<'_>| db.list_due_flashcards_scoped(scope, None).expect("due");

    assert_eq!(due(DueScope::default()).len(), 3);
    assert_eq!(due(DueScope { subject: Some("cognitive-science"), ..Default::default() }).len(), 2);
    assert_eq!(due(DueScope { subject: Some("Biology"), ..Default::default() }).len(), 1);
    let memory = due(DueScope { topic: Some("memory"), ..Default::default() });
    assert_eq!(memory.len(), 1);
    assert_eq!(memory[0].explainer_id, ids[0]);
    let one = due(DueScope { explainer: Some(&ids[2]), ..Default::default() });
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].explainer_id, ids[2]);
    // Filters combine: a topic outside the subject yields an empty deck.
    assert!(due(DueScope { subject: Some("Biology"), topic: Some("Memory"), ..Default::default() }).is_empty());
}

#[test]
fn rate_flashcard_snapshot_and_transactional_undo_restore_exact_state() {
    let db = DidactumDb::open_in_memory().expect("in-memory db");
    let exp = db
        .create_explainer(CreateExplainerInput {
            title: "Eigenvalues".to_string(),
            html_body: "<p>Av = λv</p>".to_string(),
            ..Default::default()
        })
        .expect("create explainer");

    // Seed parent explainer mastery from an earlier quiz attempt so undo proves it restores
    // non-flashcard mastery and last_studied_at too.
    let quiz = db
        .record_quiz_attempt(&exp.summary.id, 3, 4, vec!["Degenerate case".into()])
        .expect("record quiz");
    let before_exp = db.get_explainer(&exp.summary.id).expect("explainer before");
    assert!((before_exp.summary.mastery_score - 0.75).abs() < 1e-9);
    assert_eq!(before_exp.summary.last_studied_at, Some(quiz.created_at));

    let card = db
        .add_flashcards(
            &exp.summary.id,
            vec![NewFlashcard {
                front: "Det(A - λI) = ?".to_string(),
                back: "0".to_string(),
                hint: None,
            }],
        )
        .expect("add card")
        .pop()
        .unwrap();

    // First rating captures exact prior snapshot (including last_reviewed_at = None and quiz mastery).
    let (rated, snap1) = db
        .rate_flashcard_with_snapshot(&card.id, FlashcardRating::Good)
        .expect("rate good");
    assert_eq!(rated.repetitions, 1);
    assert_eq!(rated.interval_days, 1);
    assert!(rated.last_reviewed_at.is_some());

    // Second rating (Again) modifies lapses, ease, and intervals further.
    let (lapsed, snap2) = db
        .rate_flashcard_with_snapshot(&card.id, FlashcardRating::Again)
        .expect("rate again");
    assert_eq!(lapsed.repetitions, 0);
    assert_eq!(lapsed.lapses, 1);
    assert!(lapsed.ease_factor < rated.ease_factor);

    // Undo second rating restores exact first-rating state.
    let after_undo2 = db.undo_flashcard_rating(&snap2).expect("undo 2");
    assert_eq!(after_undo2.ease_factor, rated.ease_factor);
    assert_eq!(after_undo2.interval_days, rated.interval_days);
    assert_eq!(after_undo2.repetitions, rated.repetitions);
    assert_eq!(after_undo2.lapses, rated.lapses);
    assert_eq!(after_undo2.due_at, rated.due_at);
    assert_eq!(after_undo2.last_reviewed_at, rated.last_reviewed_at);

    // Undo first rating restores brand-new card (last_reviewed_at = None) and exact prior quiz mastery.
    let after_undo1 = db.undo_flashcard_rating(&snap1).expect("undo 1");
    assert_eq!(after_undo1.ease_factor, card.ease_factor);
    assert_eq!(after_undo1.interval_days, card.interval_days);
    assert_eq!(after_undo1.repetitions, card.repetitions);
    assert_eq!(after_undo1.lapses, card.lapses);
    assert_eq!(after_undo1.due_at, card.due_at);
    assert_eq!(after_undo1.last_reviewed_at, None);

    let restored_exp = db.get_explainer(&exp.summary.id).expect("explainer restored");
    assert!((restored_exp.summary.mastery_score - 0.75).abs() < 1e-9);
    assert_eq!(restored_exp.summary.last_studied_at, Some(quiz.created_at));

    // Invalid snapshot (wrong explainer_id) is rejected without mutating card.
    let mut bad = snap1.clone();
    bad.explainer_id = "other-explainer".to_string();
    assert!(matches!(
        db.undo_flashcard_rating(&bad),
        Err(DbError::InvalidInput(_))
    ));
}

#[test]
fn source_work_persists_notes_ink_view_state_and_bidirectional_lesson_links() {
    let db = DidactumDb::open_in_memory().expect("in-memory db");
    let att = db
        .save_attachment(SaveAttachmentInput {
            conversation_id: None,
            message_id: None,
            filename: "worksheet.pdf".to_string(),
            mime_type: "application/pdf".to_string(),
            byte_size: 128,
            sha256: "a".repeat(64),
            storage_path: "attachments/b1/worksheet.pdf".to_string(),
            extracted_text: Some("Page 1".to_string()),
            page_count: Some(3),
            source_app: None,
        })
        .expect("save attachment");

    let initial = db.get_source_work(&att.id).expect("initial work");
    assert_eq!(initial.last_page, 1);
    assert!((initial.zoom - 1.0).abs() < 1e-9);
    assert!(!initial.has_view_state);
    assert!(initial.pages.is_empty());
    assert!(initial.lessons.is_empty());

    let saved = db
        .save_source_work(SaveSourceWorkInput {
            attachment_id: att.id.clone(),
            last_page: Some(2),
            zoom: Some(1.3),
            page: Some(2),
            notes: Some("x = 4".to_string()),
            ink_strokes: Some(vec![vec![[10.0, 20.0], [30.0, 40.0]]]),
        })
        .expect("save page 2 work");
    assert_eq!(saved.last_page, 2);
    assert!((saved.zoom - 1.3).abs() < 1e-9);
    assert!(saved.has_view_state);
    assert_eq!(saved.pages.len(), 1);
    assert_eq!(saved.pages[0].page, 2);
    assert_eq!(saved.pages[0].notes, "x = 4");
    assert_eq!(saved.pages[0].ink_strokes, vec![vec![[10.0, 20.0], [30.0, 40.0]]]);

    // Updating only notes preserves existing ink strokes on that page, and vice versa.
    let updated_notes = db
        .save_source_work(SaveSourceWorkInput {
            attachment_id: att.id.clone(),
            page: Some(2),
            notes: Some("x = 5".to_string()),
            ..Default::default()
        })
        .expect("update notes");
    assert_eq!(updated_notes.pages[0].notes, "x = 5");
    assert_eq!(
        updated_notes.pages[0].ink_strokes,
        vec![vec![[10.0, 20.0], [30.0, 40.0]]]
    );
    assert_eq!(updated_notes.last_page, 2);
    assert!((updated_notes.zoom - 1.3).abs() < 1e-9);

    // Clearing both notes and ink removes the empty page row cleanly.
    let cleared = db
        .save_source_work(SaveSourceWorkInput {
            attachment_id: att.id.clone(),
            page: Some(2),
            notes: Some(String::new()),
            ink_strokes: Some(Vec::new()),
            ..Default::default()
        })
        .expect("clear page 2");
    assert!(cleared.pages.is_empty());

    // Bidirectional links between a source page and derived lessons.
    let exp = db
        .create_explainer(CreateExplainerInput {
            title: "Quadratic Equations".to_string(),
            kind: ExplainerKind::Lesson,
            html_body: "<p>Solve x^2 = 16</p>".to_string(),
            ..Default::default()
        })
        .expect("create explainer");

    db.link_source_explainer(&att.id, 2, &exp.summary.id)
        .expect("link source to lesson");
    // Idempotent duplicate link does not fail or duplicate.
    db.link_source_explainer(&att.id, 2, &exp.summary.id)
        .expect("link idempotent");

    let work = db.get_source_work(&att.id).expect("work with lesson");
    assert_eq!(work.lessons.len(), 1);
    assert_eq!(work.lessons[0].page, 2);
    assert_eq!(work.lessons[0].explainer_id, exp.summary.id);
    assert_eq!(work.lessons[0].explainer_title, "Quadratic Equations");

    let sources = db
        .list_explainer_sources(&exp.summary.id)
        .expect("list explainer sources");
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].attachment_id, att.id);
    assert_eq!(sources[0].filename, "worksheet.pdf");
    assert_eq!(sources[0].page, 2);

    // Deleting the explainer cascades the link cleanly.
    db.delete_explainer(&exp.summary.id).expect("delete explainer");
    assert!(db.get_source_work(&att.id).unwrap().lessons.is_empty());
}
