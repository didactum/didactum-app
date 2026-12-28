//! The analytic two-bone solver: an arm or a leg that reaches for a point.

/// A solved chain. Both bones keep their exact length.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limb {
    pub joint: [f64; 2],
    pub tip: [f64; 2],
}

/// Solves a chain of bones `upper` and `lower` hung from `root` so its tip lands on `target`, or
/// points at it from as near as the bones allow: the reach is held to
/// `|upper - lower| ..= upper + lower`. The joint bends to the side `pole` lies on.
pub fn solve_two_bone(root: [f64; 2], target: [f64; 2], upper: f64, lower: f64, pole: Option<[f64; 2]>) -> Limb {
    let finite = |p: [f64; 2]| p[0].is_finite() && p[1].is_finite();
    let bone = |v: f64| if v.is_finite() { v.abs() } else { 0.0 };
    let (upper, lower) = (bone(upper), bone(lower));
    let root = if finite(root) { root } else { [0.0; 2] };
    let target = if finite(target) { target } else { root };

    let (dx, dy) = (target[0] - root[0], target[1] - root[1]);
    let asked = dx.hypot(dy);
    // A target on the root has no direction; hang straight down.
    let (ux, uy) = if asked > 1e-9 { (dx / asked, dy / asked) } else { (0.0, 1.0) };
    let reach = asked.clamp((upper - lower).abs(), upper + lower);

    // Law of cosines for the angle at the root, between the first bone and the line to the target.
    let cos = if reach > 1e-9 && upper > 1e-9 {
        ((upper * upper + reach * reach - lower * lower) / (2.0 * upper * reach)).clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let sin = (1.0 - cos * cos).sqrt();
    let side = match pole.filter(|p| finite(*p)) {
        Some(p) if ux * (p[1] - root[1]) - uy * (p[0] - root[0]) < 0.0 => -1.0,
        _ => 1.0,
    };
    Limb {
        joint: [
            root[0] + upper * (ux * cos - uy * sin * side),
            root[1] + upper * (uy * cos + ux * sin * side),
        ],
        tip: [root[0] + ux * reach, root[1] + uy * reach],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn far(a: [f64; 2], b: [f64; 2]) -> f64 {
        (a[0] - b[0]).hypot(a[1] - b[1])
    }

    #[test]
    fn bones_keep_their_length_wherever_the_target_is() {
        let root = [40.0, -25.0];
        for (upper, lower) in [(80.0, 60.0), (60.0, 80.0), (50.0, 50.0), (70.0, 0.0), (0.0, 30.0), (0.0, 0.0)] {
            for step in 0..720 {
                let (angle, reach) = (f64::from(step).to_radians(), f64::from(step % 37) * 6.0);
                let target = [root[0] + reach * angle.cos(), root[1] + reach * angle.sin()];
                let limb = solve_two_bone(root, target, upper, lower, Some([0.0, -500.0]));
                assert!(limb.joint.iter().chain(&limb.tip).all(|v| v.is_finite()));
                assert!((far(root, limb.joint) - upper).abs() < 1e-6, "upper bone {upper}/{lower} at {reach}");
                assert!((far(limb.joint, limb.tip) - lower).abs() < 1e-6, "lower bone {upper}/{lower} at {reach}");
                let asked = far(root, target);
                if ((upper - lower).abs()..=upper + lower).contains(&asked) {
                    assert!(far(limb.tip, target) < 1e-6, "a target in reach is touched");
                }
            }
        }
    }

    #[test]
    fn past_its_reach_it_points_and_the_pole_picks_the_side() {
        let straight = solve_two_bone([0.0, 0.0], [500.0, 0.0], 80.0, 60.0, None);
        assert!(far(straight.tip, [140.0, 0.0]) < 1e-9 && straight.joint[1].abs() < 1e-5);
        let folded = solve_two_bone([0.0, 0.0], [5.0, 0.0], 80.0, 60.0, None);
        assert!((far([0.0, 0.0], folded.tip) - 20.0).abs() < 1e-9);
        let on_root = solve_two_bone([3.0, 3.0], [3.0, 3.0], 50.0, 50.0, None);
        assert!(far(on_root.tip, [3.0, 3.0]) < 1e-9 && far(on_root.joint, [3.0, 3.0]) > 49.0);

        let up = solve_two_bone([0.0, 0.0], [100.0, 0.0], 80.0, 60.0, Some([50.0, -90.0]));
        let down = solve_two_bone([0.0, 0.0], [100.0, 0.0], 80.0, 60.0, Some([50.0, 90.0]));
        assert!(up.joint[1] < -1.0 && down.joint[1] > 1.0, "{up:?} {down:?}");
        let nan = solve_two_bone([f64::NAN, 0.0], [f64::INFINITY, 1.0], f64::NAN, 60.0, Some([f64::NAN, 0.0]));
        assert!(nan.joint.iter().chain(&nan.tip).all(|v| v.is_finite()));
    }
}
