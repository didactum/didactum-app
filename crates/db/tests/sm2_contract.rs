//! The rating buttons preview the interval the scheduler will give. `fixtures/sm2_contract.json`
//! is that contract: every row is what `compute_sm2` returns, and the web app's `sm2Interval` must
//! return the same number (`web/tests/sm2-contract.test.ts`). After an intentional scheduler
//! change, regenerate it with `SM2_CONTRACT_WRITE=1 cargo test -p db --test sm2_contract`.

use db::compute_sm2;
use protocol::types::FlashcardRating::{self, Again, Easy, Good, Hard};
use serde_json::{json, Value};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/sm2_contract.json");

/// Ease factors include the floor's edges and a non-finite one (`null`), intervals include the
/// 100-year ceiling's edges and damaged negatives, repetitions include a damaged negative.
fn rows() -> Vec<Value> {
    let eases = [None, Some(0.0), Some(1.0), Some(1.29), Some(1.3), Some(1.31), Some(2.5), Some(2.6), Some(3.7), Some(1e300)];
    let intervals = [-3, 0, 1, 2, 3, 6, 15, 100, 36_499, 36_500, 36_501, 1_000_000];
    let repetitions = [-1, 0, 1, 2, 3, 10];
    let ratings: [(FlashcardRating, &str); 4] = [(Again, "again"), (Hard, "hard"), (Good, "good"), (Easy, "easy")];
    let mut out = Vec::new();
    for ease in eases {
        for interval in intervals {
            for reps in repetitions {
                for (rating, name) in ratings {
                    let step = compute_sm2(ease.unwrap_or(f64::NAN), interval, reps, 0, rating, 0);
                    out.push(json!([ease, interval, reps, name, step.interval_days]));
                }
            }
        }
    }
    out
}

#[test]
fn the_web_previews_are_the_scheduler_intervals() {
    let rows = Value::Array(rows());
    if std::env::var_os("SM2_CONTRACT_WRITE").is_some() {
        let lines: Vec<String> = rows.as_array().unwrap().iter().map(Value::to_string).collect();
        std::fs::write(FIXTURE, format!("[\n{}\n]\n", lines.join(",\n"))).unwrap();
    }
    let stored: Value = serde_json::from_str(&std::fs::read_to_string(FIXTURE).unwrap()).unwrap();
    assert_eq!(stored, rows, "fixture is stale: SM2_CONTRACT_WRITE=1 regenerates it");
}
