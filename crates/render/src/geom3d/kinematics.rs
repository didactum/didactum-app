//! Looping motion, solved here and sent as poses, so the viewport only interpolates.

use std::f32::consts::TAU;

use glam::{Quat, Vec3};
use serde::{Deserialize, Serialize};

/// How a part moves over one cycle, from where it was placed.
#[derive(Debug, Clone, PartialEq)]
pub enum Motion {
    /// Turns about an axis through `pivot`. A driven gear turns by minus the ratio of the teeth.
    Turn { pivot: Vec3, axis: Vec3, turns: f32 },
    /// Goes out by `by` and comes back.
    Slide { by: Vec3 },
    /// The sliding end of a crank and rod, `toward` the way it points at top dead centre.
    Piston { axis: Vec3, toward: Vec3, throw: f32, rod: f32, turns: f32 },
    /// The rod between them. `pin` is where it holds the crank at top dead centre.
    Rod { pin: Vec3, axis: Vec3, toward: Vec3, throw: f32, rod: f32, turns: f32 },
}

#[derive(Debug, Clone, PartialEq)]
pub struct MotionSpec {
    pub motion: Motion,
    /// How far the part trails its driver, in cycles: a first-order lag, so it also softens the
    /// swing of anything that goes back and forth.
    pub lag: f32,
}

/// One cycle of a part's motion: `[x, y, z, qx, qy, qz, qw]` at even steps, both ends included.
/// A point `p` of the part goes to `q * p + xyz`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KinematicTrack {
    /// Seconds one cycle takes.
    pub period: f32,
    pub frames: Vec<[f32; 7]>,
}

const FRAMES_PER_TURN: f32 = 48.0;
const MAX_FRAMES: usize = 480;

/// The pose at `phase` cycles, before any lag.
fn pose(motion: &Motion, phase: f32) -> (Vec3, Quat) {
    let about = |pivot: Vec3, turn: Quat| pivot - turn * pivot;
    match *motion {
        Motion::Turn { pivot, axis, turns } => {
            let turn = Quat::from_axis_angle(axis.normalize_or(Vec3::Y), TAU * turns * phase);
            (about(pivot, turn), turn)
        }
        Motion::Slide { by } => (by * (0.5 - 0.5 * (TAU * phase).cos()), Quat::IDENTITY),
        Motion::Piston { axis, toward, throw, rod, turns } => {
            let (travel, _, _) = crank(axis, toward, throw, rod, TAU * turns * phase);
            (travel, Quat::IDENTITY)
        }
        Motion::Rod { pin, axis, toward, throw, rod, turns } => {
            let (_, pin_travel, lean) = crank(axis, toward, throw, rod, TAU * turns * phase);
            (about(pin, lean) + pin_travel, lean)
        }
    }
}

/// `(travel of the sliding end, travel of the crank pin, lean of the rod)` at a crank angle.
fn crank(axis: Vec3, toward: Vec3, throw: f32, rod: f32, angle: f32) -> (Vec3, Vec3, Quat) {
    let axis = axis.normalize_or(Vec3::Z);
    let toward = toward.reject_from_normalized(axis).normalize_or(axis.any_orthonormal_vector());
    // A rod shorter than the throw would tear off its pin.
    let rod = rod.max(throw * 1.05).max(1e-4);
    let sideways = axis.cross(toward);
    let (sin, cos) = angle.sin_cos();
    let reach = throw * cos + (rod * rod - (throw * sin).powi(2)).max(0.0).sqrt();
    let pin_travel = toward * (throw * cos - throw) + sideways * (throw * sin);
    let lean = Quat::from_axis_angle(axis, -(throw * sin / rod).clamp(-1.0, 1.0).asin());
    (toward * (reach - throw - rod), pin_travel, lean)
}

/// Solves one steady cycle.
pub fn solve(spec: &MotionSpec, period: f32) -> KinematicTrack {
    let turns = match spec.motion {
        Motion::Turn { turns, .. } | Motion::Piston { turns, .. } | Motion::Rod { turns, .. } => turns.abs(),
        Motion::Slide { .. } => 1.0,
    };
    let steps = ((FRAMES_PER_TURN * turns).ceil() as usize).clamp(FRAMES_PER_TURN as usize, MAX_FRAMES);
    let lag = spec.lag.clamp(0.0, 0.5);
    let frames = (0..=steps)
        .map(|i| {
            let (at, turn) = settled(&spec.motion, i as f32 / steps as f32, lag);
            [at.x, at.y, at.z, turn.x, turn.y, turn.z, turn.w].map(|v| (v * 1e4).round() / 1e4)
        })
        .collect();
    KinematicTrack { period: period.max(0.1), frames }
}

/// The first-order response once it has settled. The part is where its driver was, averaged
/// over the past with weights that fade as `exp(-age / lag)`.
fn settled(motion: &Motion, phase: f32, lag: f32) -> (Vec3, Quat) {
    if lag < 1e-4 {
        return pose(motion, phase);
    }
    // A steady turn trails by a fixed angle.
    if let Motion::Turn { .. } = motion {
        return pose(motion, phase - lag);
    }
    // Midpoints of equal shares of the weight, so the sum needs no scaling.
    const SAMPLES: usize = 64;
    let (mut at, mut sum) = (Vec3::ZERO, [0.0f32; 4]);
    for i in 0..SAMPLES {
        let age = -lag * (1.0 - (i as f32 + 0.5) / SAMPLES as f32).ln();
        let (p, q) = pose(motion, phase - age);
        at += p;
        // The poses averaged here lean by less than a right angle, so the signs already agree.
        q.to_array().iter().zip(&mut sum).for_each(|(v, s)| *s += v);
    }
    (at / SAMPLES as f32, Quat::from_array(sum).normalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(track: &KinematicTrack, i: usize, p: Vec3) -> Vec3 {
        let f = track.frames[i];
        Quat::from_xyzw(f[3], f[4], f[5], f[6]).normalize() * p + Vec3::new(f[0], f[1], f[2])
    }

    fn still(motion: Motion) -> MotionSpec {
        MotionSpec { motion, lag: 0.0 }
    }

    #[test]
    fn a_crank_its_rod_and_its_piston_stay_joined_all_the_way_round() {
        let (axis, toward, throw, rod, turns) = (Vec3::Z, Vec3::Y, 0.5, 1.6, 1.0);
        let pin = Vec3::Y * throw;
        let wrist = Vec3::Y * (throw + rod);
        let crank = solve(&still(Motion::Turn { pivot: Vec3::ZERO, axis, turns }), 2.0);
        let arm = solve(&still(Motion::Rod { pin, axis, toward, throw, rod, turns }), 2.0);
        let head = solve(&still(Motion::Piston { axis, toward, throw, rod, turns }), 2.0);
        assert_eq!((crank.frames.len(), arm.frames.len()), (49, 49));
        for i in 0..crank.frames.len() {
            assert!(place(&crank, i, pin).distance(place(&arm, i, pin)) < 2e-3, "big end at {i}");
            let end = place(&head, i, wrist);
            assert!(end.distance(place(&arm, i, wrist)) < 2e-3, "small end at {i}");
            assert!(end.x.abs() < 1e-3, "the piston keeps to its line");
        }
        // Half a turn on, the piston has gone down by twice the throw.
        assert!((wrist.y - place(&head, 24, wrist).y - 2.0 * throw).abs() < 1e-3);
        assert_eq!(crank, solve(&still(Motion::Turn { pivot: Vec3::ZERO, axis, turns }), 2.0));
    }

    #[test]
    fn lag_trails_and_softens_and_a_cycle_still_closes() {
        let spec = |lag| MotionSpec { motion: Motion::Slide { by: Vec3::X }, lag };
        let (sharp, soft) = (solve(&spec(0.0), 1.0), solve(&spec(0.15), 1.0));
        let peak = |t: &KinematicTrack| {
            t.frames.iter().enumerate().max_by(|a, b| a.1[0].total_cmp(&b.1[0])).map(|(i, f)| (i, f[0])).unwrap()
        };
        assert!(peak(&soft).0 > peak(&sharp).0 && peak(&soft).1 < 0.95, "{:?} {:?}", peak(&soft), peak(&sharp));
        assert!((soft.frames[0][0] - soft.frames[48][0]).abs() < 1e-3);
        // Nonsense input stays finite.
        let odd = Motion::Rod { pin: Vec3::ZERO, axis: Vec3::ZERO, toward: Vec3::ZERO, throw: 2.0, rod: 0.0, turns: 9.0 };
        let track = solve(&MotionSpec { motion: odd, lag: 9.0 }, 0.0);
        assert!(track.frames.len() <= MAX_FRAMES + 1 && track.frames.iter().flatten().all(|v| v.is_finite()));
    }
}
