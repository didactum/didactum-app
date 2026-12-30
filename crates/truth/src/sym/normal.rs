//! Rational normal form: an expression as one polynomial fraction over *generators*.
//!
//! Every variable, root, exponential, sine and cosine becomes a generator, multiples of one angle
//! share its half, third… and the relations that hold exactly (`sin² = 1 - cos²`, `(√u)² = u`,
//! `|u|² = u²`, `i² = -1`) are divided out. A numerator that reduces to nothing is therefore a proof
//! that the expression is zero. The converse needs all generators to be independent.

use super::canon::{add, func, mul, pow, scale, split_coefficient};
use super::expr::{rat, Expr, Func, Rational, SymError, MAX_NODES};
use super::poly::{Poly, Work};
use super::prepare::{prepare, Logs};
use super::special::{gcd, lcm};
use num_bigint::BigInt;
use num_traits::{One, Signed, ToPrimitive, Zero};
use std::collections::BTreeMap;

/// Powers and angle multiples past this are left alone.
const MAX_POWER: i64 = 64;
/// Coefficient products one normal form may take.
const FIELD_WORK: u64 = 40_000;

/// What the normal form says about `e = 0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ZeroTest {
    Zero,
    NonZero,
    Unknown,
}

pub(crate) fn zero_test(e: &Expr) -> Result<ZeroTest, SymError> {
    let mut field = Field::new(Logs::Absolute);
    let num = field.normalize(e)?.num;
    let independent = field.gens.iter().enumerate().all(|(i, g)| !num.uses(i) || matches!(g, Expr::Var(_)) || *g == Expr::I);
    Ok(if num.is_zero() {
        ZeroTest::Zero
    } else if independent {
        ZeroTest::NonZero
    } else {
        ZeroTest::Unknown
    })
}

/// The expanded, cancelled form of `e`.
pub(crate) fn reduced(e: &Expr) -> Result<Expr, SymError> {
    reduced_with(e, Logs::SameDomain)
}

pub(crate) fn reduced_with(e: &Expr, logs: Logs) -> Result<Expr, SymError> {
    let mut field = Field::new(logs);
    let f = field.normalize(e)?;
    let shared = f.num.gcd(&f.den);
    let (num, den) = match (f.num.div_exact(&shared), f.den.div_exact(&shared)) {
        (Some(n), Some(d)) => (n, d),
        _ => (f.num, f.den),
    };
    let (num, den) = field.rationalized(num, den)?;
    let den = field.expr(&den);
    Ok(mul([field.expr(&num), pow(den, Expr::int(-1))]))
}

/// Numerator of `e` as a polynomial in its generators, with the generators. It may vanish at points
/// where a logarithm in `e` is undefined.
pub(crate) fn numerator(e: &Expr) -> Result<(Field, Poly), SymError> {
    let mut field = Field::new(Logs::Absolute);
    let f = field.normalize(e)?;
    let shared = f.num.gcd(&f.den);
    let num = f.num.div_exact(&shared).unwrap_or(f.num);
    Ok((field, num))
}

#[derive(Debug, Clone)]
struct Frac {
    num: Poly,
    den: Poly,
}

impl Frac {
    fn whole(num: Poly) -> Self {
        Self { num, den: Poly::one() }
    }

    fn mul(&self, o: &Self, work: &Work) -> Result<Self, SymError> {
        Ok(Self { num: self.num.mul(&o.num, work)?, den: self.den.mul(&o.den, work)? })
    }

    fn add(&self, o: &Self, work: &Work) -> Result<Self, SymError> {
        if self.den == o.den {
            return Ok(Self { num: self.num.add(&o.num), den: self.den.clone() });
        }
        let shared = self.den.gcd(&o.den);
        let (Some(a), Some(b)) = (self.den.div_exact(&shared), o.den.div_exact(&shared)) else {
            return Err(SymError::TooLarge);
        };
        Ok(Self { num: self.num.mul(&b, work)?.add(&o.num.mul(&a, work)?), den: self.den.mul(&b, work)? })
    }

    fn recip(self) -> Result<Self, SymError> {
        if self.num.is_zero() {
            return Err(super::ball::BallError::DivisionByZero.into());
        }
        Ok(Self { num: self.den, den: self.num })
    }
}

/// `g^power = num/den`.
struct Rule {
    power: u32,
    value: Frac,
}

/// The generators of one expression and the relations between them.
pub(crate) struct Field {
    work: Work,
    logs: Logs,
    pub(crate) gens: Vec<Expr>,
    index: BTreeMap<Expr, usize>,
    rules: BTreeMap<usize, Rule>,
    /// The largest step that divides every exponent seen on each (base, monomial).
    exponents: BTreeMap<(Expr, Expr), Rational>,
    /// The largest step that divides every multiple seen of each angle.
    angles: BTreeMap<Expr, Rational>,
}

fn whole_power(k: &Rational) -> Result<i64, SymError> {
    k.to_integer().to_i64().filter(|n| k.is_integer() && n.abs() <= MAX_POWER).ok_or(SymError::TooLarge)
}

/// `u` as a sum of rational multiples of monomials.
fn linear_terms(u: &Expr) -> Vec<(Rational, Expr)> {
    match u {
        Expr::Add(v) => v.iter().map(split_coefficient).collect(),
        _ => vec![split_coefficient(u)],
    }
}

impl Field {
    fn new(logs: Logs) -> Self {
        Self {
            work: Work::new(FIELD_WORK),
            logs,
            gens: Vec::new(),
            index: BTreeMap::new(),
            rules: BTreeMap::new(),
            exponents: BTreeMap::new(),
            angles: BTreeMap::new(),
        }
    }

    fn normalize(&mut self, e: &Expr) -> Result<Frac, SymError> {
        if e.node_count() > MAX_NODES {
            return Err(SymError::TooLarge);
        }
        let e = prepare(e, self.logs)?;
        self.survey(&e);
        let f = self.convert(&e)?;
        self.reduce(f)
    }

    /// The polynomial as a canonical expression.
    pub(crate) fn expr(&self, p: &Poly) -> Expr {
        add(p.terms().map(|(m, c)| {
            let powers = m.iter().enumerate().filter(|(_, k)| **k > 0);
            let factors = powers.map(|(i, k)| pow(canonical(&self.gens[i]), Expr::int(i64::from(*k))));
            mul(factors.chain([Expr::Num(c.clone())]))
        }))
    }

    /// Clear square roots of constants, and `i`, from the denominator with its conjugates.
    fn rationalized(&self, mut num: Poly, mut den: Poly) -> Result<(Poly, Poly), SymError> {
        for (g, rule) in self.rules.iter().rev() {
            if rule.power != 2 || den.degree(*g) != 1 || !self.gens[*g].variables().is_empty() {
                continue;
            }
            let parts = den.coefficients(*g);
            let conjugate = parts[0].sub(&parts[1].mul(&Poly::generator(*g, 1), &self.work)?);
            let f = self.reduce(Frac { num: num.mul(&conjugate, &self.work)?, den: den.mul(&conjugate, &self.work)? })?;
            (num, den) = (f.num, f.den);
        }
        let shared = num.gcd(&den);
        if let (Some(n), Some(d)) = (num.div_exact(&shared), den.div_exact(&shared)) {
            (num, den) = (n, d);
        }
        Ok(match den.as_constant() {
            Some(c) => (num.scale(&c.recip()), Poly::one()),
            None => (num, den),
        })
    }

    fn survey(&mut self, e: &Expr) {
        let widen = |seen: &mut Rational, c: &Rational| {
            *seen = Rational::new(gcd(seen.numer(), c.numer()), lcm(seen.denom(), c.denom()));
        };
        match e {
            Expr::Const(_) if *e == Expr::E => {
                widen(self.exponents.entry((Expr::E, Expr::int(1))).or_insert_with(Rational::zero), &Rational::one());
            }
            Expr::Pow(p) if p[1].as_integer().is_none() => {
                for (c, m) in linear_terms(&p[1]) {
                    // A plain root also meets its base outside the exponent, so its step is 1/n.
                    let c = if m.is_one() { Rational::new(BigInt::one(), c.denom().clone()) } else { c };
                    widen(self.exponents.entry((p[0].clone(), m)).or_insert_with(Rational::zero), &c);
                }
            }
            Expr::Func(Func::Sin | Func::Cos, u) => {
                for (c, m) in linear_terms(u) {
                    widen(self.angles.entry(m).or_insert_with(Rational::zero), &c);
                }
            }
            _ => {}
        }
        e.children().iter().for_each(|c| self.survey(c));
    }

    fn generator(&mut self, e: Expr) -> (usize, bool) {
        if let Some(i) = self.index.get(&e) {
            return (*i, false);
        }
        let i = self.gens.len();
        self.gens.push(e.clone());
        self.index.insert(e, i);
        (i, true)
    }

    fn convert(&mut self, e: &Expr) -> Result<Frac, SymError> {
        match e {
            Expr::Num(r) => Ok(Frac::whole(Poly::constant(r.clone()))),
            Expr::Const(_) if *e == Expr::E => self.exponential(e, &[(Rational::one(), Expr::int(1))]),
            Expr::Const(_) | Expr::Var(_) => {
                let (i, new) = self.generator(e.clone());
                if new && *e == Expr::I {
                    let value = Frac::whole(Poly::constant(rat(-1, 1)));
                    self.rules.insert(i, Rule { power: 2, value });
                }
                Ok(Frac::whole(Poly::generator(i, 1)))
            }
            Expr::Add(v) => {
                let mut acc = Frac::whole(Poly::zero());
                for t in v.iter() {
                    let next = self.convert(t)?;
                    acc = acc.add(&next, &self.work)?;
                }
                self.reduce(acc)
            }
            Expr::Mul(v) => {
                let mut acc = Frac::whole(Poly::one());
                for t in v.iter() {
                    let next = self.convert(t)?;
                    acc = self.reduce(acc.mul(&next, &self.work)?)?;
                }
                Ok(acc)
            }
            Expr::Pow(p) => match p[1].as_integer() {
                Some(n) => {
                    let n = n.to_i64().filter(|n| n.abs() <= MAX_POWER).ok_or(SymError::TooLarge)?;
                    let base = self.convert(&p[0])?;
                    self.power(base, n)
                }
                None => self.exponential(&p[0], &linear_terms(&p[1])),
            },
            Expr::Func(Func::Sin | Func::Cos, u) => {
                let (re, im) = self.wave(&linear_terms(u))?;
                Ok(Frac::whole(if matches!(e, Expr::Func(Func::Cos, _)) { re } else { im }))
            }
            Expr::Func(Func::Abs, u) if !u.has_i() => {
                let (i, new) = self.generator(e.clone());
                if new {
                    let inner = self.convert(u)?;
                    let value = self.power(inner, 2)?;
                    self.rules.insert(i, Rule { power: 2, value });
                }
                Ok(Frac::whole(Poly::generator(i, 1)))
            }
            Expr::Neg(_) | Expr::Func(..) => {
                let (i, _) = self.generator(e.clone());
                Ok(Frac::whole(Poly::generator(i, 1)))
            }
        }
    }

    fn power(&self, base: Frac, n: i64) -> Result<Frac, SymError> {
        let base = if n < 0 { base.recip()? } else { base };
        (0..n.abs()).try_fold(Frac::whole(Poly::one()), |acc, _| self.reduce(acc.mul(&base, &self.work)?))
    }

    /// `base^(Σ cᵢ·mᵢ)` as powers of the generators `base^(stepᵢ·mᵢ)`.
    fn exponential(&mut self, base: &Expr, terms: &[(Rational, Expr)]) -> Result<Frac, SymError> {
        let mut acc = Frac::whole(Poly::one());
        for (c, m) in terms {
            let step = self.exponents.get(&(base.clone(), m.clone())).cloned().unwrap_or_else(Rational::one);
            let k = whole_power(&(c / &step))?;
            let plain = m.is_one() && *base != Expr::E;
            let factor = if plain && step.is_one() {
                self.convert(base)?
            } else {
                let root = Expr::power(base.clone(), scale(&step, m));
                let (i, new) = self.generator(root);
                if new && plain {
                    let power = whole_power(&step.recip())? as u32;
                    let value = self.convert(base)?;
                    self.rules.insert(i, Rule { power, value });
                }
                Frac::whole(Poly::generator(i, 1))
            };
            let factor = self.power(factor, k)?;
            acc = self.reduce(acc.mul(&factor, &self.work)?)?;
        }
        Ok(acc)
    }

    /// `(cos u, sin u)` for `u = Σ cᵢ·mᵢ`, by de Moivre over the angles `stepᵢ·mᵢ`.
    fn wave(&mut self, terms: &[(Rational, Expr)]) -> Result<(Poly, Poly), SymError> {
        let (mut re, mut im) = (Poly::one(), Poly::zero());
        for (c, m) in terms {
            let step = self.angles.get(m).cloned().unwrap_or_else(Rational::one);
            let k = whole_power(&(c / &step))?;
            let angle = scale(&step, m);
            let (s, new) = self.generator(Expr::apply(Func::Sin, angle.clone()));
            let (c, _) = self.generator(Expr::apply(Func::Cos, angle));
            let (sin, cos) = (Poly::generator(s, 1), Poly::generator(c, 1));
            if new {
                let value = Frac::whole(Poly::one().sub(&Poly::generator(c, 2)));
                self.rules.insert(s, Rule { power: 2, value });
            }
            let sin = if k < 0 { sin.scale(&rat(-1, 1)) } else { sin };
            for _ in 0..k.abs() {
                let times = |p: &Poly, q: &Poly| p.mul(q, &self.work);
                let next = times(&re, &cos)?.sub(&times(&im, &sin)?);
                im = self.reduce(Frac::whole(times(&re, &sin)?.add(&times(&im, &cos)?)))?.num;
                re = self.reduce(Frac::whole(next))?.num;
            }
        }
        Ok((re, im))
    }

    /// Divide out every relation, in the numerator and in the denominator.
    fn reduce(&self, f: Frac) -> Result<Frac, SymError> {
        let num = self.reduce_poly(f.num)?;
        let den = self.reduce_poly(f.den)?;
        if den.num.is_zero() {
            return Err(super::ball::BallError::DivisionByZero.into());
        }
        Ok(Frac { num: num.num.mul(&den.den, &self.work)?, den: num.den.mul(&den.num, &self.work)? })
    }

    fn reduce_poly(&self, p: Poly) -> Result<Frac, SymError> {
        let mut out = Frac::whole(p);
        // A root's relation may bring back generators of the roots inside it.
        for _ in 0..32 {
            let Some((g, rule)) = self.rules.iter().find(|(g, r)| out.num.degree(**g) >= r.power) else {
                return Ok(out);
            };
            let parts = out.num.coefficients(*g);
            let most = (parts.len() as u32 - 1) / rule.power;
            let (up, down) = (&rule.value.num, &rule.value.den);
            let value = |times: u32| up.pow(times, &self.work)?.mul(&down.pow(most - times, &self.work)?, &self.work);
            let mut num = Poly::zero();
            for (k, c) in parts.iter().enumerate() {
                let (times, left) = (k as u32 / rule.power, k as u32 % rule.power);
                let kept = c.mul(&Poly::generator(*g, left), &self.work)?;
                num = num.add(&kept.mul(&value(times)?, &self.work)?);
            }
            out = Frac { num, den: out.den.mul(&down.pow(most, &self.work)?, &self.work)? };
        }
        Err(SymError::TooLarge)
    }
}

/// Generators are stored as built; reading one back applies the canonical rules.
fn canonical(g: &Expr) -> Expr {
    match g {
        Expr::Func(f, x) => func(*f, x),
        Expr::Pow(p) => pow(p[0].clone(), p[1].clone()),
        _ => g.clone(),
    }
}
