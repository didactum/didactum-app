//! SM-2 invariants over 10,000 seeded rating sequences, including damaged starting states.

use db::{compute_sm2, Sm2Step, EASE_FLOOR};
use protocol::types::FlashcardRating::{self, Again, Easy, Good, Hard};

const DAY: i64 = 86_400;
/// The documented ceiling: 100 years.
const LONGEST: i64 = 36_500;

/// SplitMix64: a failing sequence number reproduces the same ratings every run.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % n as u64) as usize
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}

#[test]
fn ten_thousand_sequences_never_overflow_or_collapse() {
    let ratings: [FlashcardRating; 4] = [Again, Hard, Good, Easy];
    let eases = [2.5, 1.3, 0.0, -9.0, 1e300, f64::INFINITY, f64::NEG_INFINITY, f64::NAN];
    let counts = [0, 1, 2, 40, -1, i64::MIN, i64::MAX - 1, i64::MAX];
    let now = 1_790_000_000;

    for seq in 0..10_000_u64 {
        let mut rng = Rng(seq);
        // Half start as a new card, half from a row an older build or a bad import damaged.
        let mut card = Sm2Step { ease_factor: 2.5, interval_days: 0, repetitions: 0, lapses: 0, due_at: now };
        if seq % 2 == 1 {
            card.ease_factor = rng.pick(&eases);
            card.interval_days = rng.pick(&counts);
            card.repetitions = rng.pick(&counts);
            card.lapses = rng.pick(&counts);
        }
        // Every tenth sequence is a long run of one rating, the way to the extremes.
        let held = (seq % 10 < 2).then(|| rng.pick(&ratings));
        for step in 0..1 + rng.below(120) {
            let rating = held.unwrap_or_else(|| rng.pick(&ratings));
            card = compute_sm2(card.ease_factor, card.interval_days, card.repetitions, card.lapses, rating, now);
            let at = format!("sequence {seq} step {step} {rating:?}: {card:?}");
            assert!(card.ease_factor.is_finite() && card.ease_factor >= EASE_FLOOR, "{at}");
            assert!((1..=LONGEST).contains(&card.interval_days), "{at}");
            assert!(card.repetitions >= 0 && card.lapses >= 0, "{at}");
            assert_eq!(card.due_at, now + card.interval_days * DAY, "{at}");
        }
    }
}
