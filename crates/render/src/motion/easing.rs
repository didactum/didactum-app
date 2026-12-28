//! Easing in value space: every curve maps a span's progress to how far its value has gone.

/// How a value travels between two keys.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Easing {
    Linear,
    /// `cubicBezier(x1, y1, x2, y2)`; the named eases are rows of [`NAMED`].
    CubicBezier(f64, f64, f64, f64),
    /// A damped spring of unit mass, from rest.
    Spring { stiffness: f64, damping: f64 },
}

/// The curves with a name. The first spelling is the one shown to authors.
pub const NAMED: &[(&[&str], Easing)] = &[
    (&["linear"], Easing::Linear),
    (&["easeIn", "in", "ease-in", "ease_in"], Easing::CubicBezier(0.42, 0.0, 1.0, 1.0)),
    (&["easeOut", "out", "ease-out", "ease_out"], Easing::CubicBezier(0.0, 0.0, 0.58, 1.0)),
    (&["easeInOut", "inOut", "in_out", "ease-in-out", "ease"], Easing::CubicBezier(0.42, 0.0, 0.58, 1.0)),
    (&["spring"], Easing::Spring { stiffness: 120.0, damping: 14.0 }),
];

/// What is left of a spring's swing when it counts as settled.
const SETTLED: f64 = 1e-3;

impl Default for Easing {
    fn default() -> Self {
        Self::CubicBezier(0.42, 0.0, 0.58, 1.0)
    }
}

impl Easing {
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        if let Some((_, easing)) = NAMED.iter().find(|(names, _)| names.iter().any(|n| n.eq_ignore_ascii_case(raw))) {
            return Some(*easing);
        }
        let (name, args) = raw.strip_suffix(')')?.split_once('(')?;
        let args: Vec<f64> = args.split(',').map(|a| a.trim().parse().ok().filter(|v: &f64| v.is_finite())).collect::<Option<_>>()?;
        match (name.trim().to_ascii_lowercase().as_str(), args[..].as_ref()) {
            ("cubicbezier" | "cubic-bezier" | "cubic", &[x1, y1, x2, y2]) => {
                let y = |v: f64| v.clamp(-2.0, 3.0);
                Some(Self::CubicBezier(x1.clamp(0.0, 1.0), y(y1), x2.clamp(0.0, 1.0), y(y2)))
            }
            ("spring", &[stiffness, damping]) => Some(Self::Spring {
                stiffness: stiffness.clamp(1.0, 2000.0),
                damping: damping.clamp(1.0, 200.0),
            }),
            _ => None,
        }
    }

    /// How far the value has gone at `progress` (`0..=1`) of a span `secs` long. Exactly 0 at the
    /// start and exactly 1 at the end; springs and steep curves may pass 1 in between.
    pub fn at(self, progress: f64, secs: f64) -> f64 {
        if progress.is_nan() || progress <= 0.0 {
            return 0.0;
        }
        if progress >= 1.0 {
            return 1.0;
        }
        match self {
            Self::Linear => progress,
            Self::CubicBezier(x1, y1, x2, y2) => bezier(solve_x(progress, x1, x2), y1, y2),
            Self::Spring { stiffness, damping } => {
                // A spring too slow for its span is played faster, so it always lands.
                let secs = secs.max(settling_time(stiffness, damping));
                let raw = spring(progress * secs, stiffness, damping);
                raw + (1.0 - spring(secs, stiffness, damping)) * progress
            }
        }
    }
}

/// One coordinate of a cubic bezier from 0 to 1 with inner handles `a` and `b`.
fn bezier(t: f64, a: f64, b: f64) -> f64 {
    let u = 1.0 - t;
    3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
}

/// The curve parameter where the bezier's x is `x`. X never runs back, so bisection is sure.
fn solve_x(x: f64, x1: f64, x2: f64) -> f64 {
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..40 {
        let mid = (lo + hi) * 0.5;
        if bezier(mid, x1, x2) < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    (lo + hi) * 0.5
}

/// Where a unit-mass spring is `t` seconds after it lets go of 0 for 1.
fn spring(t: f64, stiffness: f64, damping: f64) -> f64 {
    let omega = stiffness.sqrt();
    let zeta = damping / (2.0 * omega);
    if (zeta - 1.0).abs() < 1e-3 {
        return 1.0 - (-omega * t).exp() * (1.0 + omega * t);
    }
    if zeta < 1.0 {
        let swing = omega * (1.0 - zeta * zeta).sqrt();
        let fade = (-zeta * omega * t).exp();
        return 1.0 - fade * ((swing * t).cos() + zeta * omega / swing * (swing * t).sin());
    }
    let root = (zeta * zeta - 1.0).sqrt();
    let (slow, fast) = (-omega * (zeta - root), -omega * (zeta + root));
    1.0 - (fast * (slow * t).exp() - slow * (fast * t).exp()) / (fast - slow)
}

fn settling_time(stiffness: f64, damping: f64) -> f64 {
    let omega = stiffness.sqrt();
    let zeta = damping / (2.0 * omega);
    let slowest = if zeta > 1.0 { zeta - (zeta * zeta - 1.0).sqrt() } else { zeta };
    -SETTLED.ln() / (slowest * omega)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_ease_starts_at_0_and_lands_on_1_without_a_jump() {
        let mut eases: Vec<Easing> = NAMED.iter().map(|(_, e)| *e).collect();
        eases.extend(["cubicBezier(0.2,0,0,1)", "spring(400,8)", "spring(4,2)", "spring(50,200)"].map(|s| Easing::parse(s).unwrap()));
        for ease in eases {
            for secs in [0.1, 1.0, 5.0] {
                assert_eq!((ease.at(0.0, secs), ease.at(1.0, secs)), (0.0, 1.0));
                let near_end = ease.at(1.0 - 1e-6, secs);
                assert!((near_end - 1.0).abs() < 1e-3, "{ease:?} over {secs}s lands with a jump: {near_end}");
                assert!((0..=200).all(|i| ease.at(f64::from(i) / 200.0, secs).is_finite()), "{ease:?}");
            }
        }
        let bouncy = Easing::parse("spring(200,6)").unwrap();
        assert!((1..100).any(|i| bouncy.at(f64::from(i) / 100.0, 2.0) > 1.05), "a loose spring passes its mark");
        for bad in ["bounce", "cubicBezier(1,2)", "spring(a,b)", "spring(1,NaN)", ""] {
            assert_eq!(Easing::parse(bad), None, "{bad}");
        }
    }
}
