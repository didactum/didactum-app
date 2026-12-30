//! The immutable expression tree and its structural queries.

use super::ball::BallError;
use num_bigint::BigInt;
use num_rational::BigRational;
use num_traits::{One, Signed, Zero};
use std::collections::BTreeSet;
use std::sync::Arc;
use thiserror::Error;

/// An exact fraction of arbitrary-precision integers.
pub type Rational = BigRational;

/// Expressions past this many nodes are refused rather than worked on.
pub(crate) const MAX_NODES: usize = 20_000;

#[derive(Debug, Error, Clone, PartialEq)]
pub enum SymError {
    #[error("cannot read the expression at character {at}: {message}")]
    Parse { at: usize, message: String },
    #[error("`{0}` is not a variable name")]
    Variable(String),
    #[error("no value was given for `{0}`")]
    Unbound(String),
    #[error("the expression is too large to work with exactly")]
    TooLarge,
    #[error("the value is not a real number")]
    NotReal,
    #[error(transparent)]
    Ball(#[from] BallError),
    #[error("no closed form was found for the integral of {0}")]
    NoClosedForm(String),
    #[error("no exact solution was found for {0} = 0")]
    Unsolved(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Constant {
    Pi,
    E,
    I,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Func {
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Exp,
    Ln,
    Sqrt,
    Abs,
}

impl Func {
    pub fn name(self) -> &'static str {
        match self {
            Self::Sin => "sin",
            Self::Cos => "cos",
            Self::Tan => "tan",
            Self::Asin => "asin",
            Self::Acos => "acos",
            Self::Atan => "atan",
            Self::Exp => "exp",
            Self::Ln => "ln",
            Self::Sqrt => "sqrt",
            Self::Abs => "abs",
        }
    }
}

/// A symbolic expression. Subtrees are shared, so clones are cheap.
///
/// The parser keeps the shape that was written; [`super::simplify`] puts a tree in canonical form,
/// where negation, roots and exponentials are products and powers and every sum and product is
/// sorted. The derived order is that canonical order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Expr {
    Num(Rational),
    Const(Constant),
    Var(Arc<str>),
    Add(Arc<Vec<Expr>>),
    Mul(Arc<Vec<Expr>>),
    Pow(Arc<[Expr; 2]>),
    Neg(Arc<Expr>),
    Func(Func, Arc<Expr>),
}

/// The fraction `n/d` as a rational.
pub(crate) fn rat(n: i64, d: i64) -> Rational {
    Rational::new(BigInt::from(n), BigInt::from(d))
}

pub(crate) fn is_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_')
        && !matches!(name, "e" | "E" | "i" | "I" | "pi" | "Pi" | "PI")
}

pub(crate) fn check_var(name: &str) -> Result<(), SymError> {
    is_var_name(name).then_some(()).ok_or_else(|| SymError::Variable(name.to_string()))
}

/// Constructors that keep exactly the shape they are given.
impl Expr {
    pub const PI: Self = Self::Const(Constant::Pi);
    pub const E: Self = Self::Const(Constant::E);
    pub const I: Self = Self::Const(Constant::I);

    pub fn int(n: i64) -> Self {
        Self::Num(rat(n, 1))
    }

    /// `n/d`; `None` when `d` is zero.
    pub fn ratio(n: i64, d: i64) -> Option<Self> {
        (d != 0).then(|| Self::Num(rat(n, d)))
    }

    pub fn var(name: &str) -> Self {
        Self::Var(Arc::from(name))
    }

    pub fn sum(terms: Vec<Self>) -> Self {
        Self::Add(Arc::new(terms))
    }

    pub fn product(factors: Vec<Self>) -> Self {
        Self::Mul(Arc::new(factors))
    }

    pub fn power(base: Self, exponent: Self) -> Self {
        Self::Pow(Arc::new([base, exponent]))
    }

    pub fn negated(inner: Self) -> Self {
        Self::Neg(Arc::new(inner))
    }

    pub fn quotient(num: Self, den: Self) -> Self {
        Self::product(vec![num, Self::power(den, Self::int(-1))])
    }

    pub fn apply(f: Func, arg: Self) -> Self {
        Self::Func(f, Arc::new(arg))
    }
}

impl Expr {
    pub fn as_num(&self) -> Option<&Rational> {
        match self {
            Self::Num(r) => Some(r),
            _ => None,
        }
    }

    pub(crate) fn as_integer(&self) -> Option<&BigInt> {
        self.as_num().filter(|r| r.is_integer()).map(Rational::numer)
    }

    pub fn is_zero(&self) -> bool {
        self.as_num().is_some_and(Zero::is_zero)
    }

    pub fn is_one(&self) -> bool {
        self.as_num().is_some_and(One::is_one)
    }

    pub(crate) fn is_negative_num(&self) -> bool {
        self.as_num().is_some_and(Signed::is_negative)
    }

    pub fn children(&self) -> &[Self] {
        match self {
            Self::Num(_) | Self::Const(_) | Self::Var(_) => &[],
            Self::Add(v) | Self::Mul(v) => v,
            Self::Pow(p) => &p[..],
            Self::Neg(x) | Self::Func(_, x) => std::slice::from_ref(&**x),
        }
    }

    /// True when some node of the tree satisfies `test`.
    pub(crate) fn any(&self, test: &dyn Fn(&Self) -> bool) -> bool {
        test(self) || self.children().iter().any(|c| c.any(test))
    }

    pub fn contains_var(&self, name: &str) -> bool {
        self.any(&|e| matches!(e, Self::Var(v) if &**v == name))
    }

    /// Variables are real, so an expression is complex only through `i`.
    pub(crate) fn has_i(&self) -> bool {
        self.any(&|e| *e == Self::I)
    }

    pub fn variables(&self) -> BTreeSet<Arc<str>> {
        fn walk(e: &Expr, out: &mut BTreeSet<Arc<str>>) {
            if let Expr::Var(v) = e {
                out.insert(v.clone());
            }
            e.children().iter().for_each(|c| walk(c, out));
        }
        let mut out = BTreeSet::new();
        walk(self, &mut out);
        out
    }

    pub fn node_count(&self) -> usize {
        1 + self.children().iter().map(Self::node_count).sum::<usize>()
    }

    /// The same node over new children, produced in order by `f`.
    pub(crate) fn map(&self, f: &mut dyn FnMut(&Self) -> Self) -> Self {
        match self {
            Self::Num(_) | Self::Const(_) | Self::Var(_) => self.clone(),
            Self::Add(v) => Self::sum(v.iter().map(f).collect()),
            Self::Mul(v) => Self::product(v.iter().map(f).collect()),
            Self::Pow(p) => {
                let base = f(&p[0]);
                Self::power(base, f(&p[1]))
            }
            Self::Neg(x) => Self::negated(f(x)),
            Self::Func(g, x) => Self::apply(*g, f(x)),
        }
    }

    /// Every occurrence of the variable replaced, leaving the rest of the tree as it is.
    #[must_use]
    pub fn substitute(&self, var: &str, value: &Self) -> Self {
        match self {
            Self::Var(v) if &**v == var => value.clone(),
            _ => self.map(&mut |c| c.substitute(var, value)),
        }
    }
}
