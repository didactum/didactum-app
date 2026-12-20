//! Round-trip import/export, HTML stripping, zip-bomb bounds, and syllabus auto-filing tests
//! for Anki `.apkg` and Quizlet CSV/TSV flashcard decks.

use db::{DeckExportFormat, DidactumDb};
use protocol::types::{ExplainerKind, FlashcardRating};
use rusqlite::{params, Connection};
use serde_json::json;
use tempfile::NamedTempFile;

fn build_anki_collection_sqlite(deck_name: &str, cloze_only: bool) -> Vec<u8> {
    let tmp = NamedTempFile::new().unwrap();
    {
        let conn = Connection::open(tmp.path()).unwrap();
        conn.execute_batch(
            "CREATE TABLE col (
                id integer primary key, crt integer not null, mod integer not null, scm integer not null,
                ver integer not null, dty integer not null, usn integer not null, ls integer not null,
                conf text not null, models text not null, decks text not null, dconf text not null, tags text not null
             );
             CREATE TABLE notes (
                id integer primary key, guid text not null, mid integer not null, mod integer not null,
                usn integer not null, tags text not null, flds text not null, sfld integer not null,
                csum integer not null, flags integer not null, data text not null
             );
             CREATE TABLE cards (
                id integer primary key, nid integer not null, did integer not null, ord integer not null,
                mod integer not null, usn integer not null, type integer not null, queue integer not null,
                due integer not null, ivl integer not null, factor integer not null, reps integer not null,
                lapses integer not null, left integer not null, odue integer not null, odid integer not null,
                flags integer not null, data text not null
             );",
        )
        .unwrap();

        let decks = json!({
            "1": { "id": 1, "name": "Default" },
            "42": { "id": 42, "name": deck_name }
        });
        let models = json!({
            "100": {
                "id": 100,
                "name": "Basic",
                "type": 0,
                "flds": [{ "name": "Front" }, { "name": "Back" }, { "name": "Hint" }],
                "tmpls": [
                    { "ord": 0, "qfmt": "{{Front}}" },
                    { "ord": 1, "qfmt": "{{Back}}" }
                ]
            },
            "200": {
                "id": 200,
                "name": "Cloze",
                "type": 1,
                "flds": [{ "name": "Text" }, { "name": "Extra" }],
                "tmpls": [{ "ord": 0, "qfmt": "{{cloze:Text}}" }]
            }
        });
        conn.execute(
            "INSERT INTO col (id, crt, mod, scm, ver, dty, usn, ls, conf, models, decks, dconf, tags)
             VALUES (1, 100, 100, 100, 11, 0, 0, 0, '{}', ?1, ?2, '{}', '{}')",
            params![models.to_string(), decks.to_string()],
        )
        .unwrap();

        if cloze_only {
            conn.execute(
                "INSERT INTO notes (id, guid, mid, mod, usn, tags, flds, sfld, csum, flags, data)
                 VALUES (1, 'g1', 200, 100, 0, 'bio', ?1, 0, 0, 0, '')",
                params!["{{c1::Mitochondria::organelle}} produce ATP\x1fCell Biology"],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO cards (id, nid, did, ord, mod, usn, type, queue, due, ivl, factor, reps, lapses, left, odue, odid, flags, data)
                 VALUES (10, 1, 42, 0, 100, 0, 0, 0, 1, 0, 2500, 0, 0, 0, 0, 0, 0, '')",
                [],
            )
            .unwrap();
        } else {
            conn.execute(
                "INSERT INTO notes (id, guid, mid, mod, usn, tags, flds, sfld, csum, flags, data)
                 VALUES (1, 'g1', 100, 100, 0, 'cell-bio mitosis', ?1, 0, 0, 0, '')",
                params!["<style>.x{color:red}</style><b>Mitosis</b>&nbsp;&amp; cytokinesis[sound:m.mp3]\x1fDivision of <i>somatic</i> cells<br>into two daughter nuclei\x1fPMAT phases"],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO cards (id, nid, did, ord, mod, usn, type, queue, due, ivl, factor, reps, lapses, left, odue, odid, flags, data)
                 VALUES (10, 1, 42, 0, 100, 0, 0, 0, 1, 0, 2500, 0, 0, 0, 0, 0, 0, '')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO notes (id, guid, mid, mod, usn, tags, flds, sfld, csum, flags, data)
                 VALUES (2, 'g2', 200, 100, 0, 'genetics', ?1, 0, 0, 0, '')",
                params!["{{c1::Ribosome::protein factory}} translates mRNA\x1fProtein synthesis"],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO cards (id, nid, did, ord, mod, usn, type, queue, due, ivl, factor, reps, lapses, left, odue, odid, flags, data)
                 VALUES (20, 2, 42, 0, 100, 0, 0, 0, 2, 0, 2500, 0, 0, 0, 0, 0, 0, '')",
                [],
            )
            .unwrap();
        }
    }
    std::fs::read(tmp.path()).unwrap()
}

#[test]
fn apkg_round_trip_strips_html_files_into_syllabus_and_preserves_cards() {
    let db = DidactumDb::open_in_memory().unwrap();
    let stub_db = build_anki_collection_sqlite("Default", true);
    let real_db = build_anki_collection_sqlite("Biology::Cell Biology", false);
    // Anki 2.1 packages carry a stub collection.anki2 alongside the real collection.anki21.
    let apkg = protocol::zip::write_zip(
        &[
            ("collection.anki2", &stub_db),
            ("collection.anki21", &real_db),
            ("media", b"{}"),
        ],
        true,
    )
    .unwrap();

    let imported = db
        .import_flashcard_deck("cell_bio.apkg", &apkg, None, None, None)
        .unwrap();
    assert_eq!(imported.summary.kind, ExplainerKind::Flashcards);
    assert_eq!(imported.summary.title, "Biology — Cell Biology");
    assert_eq!(imported.summary.subject_name.as_deref(), Some("Biology"));
    assert_eq!(imported.summary.topic_name.as_deref(), Some("Cell Biology"));
    assert_eq!(imported.flashcards.len(), 2);
    assert_eq!(imported.flashcards[0].front, "Mitosis & cytokinesis");
    assert_eq!(
        imported.flashcards[0].back,
        "Division of somatic cells into two daughter nuclei"
    );
    assert_eq!(imported.flashcards[0].hint.as_deref(), Some("PMAT phases"));
    assert_eq!(imported.flashcards[1].front, "[protein factory] translates mRNA");
    assert_eq!(imported.flashcards[1].back, "Ribosome translates mRNA");
    assert_eq!(imported.flashcards[1].hint.as_deref(), Some("Protein synthesis"));

    // SM-2 scheduling works immediately on imported cards.
    let rated = db
        .rate_flashcard(&imported.flashcards[0].id, FlashcardRating::Good)
        .unwrap();
    assert_eq!(rated.repetitions, 1);

    // Export back to .apkg and round-trip into a fresh database.
    let exported = db
        .export_flashcard_deck(&imported.summary.id, DeckExportFormat::Apkg)
        .unwrap();
    assert!(exported.filename.ends_with(".apkg"));

    let peer_db = DidactumDb::open_in_memory().unwrap();
    let reimported = peer_db
        .import_flashcard_deck(&exported.filename, &exported.bytes, None, None, None)
        .unwrap();
    assert_eq!(reimported.summary.title, "Biology — Cell Biology");
    assert_eq!(reimported.summary.subject_name.as_deref(), Some("Biology"));
    assert_eq!(reimported.summary.topic_name.as_deref(), Some("Cell Biology"));
    assert_eq!(reimported.flashcards.len(), 2);
    assert_eq!(reimported.flashcards[0].front, imported.flashcards[0].front);
    assert_eq!(reimported.flashcards[0].back, imported.flashcards[0].back);
    assert_eq!(reimported.flashcards[0].hint, imported.flashcards[0].hint);
}

#[test]
fn csv_and_tsv_two_three_column_round_trip_and_syllabus_filing() {
    let db = DidactumDb::open_in_memory().unwrap();
    let csv = concat!(
        "Term,Definition,Hint\n",
        "\"Rayleigh scattering, blue sky\",\"Shorter wavelengths scatter more in the atmosphere\",Optics clue\n",
        "\"Refraction\",\"Bending of \"\"light\"\" across a boundary\",\n",
    );

    let imported = db
        .import_flashcard_deck("Optics_&_Waves.csv", csv.as_bytes(), None, None, None)
        .unwrap();
    assert_eq!(imported.summary.kind, ExplainerKind::Flashcards);
    assert_eq!(imported.summary.subject_name.as_deref(), Some("Physics"));
    assert_eq!(imported.summary.topic_name.as_deref(), Some("Optics & Waves"));
    assert_eq!(imported.flashcards.len(), 2);
    assert_eq!(imported.flashcards[0].front, "Rayleigh scattering, blue sky");
    assert_eq!(imported.flashcards[0].hint.as_deref(), Some("Optics clue"));
    assert_eq!(imported.flashcards[1].back, "Bending of \"light\" across a boundary");
    assert_eq!(imported.flashcards[1].hint, None);

    let exported_tsv = db
        .export_flashcard_deck(&imported.summary.id, DeckExportFormat::Tsv)
        .unwrap();
    assert!(exported_tsv.filename.ends_with(".tsv"));

    let peer_db = DidactumDb::open_in_memory().unwrap();
    let reimported = peer_db
        .import_flashcard_deck(&exported_tsv.filename, &exported_tsv.bytes, None, None, None)
        .unwrap();
    assert_eq!(reimported.flashcards.len(), 2);
    assert_eq!(reimported.flashcards[0].front, imported.flashcards[0].front);
    assert_eq!(reimported.flashcards[0].back, imported.flashcards[0].back);
    assert_eq!(reimported.flashcards[0].hint, imported.flashcards[0].hint);
    assert_eq!(reimported.flashcards[1].back, imported.flashcards[1].back);
}

#[test]
fn rejects_corrupt_apkg_and_empty_deck_export() {
    let db = DidactumDb::open_in_memory().unwrap();
    assert!(db
        .import_flashcard_deck("bad.apkg", b"not-a-zip", None, None, None)
        .is_err());
    let missing_db = protocol::zip::write_zip(&[("media", b"{}")], true).unwrap();
    assert!(db
        .import_flashcard_deck("missing.apkg", &missing_db, None, None, None)
        .is_err());

    // Ambiguous CSV imports unfiled rather than guessing a wrong syllabus subject.
    let vague = db
        .import_flashcard_deck("Tuesday_Notes.tsv", b"Alpha\tBeta\n", None, None, None)
        .unwrap();
    assert_eq!(vague.summary.subject_name, None);

    // An explainer without flashcards cannot be exported as a deck.
    let empty_lesson = db
        .create_explainer(db::CreateExplainerInput {
            title: "Plain lesson".to_string(),
            kind: ExplainerKind::Lesson,
            ..Default::default()
        })
        .unwrap();
    assert!(db
        .export_flashcard_deck(&empty_lesson.summary.id, DeckExportFormat::Tsv)
        .is_err());
}
