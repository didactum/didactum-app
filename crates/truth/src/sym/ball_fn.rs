//! Elementary functions of [`Ball`], built only from its outward-rounded arithmetic.
//!
//! The platform's `ln`, `atan` and friends are used at most to *guess*; an identity evaluated in
//! intervals then turns the guess into an enclosure, so a poor guess costs width and never truth.

use super::ball::{outward, Ball, BallError};

/// ln 2 in two pieces. The first has over 20 trailing zero bits, so its product with a small integer is exact.
const LN2_HIGH: f64 = f64::from_bits(0x3fe6_2e42_fee0_0000);
const LN2_LOW: f64 = f64::from_bits(0x3dea_39ef_3579_3c76);
/// π/2 in three pieces, the first two with over 20 trailing zero bits.
const HALF_PI_HIGH: f64 = f64::from_bits(0x3ff9_21fb_5440_0000);
const HALF_PI_MID: f64 = f64::from_bits(0x3dd0_b461_1a60_0000);
const HALF_PI_LOW: f64 = f64::from_bits(0x3ba3_198a_2e03_7073);
/// Past this many quarter turns the reduction would lose its exactness.
const MAX_QUARTER_TURNS: f64 = 1_000_000.0;

type Out = Result<Ball, BallError>;

fn exactly(x: f64) -> Ball {
    Ball::point(x).unwrap_or(Ball::ZERO)
}

/// A constant known to the nearest float.
fn nearest(x: f64) -> Out {
    outward(x, x)
}

/// Apply an increasing function through its ends.
fn increasing(x: Ball, f: impl Fn(f64) -> Out) -> Out {
    let (lo, hi) = (f(x.lo())?, f(x.hi())?);
    Ok(lo.hull(hi))
}

/// The Taylor sum `1 + t/a₁ + t²/(a₁a₂) + …` with `a_k = divisors(k)`, widened by a bound on its tail.
fn series(t: Ball, terms: i32, divisors: impl Fn(i32) -> i32) -> Out {
    let mut sum = Ball::ONE;
    for k in (1..=terms).rev() {
        sum = Ball::ONE.add(t.mul(sum)?.div(Ball::int(divisors(k)))?)?;
    }
    // Ratios of later terms stay below 1/2, so the tail is at most twice the first term left out.
    let mut tail = exactly(t.magnitude()).div(Ball::int(divisors(terms + 1)))?;
    for k in 1..=terms {
        tail = tail.mul(exactly(t.magnitude()))?.div(Ball::int(divisors(k)))?;
    }
    let reach = 2.0 * tail.hi();
    sum.add(Ball::new(-reach, reach).ok_or(BallError::Overflow)?)
}

fn exp_point(x: f64) -> Out {
    if x == 0.0 {
        return Ok(Ball::ONE);
    }
    if x > 709.7 {
        return Err(BallError::Overflow);
    }
    if x < -745.2 {
        return Ok(Ball::new(0.0, f64::from_bits(1)).unwrap_or(Ball::ZERO));
    }
    let k = (x / std::f64::consts::LN_2).round();
    let r = exactly(x).sub(exactly(k * LN2_HIGH))?.sub(exactly(k).mul(nearest(LN2_LOW)?)?)?;
    let unit = series(r, 18, |k| k)?;
    // Scaling by a power of two is exact except where it underflows, which stepping outward covers.
    let half = (k / 2.0).trunc();
    let scale = |y: f64| y * 2f64.powi(half as i32) * 2f64.powi((k - half) as i32);
    let (lo, hi) = (scale(unit.lo()), scale(unit.hi()));
    if lo >= f64::MIN_POSITIVE {
        return Ball::new(lo, hi).ok_or(BallError::Overflow);
    }
    Ok(outward(lo.next_down(), hi.next_up())?.clamp(0.0, f64::MAX))
}

fn ln_point(x: f64) -> Out {
    if x == 1.0 {
        return Ok(Ball::ZERO);
    }
    if x < 1e-290 {
        // Lift subnormals, exactly, to where the guess below cannot overflow.
        let ln2 = exactly(LN2_HIGH).add(nearest(LN2_LOW)?)?;
        return ln_point(x * 2f64.powi(200))?.sub(ln2.mul(Ball::int(200))?);
    }
    let guess = x.ln();
    if !guess.is_finite() {
        return Err(BallError::Overflow);
    }
    // ln x = guess + ln(x·e^-guess), and 1 - 1/w ≤ ln w ≤ w - 1 near w = 1.
    let w = exactly(x).mul(exp_point(-guess)?)?;
    let upper = w.sub(Ball::ONE)?;
    exactly(guess).add(upper.div(w)?.hull(upper))
}

/// `(sin x, cos x)` for one float.
fn sin_cos_point(x: f64) -> Result<(Ball, Ball), BallError> {
    if x == 0.0 {
        return Ok((Ball::ZERO, Ball::ONE));
    }
    let k = (x / std::f64::consts::FRAC_PI_2).round();
    if k.abs() > MAX_QUARTER_TURNS {
        let any = Ball::new(-1.0, 1.0).unwrap_or(Ball::ONE);
        return Ok((any, any));
    }
    let r = exactly(x)
        .sub(exactly(k * HALF_PI_HIGH))?
        .sub(exactly(k * HALF_PI_MID))?
        .sub(exactly(k).mul(nearest(HALF_PI_LOW)?)?)?;
    let t = r.powi(2)?.neg();
    let sin = r.mul(series(t, 10, |k| 2 * k * (2 * k + 1))?)?.clamp(-1.0, 1.0);
    let cos = series(t, 10, |k| 2 * k * (2 * k - 1))?.clamp(-1.0, 1.0);
    Ok(match (k as i64).rem_euclid(4) {
        0 => (sin, cos),
        1 => (cos, sin.neg()),
        2 => (sin.neg(), cos.neg()),
        _ => (cos.neg(), sin),
    })
}

fn tan_point(x: f64) -> Out {
    let (sin, cos) = sin_cos_point(x)?;
    sin.div(cos)
}

fn atan_point(x: f64) -> Out {
    if x == 0.0 {
        return Ok(Ball::ZERO);
    }
    if x.abs() > 1.0 {
        let quarter = Ball::PI.div(Ball::int(2))?;
        let rest = increasing(exactly(x).recip()?, atan_point)?;
        return if x > 0.0 { quarter } else { quarter.neg() }.sub(rest);
    }
    // atan x = guess + atan(d) with d = (x - tan guess)/(1 + x·tan guess), and atan d lies between 0 and d.
    let guess = x.atan();
    let t = tan_point(guess)?;
    let d = exactly(x).sub(t)?.div(Ball::ONE.add(exactly(x).mul(t)?)?)?;
    exactly(guess).add(d.hull(Ball::ZERO))
}

fn asin_point(x: f64) -> Out {
    if x.abs() == 1.0 {
        let quarter = Ball::PI.div(Ball::int(2))?;
        return Ok(if x > 0.0 { quarter } else { quarter.neg() });
    }
    let x = exactly(x);
    let leg = Ball::ONE.sub(x)?.mul(Ball::ONE.add(x)?)?.sqrt()?;
    increasing(x.div(leg)?, atan_point)
}

/// Whether `[lo, hi]` may hold a point `offset + 2πn`, given everything in turns.
fn may_hit(x: Ball, offset: Ball) -> Result<bool, BallError> {
    let turn = Ball::PI.mul(Ball::int(2))?;
    let turns = |end: f64| exactly(end).sub(offset)?.div(turn);
    Ok(turns(x.hi())?.hi().floor() >= turns(x.lo())?.lo().ceil())
}

fn wave(x: Ball, at: impl Fn(f64) -> Out, crest: Ball, trough: Ball) -> Out {
    let mut out = at(x.lo())?.hull(at(x.hi())?);
    // Once the ends span everything there is no crest left to look for.
    if !x.is_point() && (out.lo() > -1.0 || out.hi() < 1.0) {
        if may_hit(x, crest)? {
            out = out.hull(Ball::ONE);
        }
        if may_hit(x, trough)? {
            out = out.hull(Ball::ONE.neg());
        }
    }
    Ok(out)
}

impl Ball {
    pub fn exp(self) -> Out {
        increasing(self, exp_point)
    }

    pub fn ln(self) -> Out {
        if self.lo() <= 0.0 {
            return Err(BallError::Domain("the logarithm"));
        }
        increasing(self, ln_point)
    }

    pub fn sin(self) -> Out {
        let quarter = Self::PI.div(Self::int(2))?;
        wave(self, |x| Ok(sin_cos_point(x)?.0), quarter, quarter.neg())
    }

    pub fn cos(self) -> Out {
        wave(self, |x| Ok(sin_cos_point(x)?.1), Self::ZERO, Self::PI)
    }

    pub fn tan(self) -> Out {
        if self.cos()?.contains(0.0) {
            return Err(BallError::DivisionByZero);
        }
        // With no pole inside, the tangent only climbs.
        increasing(self, tan_point)
    }

    pub fn atan(self) -> Out {
        increasing(self, atan_point)
    }

    pub fn asin(self) -> Out {
        if self.lo() < -1.0 || self.hi() > 1.0 {
            return Err(BallError::Domain("the inverse sine"));
        }
        increasing(self, asin_point)
    }

    pub fn acos(self) -> Out {
        if self.lo() < -1.0 || self.hi() > 1.0 {
            return Err(BallError::Domain("the inverse cosine"));
        }
        let turned = Self::PI.div(Self::int(2))?.sub(self.asin()?)?;
        Ok(turned.clamp(0.0, Self::PI.hi()))
    }
}
