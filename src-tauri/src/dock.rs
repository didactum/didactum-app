//! The Dock icon: a badge with the number of cards due now, and a Dock menu that goes
//! straight to a review or back to the last lesson. Counts come from the local due index, so
//! it works offline; the badge never carries card text.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use db::DidactumDb;
use protocol::locale::Locale;

use crate::state::{AppEvent, AppState};

/// `didactum:menu` actions the Dock menu sends to the web app.
pub const ACTION_REVIEW: &str = "dock_review";
pub const ACTION_CONTINUE: &str = "dock_continue";

/// The longest the badge may go without a look, so a clock change or midnight never leaves it stale.
const MAX_WAIT: Duration = Duration::from_secs(60);

/// What the Dock shows. A `None` title leaves that item out of the Dock menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockView {
    pub badge: Option<String>,
    pub review_title: Option<String>,
    pub continue_title: Option<String>,
}

/// Where a [`DockView`] goes: the native Dock on macOS, nothing elsewhere.
pub type DockSink = Box<dyn Fn(&DockView) + Send + Sync>;

pub fn badge_label(due: i64) -> Option<String> {
    (due > 0).then(|| due.to_string())
}

fn texts(locale: Locale) -> (&'static str, &'static str) {
    match locale.code {
        "es" => ("Repasar {n} pendientes", "Continuar la última lección"),
        "zh-Hans" => ("复习 {n} 张到期卡片", "继续上一节课"),
        "hi" => ("{n} देय कार्ड दोहराएँ", "पिछला पाठ जारी रखें"),
        "ar" => ("مراجعة {n} مستحقة", "متابعة الدرس الأخير"),
        "fr" => ("Réviser {n} à faire", "Reprendre la dernière leçon"),
        "pt" => ("Revisar {n} pendentes", "Continuar a última lição"),
        "de" => ("{n} fällige wiederholen", "Letzte Lektion fortsetzen"),
        "ja" => ("復習 {n} 件", "前回のレッスンを続ける"),
        "ko" => ("복습 {n}개", "마지막 수업 계속하기"),
        "ru" => ("Повторить: {n}", "Продолжить последний урок"),
        "id" => ("Ulas {n} jatuh tempo", "Lanjutkan pelajaran terakhir"),
        _ => ("Review {n} due", "Continue last lesson"),
    }
}

/// Reads the due index and the last lesson into what the Dock should show.
pub fn view(db: &DidactumDb, locale: Locale) -> Result<DockView, db::DbError> {
    let due = db.count_due_flashcards()?;
    let has_lesson = db.last_active_explainer_id()?.is_some();
    let (review, cont) = texts(locale);
    Ok(DockView {
        badge: badge_label(due),
        review_title: (due > 0).then(|| review.replace("{n}", &due.to_string())),
        continue_title: has_lesson.then(|| cont.to_string()),
    })
}

/// How long to sleep before the due count can next change on its own.
pub fn wake_delay(now: i64, next_due_at: Option<i64>) -> Duration {
    let until_due = next_due_at
        .map(|at| Duration::from_secs((at - now).max(0) as u64))
        .unwrap_or(MAX_WAIT);
    until_due.clamp(Duration::from_secs(1), MAX_WAIT)
}

/// Events after which the due count, or the Dock's language, may be different.
pub fn event_changes_dock(event: &AppEvent) -> bool {
    matches!(
        event,
        AppEvent::LibraryChanged(_) | AppEvent::ProfileSwitched(_) | AppEvent::LanguageChanged(_)
    )
}

/// Pushes the Dock's view to its sink, only when it changed.
pub struct Dock {
    sink: DockSink,
    shown: Mutex<Option<DockView>>,
}

impl Dock {
    pub fn new(sink: DockSink) -> Arc<Self> {
        Arc::new(Self { sink, shown: Mutex::new(None) })
    }

    /// Refreshes from the active learner's library, purges expired trash (30+ days), and returns
    /// how long the badge can rest.
    pub fn tick(&self, state: &AppState) -> Duration {
        if let Err(err) = state.purge_expired_deleted() {
            tracing::warn!(error = %err, "could not purge expired deleted items");
        }
        let db = state.db();
        self.refresh(&db, state.showings.locale());
        wake_delay(protocol::clock::now_secs(), db.next_flashcard_due_at().ok().flatten())
    }

    /// Recomputes the view for `db` and updates the Dock when it differs from what it shows.
    pub fn refresh(&self, db: &DidactumDb, locale: Locale) {
        let next = match view(db, locale) {
            Ok(next) => next,
            Err(err) => {
                tracing::warn!(error = %err, "could not read the due count for the Dock");
                return;
            }
        };
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        if shown.as_ref() != Some(&next) {
            (self.sink)(&next);
            *shown = Some(next);
        }
    }
}

#[cfg(target_os = "macos")]
pub mod native {
    use std::ffi::{c_char, CString};

    use super::DockView;

    extern "C" {
        fn didactum_dock_install(cb: Option<extern "C" fn(i32)>);
        fn didactum_dock_update(
            badge: *const c_char,
            review_title: *const c_char,
            continue_title: *const c_char,
        );
    }

    /// Registers the Dock menu callback. Call on the main thread.
    #[allow(unsafe_code)]
    pub fn install(cb: extern "C" fn(i32)) {
        // SAFETY: registers a plain C callback once; `macos_dock.m` keeps no Rust pointers.
        unsafe { didactum_dock_install(Some(cb)) };
    }

    /// Sets the badge and Dock menu. Safe from any thread: the native side hops to the main one.
    #[allow(unsafe_code)]
    pub fn show(view: &DockView) {
        let c = |s: &Option<String>| s.as_deref().and_then(|s| CString::new(s).ok());
        let (badge, review, cont) = (c(&view.badge), c(&view.review_title), c(&view.continue_title));
        let ptr = |s: &Option<CString>| s.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        // SAFETY: each pointer is null or a NUL-terminated string alive for this call; the
        // native side copies the strings before returning.
        unsafe { didactum_dock_update(ptr(&badge), ptr(&review), ptr(&cont)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use db::NewFlashcard;
    use protocol::locale::LOCALES;
    use protocol::types::FlashcardRating;

    fn db_with_due_cards(n: usize) -> (DidactumDb, Vec<String>) {
        let db = DidactumDb::open_in_memory().expect("db");
        let lesson = db
            .create_explainer(db::CreateExplainerInput {
                title: "Cells".into(),
                html_body: "<p>cells</p>".into(),
                ..Default::default()
            })
            .expect("lesson");
        let cards = (0..n)
            .map(|i| NewFlashcard { front: format!("front {i}"), back: format!("back {i}"), hint: None })
            .collect();
        let ids = db
            .add_flashcards(&lesson.summary.id, cards)
            .expect("cards")
            .into_iter()
            .map(|c| c.id)
            .collect();
        (db, ids)
    }

    fn recording() -> (Arc<Dock>, Arc<Mutex<Vec<DockView>>>) {
        let seen: Arc<Mutex<Vec<DockView>>> = Arc::default();
        let log = Arc::clone(&seen);
        (Dock::new(Box::new(move |v| log.lock().unwrap().push(v.clone()))), seen)
    }

    #[test]
    fn dock_badge_follows_rating_undo_and_clears_at_zero() {
        let (db, ids) = db_with_due_cards(7);
        let (dock, seen) = recording();
        let en = LOCALES[0];

        dock.refresh(&db, en);
        let last = |seen: &Arc<Mutex<Vec<DockView>>>| seen.lock().unwrap().last().cloned().unwrap();
        assert_eq!(last(&seen).badge.as_deref(), Some("7"));
        assert_eq!(last(&seen).review_title.as_deref(), Some("Review 7 due"));
        assert_eq!(last(&seen).continue_title.as_deref(), Some("Continue last lesson"));

        let (_, prior) = db.rate_flashcard_with_snapshot(&ids[0], FlashcardRating::Good).expect("rate");
        dock.refresh(&db, en);
        assert_eq!(last(&seen).badge.as_deref(), Some("6"));
        assert_eq!(last(&seen).review_title.as_deref(), Some("Review 6 due"));
        assert_eq!(db.list_due_flashcards(None, None).unwrap().len(), 6);

        db.undo_flashcard_rating(&prior).expect("undo");
        dock.refresh(&db, en);
        assert_eq!(last(&seen).badge.as_deref(), Some("7"));

        for id in &ids[1..] {
            db.rate_flashcard(id, FlashcardRating::Good).expect("rate");
        }
        dock.refresh(&db, en);
        assert_eq!(last(&seen).badge.as_deref(), Some("1"));
        assert_eq!(last(&seen).review_title.as_deref(), Some("Review 1 due"));
        db.rate_flashcard(&ids[0], FlashcardRating::Good).expect("rate");
        dock.refresh(&db, en);
        assert_eq!(last(&seen).badge, None);
        assert_eq!(last(&seen).review_title, None);
    }

    #[test]
    fn dock_badge_equals_the_library_due_total() {
        let (db, ids) = db_with_due_cards(5);
        let library_total = |db: &DidactumDb| -> i64 {
            db.list_explainers(&protocol::types::SearchQuery::default())
                .expect("library")
                .iter()
                .map(|e| e.due_cards)
                .sum()
        };
        let badge = |db: &DidactumDb| view(db, LOCALES[0]).expect("view").badge;
        assert_eq!(badge(&db), Some("5".to_string()));
        assert_eq!(library_total(&db), 5);
        for id in &ids[..2] {
            db.rate_flashcard(id, FlashcardRating::Good).expect("rate");
        }
        assert_eq!(badge(&db), Some("3".to_string()));
        assert_eq!(library_total(&db), 3);
        assert_eq!(db.get_study_stats().expect("stats").due_flashcards, 3);
    }

    #[test]
    fn dock_badge_wakes_when_the_next_card_falls_due() {
        assert_eq!(wake_delay(100, Some(105)), Duration::from_secs(5));
        assert_eq!(wake_delay(100, Some(100)), Duration::from_secs(1));
        assert_eq!(wake_delay(100, Some(100_000)), MAX_WAIT);
        assert_eq!(wake_delay(100, None), MAX_WAIT);
    }

    #[test]
    fn dock_badge_refreshes_after_library_profile_and_language_events() {
        assert!(event_changes_dock(&AppEvent::library_changed(None, None, None)));
        let learner = protocol::types::ProfileSummary {
            id: "p2".into(),
            name: "Second".into(),
            color: "#000000".into(),
            created_at: 1,
            last_used_at: 1,
        };
        assert!(event_changes_dock(&AppEvent::ProfileSwitched(learner)));
        assert!(event_changes_dock(&AppEvent::LanguageChanged(LOCALES[1])));
        assert!(!event_changes_dock(&AppEvent::Resync));
    }
}
