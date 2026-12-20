use serde_json::json;
use tutor::{
    extract_pptx_deck, process_attachment_pages, tools::inspect_attachment, AttachmentKind,
    PPTX_MIME, SPEAKER_NOTES_MARKER,
};

const LECTURE_DECK: &[u8] = include_bytes!("fixtures/lecture_deck.pptx");

#[test]
fn pptx_fixture_extracts_ordered_slides_speaker_notes_and_supports_page_inspection() {
    let deck = extract_pptx_deck(LECTURE_DECK).expect("valid pptx fixture");
    assert_eq!(deck.title.as_deref(), Some("Thermodynamics Lecture 4"));
    assert_eq!(deck.slides.len(), 3);
    assert_eq!(deck.slides[0].title.as_deref(), Some("First Law of Thermodynamics"));
    assert_eq!(
        deck.slides[1].notes.as_deref(),
        Some("Remind students why ideal gas internal energy depends only on T.")
    );
    assert_eq!(deck.slides[2].notes, None);

    let (processed, pages) =
        process_attachment_pages("lecture_deck.pptx", "application/octet-stream", LECTURE_DECK)
            .expect("pptx processing");
    assert_eq!(processed.kind, AttachmentKind::Pptx);
    assert_eq!(processed.mime_type, PPTX_MIME);
    assert_eq!(processed.page_count, Some(3));
    assert_eq!(pages.len(), 3);
    assert!(pages[0].contains(SPEAKER_NOTES_MARKER));
    assert!(pages[0].contains("dU = Q - W"));
    assert!(!pages[2].contains(SPEAKER_NOTES_MARKER));

    let slide2 = inspect_attachment(
        std::slice::from_ref(&processed),
        &json!({ "page_from": 2, "page_to": 2 }),
    )
    .expect("inspect slide 2");
    let text = slide2["text"].as_str().unwrap();
    assert!(text.contains("Isothermal Expansion"), "{text}");
    assert!(text.contains("depends only on T"), "{text}");
    assert!(!text.contains("Adiabatic Process"), "{text}");
}
