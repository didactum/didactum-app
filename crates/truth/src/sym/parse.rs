//! Recursive-descent parser for textbook and LaTeX notation.
//!
//! Powers associate to the right and bind tighter than a leading minus, so `-x^2` is `-(x^2)`.
//! Implicit multiplication has the precedence of `*`: `1/2x` is `(1/2)·x`. A run of letters is one
//! name, `log` is the natural logarithm, and `sin^-1` is the inverse sine.

use super::expr::{Expr, Func, Rational, SymError};
use super::names::{word, Applied, Word};
use num_bigint::BigInt;
use num_traits::One;

const MAX_LEN: usize = 4096;
const MAX_DEPTH: usize = 64;

/// Read one expression, keeping the shape that was written.
pub fn parse_expr(source: &str) -> Result<Expr, SymError> {
    let mut p = Parser::new(source)?;
    let e = p.sum()?;
    p.finish()?;
    Ok(e)
}

/// Read `lhs = rhs`.
pub fn parse_equation(source: &str) -> Result<(Expr, Expr), SymError> {
    let mut p = Parser::new(source)?;
    let lhs = p.sum()?;
    if !p.eat('=') {
        return Err(p.error("expected `=`"));
    }
    let rhs = p.sum()?;
    p.finish()?;
    Ok((lhs, rhs))
}

struct Parser {
    chars: Vec<char>,
    at: usize,
    depth: usize,
    /// Open `|`: inside one, the next bar closes it instead of starting a factor.
    bars: usize,
}

impl Parser {
    fn new(source: &str) -> Result<Self, SymError> {
        if source.len() > MAX_LEN {
            return Err(SymError::TooLarge);
        }
        // LaTeX says which way its bars face, so they can nest.
        let source = source.replace("\\left|", "⟨").replace("\\right|", "⟩");
        let mut chars = Vec::with_capacity(source.len());
        for c in source.chars() {
            match c {
                '−' | '–' | '—' => chars.push('-'),
                '×' | '·' | '⋅' | '∗' => chars.push('*'),
                '÷' => chars.push('/'),
                '²' => chars.extend(['^', '2']),
                '³' => chars.extend(['^', '3']),
                '⁴' => chars.extend(['^', '4']),
                '√' => chars.extend("\\sqrt ".chars()),
                'π' => chars.extend("\\pi ".chars()),
                'τ' => chars.extend("\\tau ".chars()),
                '$' => {}
                c => chars.push(c),
            }
        }
        Ok(Self { chars, at: 0, depth: 0, bars: 0 })
    }

    fn error(&self, message: &str) -> SymError {
        SymError::Parse { at: self.at + 1, message: message.to_string() }
    }

    fn starts(&self, text: &str) -> bool {
        text.chars().enumerate().all(|(k, c)| self.chars.get(self.at + k) == Some(&c))
    }

    /// Skip spaces and the LaTeX marks that only affect layout.
    fn skip(&mut self) {
        loop {
            match self.chars.get(self.at) {
                Some(c) if c.is_whitespace() => self.at += 1,
                Some('\\') if matches!(self.chars.get(self.at + 1), Some(',' | ';' | ':' | '!' | ' ')) => self.at += 2,
                Some('\\') => {
                    let mark = ["\\left", "\\right", "\\displaystyle", "\\quad"].into_iter().find(|m| {
                        self.starts(m) && !self.chars.get(self.at + m.len()).is_some_and(|c| c.is_alphabetic())
                    });
                    match mark {
                        Some(m) => self.at += m.len(),
                        None => return,
                    }
                }
                _ => return,
            }
        }
    }

    fn peek(&mut self) -> Option<char> {
        self.skip();
        self.chars.get(self.at).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        let found = self.peek() == Some(c);
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, c: char) -> Result<(), SymError> {
        if self.eat(c) {
            Ok(())
        } else {
            Err(self.error(&format!("expected `{c}`")))
        }
    }

    fn finish(&mut self) -> Result<(), SymError> {
        match self.peek() {
            None => Ok(()),
            Some(c) => Err(self.error(&format!("unexpected `{c}`"))),
        }
    }

    /// Run `f` one level deeper, refusing input that would exhaust the stack.
    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, SymError>) -> Result<T, SymError> {
        if self.depth == MAX_DEPTH {
            return Err(self.error("nested too deeply"));
        }
        self.depth += 1;
        let out = f(self);
        self.depth -= 1;
        out
    }

    fn sum(&mut self) -> Result<Expr, SymError> {
        let mut terms = vec![self.product()?];
        loop {
            if self.eat('+') {
                terms.push(self.product()?);
            } else if self.eat('-') {
                terms.push(Expr::negated(self.product()?));
            } else {
                return Ok(one_or(terms, Expr::sum));
            }
        }
    }

    fn product(&mut self) -> Result<Expr, SymError> {
        let mut factors = vec![self.signed()?];
        loop {
            if self.eat('*') || self.eat_command("cdot") || self.eat_command("times") {
                factors.push(self.signed()?);
            } else if self.eat('/') || self.eat_command("div") {
                let divisor = self.signed()?;
                factors.push(Expr::power(divisor, Expr::int(-1)));
            } else if self.starts_factor() {
                if self.peek().is_some_and(|c| c.is_ascii_digit()) && matches!(factors.last(), Some(Expr::Num(_))) {
                    return Err(self.error("two numbers side by side"));
                }
                factors.push(self.power()?);
            } else {
                return Ok(one_or(factors, Expr::product));
            }
        }
    }

    /// Whether the next token can begin a factor, which makes the multiplication implicit.
    fn starts_factor(&mut self) -> bool {
        match self.peek() {
            Some('\\') => !["cdot", "times", "div"].iter().any(|c| self.starts(&format!("\\{c}"))),
            Some('|') => self.bars == 0,
            Some(c) => c.is_alphanumeric() || matches!(c, '(' | '{' | '[' | '⟨' | '.' | '_'),
            None => false,
        }
    }

    fn signed(&mut self) -> Result<Expr, SymError> {
        if self.eat('-') {
            Ok(Expr::negated(self.nested(Self::signed)?))
        } else if self.eat('+') {
            self.nested(Self::signed)
        } else {
            self.power()
        }
    }

    fn power(&mut self) -> Result<Expr, SymError> {
        let base = self.nested(Self::atom)?;
        self.raised(base)
    }

    fn raised(&mut self, base: Expr) -> Result<Expr, SymError> {
        if self.eat('^') || (self.starts("**") && { self.at += 2; true }) {
            let exponent = self.nested(Self::signed)?;
            return Ok(Expr::power(base, exponent));
        }
        Ok(base)
    }

    fn atom(&mut self) -> Result<Expr, SymError> {
        match self.peek() {
            Some('(') => self.group('(', ')'),
            Some('{') => self.group('{', '}'),
            Some('[') => self.group('[', ']'),
            Some('⟨') => Ok(Expr::apply(Func::Abs, self.group('⟨', '⟩')?)),
            Some('|') => {
                self.bars += 1;
                let inner = self.group('|', '|')?;
                self.bars -= 1;
                Ok(Expr::apply(Func::Abs, inner))
            }
            Some(c) if c.is_ascii_digit() || c == '.' => self.number(),
            Some('\\') => {
                self.at += 1;
                let name = self.letters(char::is_alphabetic);
                match name.as_str() {
                    "frac" | "dfrac" | "tfrac" => {
                        let num = self.group('{', '}')?;
                        let den = self.group('{', '}')?;
                        Ok(Expr::quotient(num, den))
                    }
                    "" => Err(self.error("unknown LaTeX command")),
                    _ => self.named(&name),
                }
            }
            Some(c) if c.is_alphabetic() || c == '_' => {
                let mut name = self.letters(|c| c.is_alphanumeric() || c == '_');
                // `log_2` names a base, and the index in `x_{12}` is read with its braces.
                let keep = match name.as_str() {
                    n if n.starts_with("log_") => 3,
                    n if n.ends_with('_') && self.starts("{") => n.len() - 1,
                    n => n.len(),
                };
                self.at -= name[keep..].chars().count();
                name.truncate(keep);
                self.named(&name)
            }
            Some(c) => Err(self.error(&format!("unexpected `{c}`"))),
            None => Err(self.error("the expression ends too early")),
        }
    }

    fn group(&mut self, open: char, close: char) -> Result<Expr, SymError> {
        self.expect(open)?;
        let inner = self.nested(Self::sum)?;
        self.expect(close)?;
        Ok(inner)
    }

    fn letters(&mut self, keep: impl Fn(char) -> bool) -> String {
        let start = self.at;
        while self.chars.get(self.at).is_some_and(|&c| keep(c)) {
            self.at += 1;
        }
        self.chars[start..self.at].iter().collect()
    }

    fn eat_command(&mut self, name: &str) -> bool {
        self.skip();
        let found = self.starts(&format!("\\{name}"));
        if found {
            self.at += name.len() + 1;
        }
        found
    }

    fn number(&mut self) -> Result<Expr, SymError> {
        let mut digits = self.letters(|c| c.is_ascii_digit());
        let mut scale: i64 = 0;
        if self.chars.get(self.at) == Some(&'.') {
            self.at += 1;
            let fraction = self.letters(|c| c.is_ascii_digit());
            scale = -(fraction.len() as i64);
            digits.push_str(&fraction);
            if self.chars.get(self.at) == Some(&'.') {
                return Err(self.error("a number has one decimal point"));
            }
        }
        let digits: BigInt = digits.parse().map_err(|_| self.error("expected digits"))?;
        // `2e3` is a number, but `2e` and `2e^3` use Euler's number.
        let sign = usize::from(matches!(self.chars.get(self.at + 1), Some('+' | '-')));
        if matches!(self.chars.get(self.at), Some('e' | 'E'))
            && self.chars.get(self.at + 1 + sign).is_some_and(char::is_ascii_digit)
        {
            let negative = self.chars.get(self.at + 1) == Some(&'-');
            self.at += 1 + sign;
            let exponent: i64 = self.letters(|c| c.is_ascii_digit()).parse().map_err(|_| SymError::TooLarge)?;
            scale = scale.saturating_add(if negative { -exponent } else { exponent });
        }
        let power = u32::try_from(scale.unsigned_abs()).ok().filter(|p| *p <= MAX_LEN as u32).ok_or(SymError::TooLarge)?;
        let ten = BigInt::from(10).pow(power);
        Ok(Expr::Num(if scale < 0 { Rational::new(digits, ten) } else { Rational::new(digits * ten, BigInt::one()) }))
    }

    fn named(&mut self, name: &str) -> Result<Expr, SymError> {
        match word(name) {
            Some(Word::Value(Expr::Var(v))) if self.starts("_{") => {
                self.at += 2;
                let index = self.letters(char::is_alphanumeric);
                self.expect('}')?;
                Ok(Expr::var(&format!("{v}_{index}")))
            }
            Some(Word::Value(value)) => Ok(value),
            Some(Word::Apply(f)) => self.application(f),
            None => Err(self.error(&format!("unknown name `{name}`"))),
        }
    }

    /// The argument of a function, after an optional base, index or power written on its name.
    fn application(&mut self, mut f: Applied) -> Result<Expr, SymError> {
        let mut base = None;
        if matches!(f, Applied::Plain(Func::Ln)) && self.starts("_") {
            self.at += 1;
            base = Some(self.nested(Self::atom)?);
        }
        let mut index = None;
        if matches!(f, Applied::Plain(Func::Sqrt)) && self.peek() == Some('[') {
            index = Some(self.group('[', ']')?);
        }
        let mut exponent = None;
        if self.eat('^') {
            let written = self.nested(Self::signed)?;
            let minus_one = matches!(&written, Expr::Neg(x) if x.is_one());
            match f.inverse().filter(|_| minus_one) {
                Some(inverse) => f = inverse,
                None => exponent = Some(written),
            }
        }
        let arg = match self.peek() {
            Some('(') => self.group('(', ')')?,
            Some('{') => self.group('{', '}')?,
            Some('|' | '⟨') => self.nested(Self::atom)?,
            _ => self.nested(Self::bare_argument)?,
        };
        let mut value = match index {
            Some(n) => Expr::power(arg, Expr::power(n, Expr::int(-1))),
            None => f.call(arg),
        };
        if let Some(b) = base {
            value = Expr::quotient(value, Expr::apply(Func::Ln, b));
        }
        Ok(match exponent {
            Some(n) => Expr::power(value, n),
            None => value,
        })
    }

    /// `sin 2x cos x` is `sin(2x)·cos(x)`: a bare argument stops at the next function.
    fn bare_argument(&mut self) -> Result<Expr, SymError> {
        let mut factors = vec![if self.eat('-') { Expr::negated(self.power()?) } else { self.power()? }];
        while self.starts_factor() && !self.at_function() && !matches!(self.peek(), Some('(' | '[')) {
            factors.push(self.power()?);
        }
        Ok(one_or(factors, Expr::product))
    }

    fn at_function(&mut self) -> bool {
        let start = self.at;
        self.at += usize::from(self.peek() == Some('\\'));
        let name = self.letters(|c| c.is_alphanumeric() || c == '_');
        self.at = start;
        name == "frac" || matches!(word(&name), Some(Word::Apply(_)))
    }
}

fn one_or(mut items: Vec<Expr>, many: fn(Vec<Expr>) -> Expr) -> Expr {
    match items.len() {
        1 => items.remove(0),
        _ => many(items),
    }
}
