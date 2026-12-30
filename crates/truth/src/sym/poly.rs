//! Multivariate polynomials with rational coefficients, over numbered generators.

use super::expr::{Rational, SymError};
use num_traits::{One, Zero};
use std::cell::Cell;
use std::collections::BTreeMap;

/// Exponents by generator, without trailing zeros, so the derived order is lexicographic.
pub(crate) type Monomial = Vec<u32>;

/// Products past this many terms are refused.
const MAX_TERMS: usize = 4_000;
/// Greatest common divisors are only worth their cost on small polynomials.
const MAX_GCD_TERMS: usize = 120;
const GCD_WORK: u64 = 8_000;

/// Coefficient products still allowed. Bounding the total keeps every call short, however the
/// degrees, terms and digits multiply up.
pub(crate) struct Work(Cell<u64>);

impl Work {
    pub(crate) fn new(products: u64) -> Self {
        Self(Cell::new(products))
    }

    fn spend(&self, products: u64) -> Result<(), SymError> {
        self.0.set(self.0.get().checked_sub(products).ok_or(SymError::TooLarge)?);
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Poly(BTreeMap<Monomial, Rational>);

fn join(a: &Monomial, b: &Monomial) -> Monomial {
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    long.iter().enumerate().map(|(i, e)| e + short.get(i).copied().unwrap_or(0)).collect()
}

fn trimmed(mut m: Monomial) -> Monomial {
    while m.last() == Some(&0) {
        m.pop();
    }
    m
}

/// `a/b` when every exponent stays nonnegative.
fn quotient(a: &Monomial, b: &Monomial) -> Option<Monomial> {
    if b.len() > a.len() {
        return None;
    }
    let out: Option<Monomial> =
        a.iter().enumerate().map(|(i, e)| e.checked_sub(b.get(i).copied().unwrap_or(0))).collect();
    out.map(trimmed)
}

impl Poly {
    pub(crate) fn zero() -> Self {
        Self(BTreeMap::new())
    }

    pub(crate) fn constant(c: Rational) -> Self {
        Self::term(Vec::new(), c)
    }

    pub(crate) fn one() -> Self {
        Self::constant(Rational::one())
    }

    pub(crate) fn generator(index: usize, power: u32) -> Self {
        let mut m = vec![0; index + 1];
        m[index] = power;
        Self::term(trimmed(m), Rational::one())
    }

    fn term(m: Monomial, c: Rational) -> Self {
        let mut out = Self::zero();
        out.add_term(m, c);
        out
    }

    fn add_term(&mut self, m: Monomial, c: Rational) {
        use std::collections::btree_map::Entry;
        match self.0.entry(m) {
            Entry::Vacant(v) => {
                if !c.is_zero() {
                    v.insert(c);
                }
            }
            Entry::Occupied(mut o) => {
                *o.get_mut() += c;
                if o.get().is_zero() {
                    o.remove();
                }
            }
        }
    }

    pub(crate) fn terms(&self) -> impl Iterator<Item = (&Monomial, &Rational)> {
        self.0.iter()
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn is_zero(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn as_constant(&self) -> Option<Rational> {
        match self.0.len() {
            0 => Some(Rational::zero()),
            1 => self.0.get(&Vec::new()).cloned(),
            _ => None,
        }
    }

    fn leading(&self) -> Option<(&Monomial, &Rational)> {
        self.0.last_key_value()
    }

    pub(crate) fn leading_coefficient(&self) -> Rational {
        self.leading().map_or_else(Rational::zero, |(_, c)| c.clone())
    }

    pub(crate) fn add(&self, o: &Self) -> Self {
        let mut out = self.clone();
        for (m, c) in &o.0 {
            out.add_term(m.clone(), c.clone());
        }
        out
    }

    pub(crate) fn scale(&self, c: &Rational) -> Self {
        if c.is_zero() {
            return Self::zero();
        }
        Self(self.0.iter().map(|(m, k)| (m.clone(), k * c)).collect())
    }

    pub(crate) fn sub(&self, o: &Self) -> Self {
        self.add(&o.scale(&-Rational::one()))
    }

    /// Products it takes to multiply by one coefficient of this polynomial, longer numbers costing more.
    fn weight(&self) -> u64 {
        self.0.values().map(|c| 1 + (c.numer().bits() + c.denom().bits()) / 128).sum()
    }

    pub(crate) fn mul(&self, o: &Self, work: &Work) -> Result<Self, SymError> {
        work.spend(self.weight().saturating_mul(o.weight()))?;
        let mut out = Self::zero();
        for (m, c) in &self.0 {
            for (n, d) in &o.0 {
                out.add_term(join(m, n), c * d);
            }
        }
        if out.len() > MAX_TERMS {
            return Err(SymError::TooLarge);
        }
        Ok(out)
    }

    pub(crate) fn pow(&self, n: u32, work: &Work) -> Result<Self, SymError> {
        (0..n).try_fold(Self::one(), |acc, _| acc.mul(self, work))
    }

    /// Highest power of generator `g`.
    pub(crate) fn degree(&self, g: usize) -> u32 {
        self.0.keys().map(|m| m.get(g).copied().unwrap_or(0)).max().unwrap_or(0)
    }

    pub(crate) fn uses(&self, g: usize) -> bool {
        self.degree(g) > 0
    }

    /// Coefficients as a polynomial in generator `g`, lowest power first.
    pub(crate) fn coefficients(&self, g: usize) -> Vec<Self> {
        let mut out = vec![Self::zero(); self.degree(g) as usize + 1];
        for (m, c) in &self.0 {
            let mut m = m.clone();
            let power = m.get_mut(g).map_or(0, std::mem::take);
            out[power as usize].add_term(trimmed(m), c.clone());
        }
        out
    }

    fn from_coefficients(parts: &[Self], g: usize, work: &Work) -> Result<Self, SymError> {
        let mut out = Self::zero();
        for (power, c) in parts.iter().enumerate() {
            out = out.add(&c.mul(&Self::generator(g, power as u32), work)?);
        }
        Ok(out)
    }

    /// `self / o` when the division leaves no remainder.
    pub(crate) fn div_exact(&self, o: &Self) -> Option<Self> {
        let (lead, by) = o.leading()?;
        let (mut rest, mut out) = (self.clone(), Self::zero());
        while let Some((m, c)) = rest.leading() {
            let (step, k) = (quotient(m, lead)?, c / by);
            for (n, d) in &o.0 {
                rest.add_term(join(&step, n), -(&k * d));
            }
            out.add_term(step, k);
            if out.len() > MAX_TERMS {
                return None;
            }
        }
        Some(out)
    }

    /// Greatest common divisor, up to a rational factor; 1 when finding it would cost too much.
    pub(crate) fn gcd(&self, o: &Self) -> Self {
        if self.len() > MAX_GCD_TERMS || o.len() > MAX_GCD_TERMS {
            return Self::one();
        }
        self.gcd_in(o, 0, &Work::new(GCD_WORK)).unwrap_or_else(|_| Self::one())
    }

    /// Euclid's algorithm in generator `g` over polynomials in the later ones.
    fn gcd_in(&self, o: &Self, g: usize, work: &Work) -> Result<Self, SymError> {
        if self.is_zero() {
            return Ok(o.clone());
        }
        if o.is_zero() {
            return Ok(self.clone());
        }
        if self.as_constant().is_some() || o.as_constant().is_some() {
            return Ok(Self::one());
        }
        let content = |p: &Self| -> Result<Self, SymError> {
            p.coefficients(g).iter().try_fold(Self::zero(), |acc, c| acc.gcd_in(c, g + 1, work))
        };
        let strip = |p: &Self, c: &Self| {
            work.spend(p.weight().saturating_mul(c.weight()))?;
            p.div_exact(c).ok_or(SymError::TooLarge)
        };
        let (ca, cb) = (content(self)?, content(o)?);
        let shared = ca.gcd_in(&cb, g + 1, work)?;
        let (mut a, mut b) = (strip(self, &ca)?, strip(o, &cb)?);
        if a.degree(g) < b.degree(g) {
            std::mem::swap(&mut a, &mut b);
        }
        while b.uses(g) {
            let r = a.pseudo_remainder(&b, g, work)?;
            if r.is_zero() {
                return b.mul(&shared, work);
            }
            if r.len() > MAX_TERMS / 4 {
                return Err(SymError::TooLarge);
            }
            let c = content(&r)?;
            let monic = c.scale(&strip(&r, &c)?.leading_coefficient());
            (a, b) = (b, strip(&r, &monic)?);
        }
        Ok(shared)
    }

    fn pseudo_remainder(&self, o: &Self, g: usize, work: &Work) -> Result<Self, SymError> {
        let divisor = o.coefficients(g);
        let lead = &divisor[divisor.len() - 1];
        let mut rest = self.coefficients(g);
        while rest.len() >= divisor.len() {
            let top = rest.pop().unwrap_or_else(Self::zero);
            let shift = rest.len() + 1 - divisor.len();
            for c in &mut rest {
                *c = c.mul(lead, work)?;
            }
            for (k, d) in divisor[..divisor.len() - 1].iter().enumerate() {
                rest[shift + k] = rest[shift + k].sub(&top.mul(d, work)?);
            }
            while rest.last().is_some_and(Self::is_zero) {
                rest.pop();
            }
        }
        Self::from_coefficients(&rest, g, work)
    }
}
