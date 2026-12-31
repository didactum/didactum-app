//! Plain text that [`super::parse_expr`] reads back, and LaTeX.

use super::canon::degree;
use super::expr::{Constant, Expr, Func, Rational};
use super::simplify::simplify;
use num_traits::{One, Signed};
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt;

/// How tightly a piece of text holds together.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Bind {
    Sum,
    Product,
    Power,
    Atom,
}

struct Text {
    text: String,
    bind: Bind,
}

fn atom(text: impl Into<String>) -> Text {
    Text { text: text.into(), bind: Bind::Atom }
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&Style { latex: false }.write(self).text)
    }
}

impl Expr {
    /// The [`simplify`]d expression as text, the same whatever order the operands of a sum or
    /// product were written in: `1 + x` and `x + 1` both read `x + 1`. Expressions that read the
    /// same are equal; whether two that read differently are is [`super::equivalent`]'s to decide.
    pub fn to_canonical_string(&self) -> String {
        simplify(self).to_string()
    }

    pub fn to_latex(&self) -> String {
        Style { latex: true }.write(self).text
    }
}

/// Split a leading minus off, so sums read `a - b`.
fn split_sign(e: &Expr) -> (bool, Expr) {
    match e {
        Expr::Num(r) if r.is_negative() => (true, Expr::Num(-r)),
        Expr::Neg(x) => (true, (**x).clone()),
        Expr::Mul(v) => match v.first() {
            Some(Expr::Num(r)) if r.is_negative() => {
                let mut rest = v[1..].to_vec();
                if !(-r).is_one() || rest.is_empty() {
                    rest.insert(0, Expr::Num(-r));
                }
                (true, if rest.len() == 1 { rest.remove(0) } else { Expr::product(rest) })
            }
            _ => (false, e.clone()),
        },
        _ => (false, e.clone()),
    }
}

struct Style {
    latex: bool,
}

impl Style {
    fn wrap(&self, t: Text, least: Bind) -> String {
        match (t.bind >= least, self.latex) {
            (true, _) => t.text,
            (false, true) => format!("\\left({}\\right)", t.text),
            (false, false) => format!("({})", t.text),
        }
    }

    fn write(&self, e: &Expr) -> Text {
        match e {
            Expr::Num(_) | Expr::Neg(_) if split_sign(e).0 => {
                let inner = self.wrap(self.write(&split_sign(e).1), Bind::Product);
                Text { text: format!("-{inner}"), bind: Bind::Sum }
            }
            Expr::Num(r) if r.is_integer() => atom(r.numer().to_string()),
            Expr::Num(r) => self.fraction(r.numer().to_string(), Bind::Atom, r.denom().to_string(), Bind::Atom),
            Expr::Const(c) => atom(match (c, self.latex) {
                (Constant::Pi, true) => "\\pi",
                (Constant::Pi, false) => "pi",
                (Constant::E, _) => "e",
                (Constant::I, _) => "i",
            }),
            Expr::Var(v) => atom(self.variable(v)),
            Expr::Add(v) => self.sum(v),
            Expr::Mul(_) => match split_sign(e) {
                (true, rest) => {
                    let inner = self.wrap(self.write(&rest), Bind::Product);
                    Text { text: format!("-{inner}"), bind: Bind::Sum }
                }
                (false, _) => self.product(e),
            },
            Expr::Pow(p) => self.power(&p[0], &p[1]),
            Expr::Neg(x) => self.write(x),
            Expr::Func(f, x) => self.call(*f, x),
        }
    }

    fn variable(&self, name: &str) -> String {
        const GREEK: [&str; 12] = [
            "alpha", "beta", "gamma", "delta", "epsilon", "theta", "lambda", "mu", "rho", "sigma", "phi", "omega",
        ];
        match name.split_once('_') {
            _ if !self.latex => name.to_string(),
            Some((head, index)) if !head.is_empty() => format!("{}_{{{index}}}", self.variable(head)),
            _ if GREEK.contains(&name) => format!("\\{name}"),
            _ if name.chars().count() > 1 => format!("\\mathrm{{{name}}}"),
            _ => name.to_string(),
        }
    }

    fn fraction(&self, num: String, num_bind: Bind, den: String, den_bind: Bind) -> Text {
        if self.latex {
            return Text { text: format!("\\frac{{{num}}}{{{den}}}"), bind: Bind::Product };
        }
        let num = self.wrap(Text { text: num, bind: num_bind }, Bind::Product);
        let den = self.wrap(Text { text: den, bind: den_bind }, Bind::Power);
        Text { text: format!("{num}/{den}"), bind: Bind::Product }
    }

    fn sum(&self, terms: &[Expr]) -> Text {
        // Polynomials print from the top power down.
        let mut terms: Vec<&Expr> = terms.iter().collect();
        terms.sort_by_cached_key(|t| Reverse(degree(t)));
        // `1 - x` reads better than `-x + 1`, but a complex number keeps its real part first.
        if let [first, second] = terms.as_slice() {
            if split_sign(first).0 && !split_sign(second).0 && !second.has_i() {
                terms.swap(0, 1);
            }
        }
        let mut text = String::new();
        for (k, term) in terms.into_iter().enumerate() {
            let (negative, rest) = split_sign(term);
            text.push_str(match (k, negative) {
                (0, false) => "",
                (0, true) => "-",
                (_, false) => " + ",
                (_, true) => " - ",
            });
            text.push_str(&self.wrap(self.write(&rest), Bind::Product));
        }
        if text.is_empty() {
            text.push('0');
        }
        Text { text, bind: Bind::Sum }
    }

    /// Factors with a negative numeric exponent go under the bar, and roots of numbers are joined.
    fn product(&self, e: &Expr) -> Text {
        let mut above: Vec<Expr> = Vec::new();
        let mut below: Vec<Expr> = Vec::new();
        let mut roots: BTreeMap<Expr, Rational> = BTreeMap::new();
        for factor in e.children() {
            match factor {
                Expr::Num(r) if !r.is_integer() && !r.is_negative() => {
                    if !r.numer().is_one() {
                        above.push(Expr::Num(Rational::from_integer(r.numer().clone())));
                    }
                    below.push(Expr::Num(Rational::from_integer(r.denom().clone())));
                }
                Expr::Pow(p) => match (&p[0], &p[1]) {
                    (Expr::Num(b), x) if b.is_positive() && !x.is_negative_num() => {
                        *roots.entry(x.clone()).or_insert_with(Rational::one) *= b;
                    }
                    (b, Expr::Num(n)) if n.is_negative() => {
                        let n = -n;
                        below.push(if n.is_one() { b.clone() } else { Expr::power(b.clone(), Expr::Num(n)) });
                    }
                    _ => above.push(factor.clone()),
                },
                _ => above.push(factor.clone()),
            }
        }
        let numbers = above.iter().take_while(|f| f.as_num().is_some()).count();
        for (exponent, base) in roots {
            above.insert(numbers, Expr::power(Expr::Num(base), exponent));
        }
        let num = self.factors(&above);
        if below.is_empty() {
            return num;
        }
        let den = self.factors(&below);
        self.fraction(num.text, num.bind, den.text, den.bind)
    }

    fn factors(&self, factors: &[Expr]) -> Text {
        match factors {
            [] => return atom("1"),
            [one] => return self.write(one),
            _ => {}
        }
        let mut text = String::new();
        for (k, factor) in factors.iter().enumerate() {
            let written = self.write(factor);
            let fraction_inside = written.bind == Bind::Product;
            let piece = self.wrap(written, if fraction_inside { Bind::Power } else { Bind::Product });
            if k > 0 {
                let digit = piece.starts_with(|c: char| c.is_ascii_digit());
                text.push_str(match (self.latex, digit) {
                    (true, true) => " \\cdot ",
                    (true, false) => " ",
                    (false, _) => "*",
                });
            }
            text.push_str(&piece);
        }
        Text { text, bind: Bind::Product }
    }

    fn power(&self, base: &Expr, exponent: &Expr) -> Text {
        if *base == Expr::E && *exponent != Expr::int(1) {
            return self.call(Func::Exp, exponent);
        }
        if let Some(n) = exponent.as_num() {
            if n.is_negative() {
                let n = -n;
                let den = if n.is_one() { self.write(base) } else { self.power(base, &Expr::Num(n)) };
                return self.fraction("1".into(), Bind::Atom, den.text, den.bind);
            }
            if *n == Rational::new(1.into(), 2.into()) {
                return self.call(Func::Sqrt, base);
            }
        }
        let base = self.wrap(self.write(base), Bind::Atom);
        let exponent = self.write(exponent);
        let text = if self.latex {
            format!("{base}^{{{}}}", exponent.text)
        } else {
            format!("{base}^{}", self.wrap(exponent, Bind::Power))
        };
        Text { text, bind: Bind::Power }
    }

    fn call(&self, f: Func, x: &Expr) -> Text {
        let inner = self.write(x).text;
        if !self.latex {
            return atom(format!("{}({inner})", f.name()));
        }
        atom(match f {
            Func::Sqrt => format!("\\sqrt{{{inner}}}"),
            Func::Abs => format!("\\left|{inner}\\right|"),
            Func::Exp => return Text { text: format!("e^{{{inner}}}"), bind: Bind::Power },
            Func::Asin | Func::Acos | Func::Atan => format!("\\arc{}\\left({inner}\\right)", &f.name()[1..]),
            _ => format!("\\{}\\left({inner}\\right)", f.name()),
        })
    }
}
