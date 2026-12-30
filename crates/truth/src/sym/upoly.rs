//! Polynomials in one variable over the rationals, and their factors.

use super::canon::{add, mul, powi};
use super::expr::{rat, Expr, Rational};
use super::special::{factor_integer, gcd, lcm};
use num_bigint::BigInt;
use num_traits::{One, Signed, ToPrimitive, Zero};

/// Polynomials past this degree are not worked on.
const MAX_DEGREE: usize = 64;
/// Candidate factors tried before a polynomial is taken to have none.
const MAX_CANDIDATES: usize = 20_000;

/// Coefficients from the constant term up, without leading zeros. Zero has none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UPoly(Vec<Rational>);

impl UPoly {
    pub(crate) fn new(mut c: Vec<Rational>) -> Self {
        while c.last().is_some_and(Zero::is_zero) {
            c.pop();
        }
        Self(c)
    }

    pub(crate) fn constant(c: Rational) -> Self {
        Self::new(vec![c])
    }

    /// Read a canonical expression that is a polynomial in `var` with rational coefficients.
    pub(crate) fn from_expr(e: &Expr, var: &str) -> Option<Self> {
        let out = match e {
            Expr::Num(r) => Self::constant(r.clone()),
            Expr::Var(v) if &**v == var => Self::new(vec![Rational::zero(), Rational::one()]),
            Expr::Add(v) => v.iter().try_fold(Self::new(vec![]), |acc, t| Some(acc.add(&Self::from_expr(t, var)?)))?,
            Expr::Mul(v) => {
                v.iter().try_fold(Self::constant(Rational::one()), |acc, t| acc.mul(&Self::from_expr(t, var)?))?
            }
            Expr::Pow(p) => Self::from_expr(&p[0], var)?.pow(p[1].as_integer()?.to_u32()?)?,
            _ => return None,
        };
        (out.0.len() <= MAX_DEGREE + 1).then_some(out)
    }

    pub(crate) fn to_expr(&self, x: &Expr) -> Expr {
        add(self.0.iter().enumerate().map(|(k, c)| mul([Expr::Num(c.clone()), powi(x, k as i64)])))
    }

    pub(crate) fn coefficient(&self, k: usize) -> Rational {
        self.0.get(k).cloned().unwrap_or_else(Rational::zero)
    }

    pub(crate) fn degree(&self) -> usize {
        self.0.len().saturating_sub(1)
    }

    pub(crate) fn is_zero(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn lead(&self) -> Rational {
        self.0.last().cloned().unwrap_or_else(Rational::zero)
    }

    pub(crate) fn add(&self, o: &Self) -> Self {
        Self::new((0..self.0.len().max(o.0.len())).map(|k| self.coefficient(k) + o.coefficient(k)).collect())
    }

    pub(crate) fn sub(&self, o: &Self) -> Self {
        self.add(&o.scale(&rat(-1, 1)))
    }

    pub(crate) fn scale(&self, c: &Rational) -> Self {
        Self::new(self.0.iter().map(|a| a * c).collect())
    }

    /// `self · x^by`.
    pub(crate) fn shifted(&self, by: usize) -> Self {
        Self::new(std::iter::repeat_n(Rational::zero(), by).chain(self.0.iter().cloned()).collect())
    }

    /// `None` past the degree limit.
    pub(crate) fn mul(&self, o: &Self) -> Option<Self> {
        if self.is_zero() || o.is_zero() {
            return Some(Self::new(vec![]));
        }
        if self.degree() + o.degree() > MAX_DEGREE {
            return None;
        }
        let mut out = vec![Rational::zero(); self.0.len() + o.0.len() - 1];
        for (i, a) in self.0.iter().enumerate() {
            for (j, b) in o.0.iter().enumerate() {
                out[i + j] += a * b;
            }
        }
        Some(Self::new(out))
    }

    pub(crate) fn pow(&self, n: u32) -> Option<Self> {
        if n as usize > MAX_DEGREE {
            return None;
        }
        (0..n).try_fold(Self::constant(Rational::one()), |acc, _| acc.mul(self))
    }

    /// Quotient and remainder; the divisor must not be zero.
    pub(crate) fn div_rem(&self, o: &Self) -> (Self, Self) {
        let mut rest = self.0.clone();
        let steps = (self.0.len() + 1).saturating_sub(o.0.len());
        let mut quotient = vec![Rational::zero(); steps];
        for k in (0..steps).rev() {
            let c = &rest[k + o.0.len() - 1] / o.lead();
            for (j, d) in o.0.iter().enumerate() {
                rest[k + j] -= &c * d;
            }
            quotient[k] = c;
        }
        (Self::new(quotient), Self::new(rest))
    }

    fn div_exact(&self, o: &Self) -> Option<Self> {
        let (q, r) = self.div_rem(o);
        r.is_zero().then_some(q)
    }

    fn monic(&self) -> Self {
        if self.is_zero() {
            self.clone()
        } else {
            self.scale(&self.lead().recip())
        }
    }

    fn gcd(&self, o: &Self) -> Self {
        let (mut a, mut b) = (self.monic(), o.monic());
        while !b.is_zero() {
            let r = a.div_rem(&b).1.monic();
            (a, b) = (b, r);
        }
        a
    }

    pub(crate) fn derivative(&self) -> Self {
        Self::new(self.0.iter().enumerate().skip(1).map(|(k, c)| c * rat(k as i64, 1)).collect())
    }

    pub(crate) fn eval(&self, x: &Rational) -> Rational {
        self.0.iter().rev().fold(Rational::zero(), |acc, c| acc * x + c)
    }

    /// Split into a number and a polynomial with coprime integer coefficients and positive lead.
    fn primitive(&self) -> (Rational, Self) {
        let content = self.0.iter().fold(Rational::zero(), |g, c| {
            Rational::new(gcd(g.numer(), c.numer()), lcm(g.denom(), c.denom()))
        });
        let content = if self.lead().is_negative() { -content } else { content };
        (content.clone(), self.scale(&content.recip()))
    }

    /// Exponents all divisible by the returned step, so `f(x) = h(x^step)`.
    pub(crate) fn step(&self) -> usize {
        let powers = self.0.iter().enumerate().filter(|(_, c)| !c.is_zero()).map(|(k, _)| BigInt::from(k));
        powers.fold(BigInt::zero(), |g, k| gcd(&g, &k)).to_usize().unwrap_or(1).max(1)
    }

    /// `h` with `f(x) = h(x^step)`.
    pub(crate) fn compressed(&self, step: usize) -> Self {
        Self::new(self.0.iter().step_by(step).cloned().collect())
    }

    /// A rational factor and the factors over the rationals with multiplicities. Linear and
    /// quadratic factors are always found while their coefficients stay moderate; a remaining
    /// factor of higher degree is returned whole.
    pub(crate) fn factor(&self) -> (Rational, Vec<(Self, u32)>) {
        if self.degree() == 0 {
            return (self.lead(), Vec::new());
        }
        let mut out = Vec::new();
        // Yun: split by multiplicity first.
        let f = self.monic();
        let slope = f.derivative();
        let shared = f.gcd(&slope);
        let mut b = f.div_rem(&shared).0;
        let mut d = slope.div_rem(&shared).0.sub(&b.derivative());
        let mut multiplicity = 1;
        while b.degree() > 0 {
            let part = b.gcd(&d);
            if part.degree() > 0 {
                out.extend(part.primitive().1.split().into_iter().map(|p| (p, multiplicity)));
            }
            b = b.div_rem(&part).0;
            d = d.div_rem(&part).0.sub(&b.derivative());
            multiplicity += 1;
        }
        // Whatever number the primitive factors do not account for.
        let lead = out.iter().fold(self.lead(), |acc, (p, k)| (0..*k).fold(acc, |acc, _| acc / p.lead()));
        (lead, out)
    }

    /// Factors of a square-free primitive polynomial.
    fn split(self) -> Vec<Self> {
        let (mut rest, mut out) = (self, Vec::new());
        while rest.degree() > 1 {
            match rest.linear_factor() {
                Some(f) => {
                    rest = rest.div_rem(&f).0.primitive().1;
                    out.push(f);
                }
                None => break,
            }
        }
        while rest.degree() > 3 {
            match rest.quadratic_factor() {
                Some(f) => {
                    rest = rest.div_rem(&f).0.primitive().1;
                    out.push(f);
                }
                None => break,
            }
        }
        if rest.degree() > 0 {
            out.push(rest);
        }
        out
    }

    fn linear_factor(&self) -> Option<Self> {
        if self.0[0].is_zero() {
            return Some(Self::new(vec![Rational::zero(), Rational::one()]));
        }
        let (tops, bottoms) = (divisors(self.0[0].numer())?, divisors(self.lead().numer())?);
        for q in &bottoms {
            for p in &tops {
                for p in [p.clone(), -p] {
                    if self.eval(&Rational::new(p.clone(), q.clone())).is_zero() {
                        return Some(Self::new(vec![Rational::from_integer(-p), Rational::from_integer(q.clone())]));
                    }
                }
            }
        }
        None
    }

    /// Kronecker: a factor's values at 0, 1 and -1 divide the polynomial's.
    fn quadratic_factor(&self) -> Option<Self> {
        let values = [0, 1, -1].map(|x| divisors(self.eval(&rat(x, 1)).numer()));
        let [Some(zero), Some(one), Some(minus)] = values else { return None };
        if zero.len() * one.len() * minus.len() * 4 > MAX_CANDIDATES {
            return None;
        }
        let signed = |v: &[BigInt]| v.iter().flat_map(|d| [d.clone(), -d]).collect::<Vec<_>>();
        let (one, minus) = (signed(&one), signed(&minus));
        for c in &zero {
            for p in &one {
                for m in &minus {
                    let c = Rational::from_integer(c.clone());
                    let a = Rational::new(p + m, 2.into()) - &c;
                    let b = Rational::new(p - m, 2.into());
                    if a.is_zero() || !a.is_integer() || !b.is_integer() {
                        continue;
                    }
                    let candidate = Self::new(vec![c, b, a]);
                    if self.div_exact(&candidate).is_some() {
                        return Some(candidate.primitive().1);
                    }
                }
            }
        }
        None
    }
}

/// Positive divisors, or `None` for zero and for numbers with too many.
fn divisors(n: &BigInt) -> Option<Vec<BigInt>> {
    if n.is_zero() {
        return None;
    }
    let mut out = vec![BigInt::one()];
    for (p, k) in factor_integer(n) {
        let before = out.clone();
        let mut power = BigInt::one();
        for _ in 0..k {
            power *= &p;
            out.extend(before.iter().map(|d| d * &power));
        }
        if out.len() > 500 {
            return None;
        }
    }
    Some(out)
}
