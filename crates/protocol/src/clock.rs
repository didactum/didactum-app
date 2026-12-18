//! The one wall clock. Every timestamp a learner write carries comes from here.
//!
//! An offline Mac can lose its clock (dead RTC battery, travel, a manual change). Writes that
//! order by time (reviews, mastery, attempts, sync) then need two things: a source tests can
//! drive, and a stamp that never lands before the row's previous one nor leaps years past it.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Furthest a stamp may move past the row's previous stamp in one write. A clock that jumped
/// decades ahead then costs a card at most a year, not a lifetime, once it is corrected.
pub const MAX_FORWARD_STEP_SECS: i64 = 366 * 86_400;

type Source = Rc<dyn Fn() -> i64>;

thread_local! {
    static OVERRIDE: RefCell<Option<Source>> = const { RefCell::new(None) };
}

fn system_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Unix milliseconds.
pub fn now_millis() -> i64 {
    OVERRIDE.with(|o| match o.borrow().as_ref() {
        Some(source) => source(),
        None => system_ms(),
    })
}

/// Unix seconds.
pub fn now_secs() -> i64 {
    now_millis().div_euclid(1000)
}

/// `now` as a write stamp for a row last stamped at `floor`: never before it, never more than
/// [`MAX_FORWARD_STEP_SECS`] after it.
pub fn stamp_after(now: i64, floor: i64) -> i64 {
    now.clamp(floor, floor.saturating_add(MAX_FORWARD_STEP_SECS))
}

/// [`stamp_after`] on the current clock.
pub fn stamp_secs_after(floor: i64) -> i64 {
    stamp_after(now_secs(), floor)
}

/// Runs `f` with this thread's clock reading `source` (Unix milliseconds), then restores it.
/// For tests that move the clock; production code never calls it.
pub fn with_source<R>(source: impl Fn() -> i64 + 'static, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Source>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let prev = self.0.take();
            OVERRIDE.with(|o| *o.borrow_mut() = prev);
        }
    }
    let prev = OVERRIDE.with(|o| o.borrow_mut().replace(Rc::new(source)));
    let _restore = Restore(prev);
    f()
}
