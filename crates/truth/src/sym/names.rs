//! The functions and constants a written name can stand for.

use super::expr::{is_var_name, Expr, Func};

/// What a name stands for.
pub(crate) enum Word {
    Value(Expr),
    Apply(Applied),
}

#[derive(Clone, Copy)]
pub(crate) enum Applied {
    Plain(Func),
    /// `1/f`: secant, cosecant, cotangent.
    Reciprocal(Func),
    /// Logarithm to a fixed base.
    Log(i64),
    Sinh,
    Cosh,
    Tanh,
}

/// Look a name up; `None` when it is neither a function, a constant nor a variable.
pub(crate) fn word(name: &str) -> Option<Word> {
    use Applied::{Cosh, Log, Plain, Reciprocal, Sinh, Tanh};
    let applied = match name {
        "sin" => Plain(Func::Sin),
        "cos" => Plain(Func::Cos),
        "tan" => Plain(Func::Tan),
        "asin" | "arcsin" => Plain(Func::Asin),
        "acos" | "arccos" => Plain(Func::Acos),
        "atan" | "arctan" => Plain(Func::Atan),
        "exp" => Plain(Func::Exp),
        "ln" | "log" => Plain(Func::Ln),
        "sqrt" => Plain(Func::Sqrt),
        "abs" => Plain(Func::Abs),
        "sec" => Reciprocal(Func::Cos),
        "csc" => Reciprocal(Func::Sin),
        "cot" => Reciprocal(Func::Tan),
        "log2" => Log(2),
        "log10" => Log(10),
        "sinh" => Sinh,
        "cosh" => Cosh,
        "tanh" => Tanh,
        _ => {
            let value = match name {
                "pi" | "Pi" | "PI" => Expr::PI,
                "tau" | "Tau" | "TAU" => Expr::product(vec![Expr::int(2), Expr::PI]),
                "e" | "E" => Expr::E,
                "i" | "I" => Expr::I,
                _ if is_var_name(name) => Expr::var(name),
                _ => return None,
            };
            return Some(Word::Value(value));
        }
    };
    Some(Word::Apply(applied))
}

impl Applied {
    pub(crate) fn call(self, x: Expr) -> Expr {
        let hyperbolic = |sign: Expr| {
            let decay = Expr::apply(Func::Exp, Expr::negated(x.clone()));
            Expr::sum(vec![Expr::apply(Func::Exp, x.clone()), Expr::product(vec![sign, decay])])
        };
        match self {
            Self::Plain(f) => Expr::apply(f, x),
            Self::Reciprocal(f) => Expr::power(Expr::apply(f, x), Expr::int(-1)),
            Self::Log(base) => Expr::quotient(Expr::apply(Func::Ln, x), Expr::apply(Func::Ln, Expr::int(base))),
            Self::Sinh => Expr::quotient(hyperbolic(Expr::int(-1)), Expr::int(2)),
            Self::Cosh => Expr::quotient(hyperbolic(Expr::int(1)), Expr::int(2)),
            Self::Tanh => Expr::quotient(hyperbolic(Expr::int(-1)), hyperbolic(Expr::int(1))),
        }
    }

    pub(crate) fn inverse(self) -> Option<Self> {
        match self {
            Self::Plain(Func::Sin) => Some(Self::Plain(Func::Asin)),
            Self::Plain(Func::Cos) => Some(Self::Plain(Func::Acos)),
            Self::Plain(Func::Tan) => Some(Self::Plain(Func::Atan)),
            _ => None,
        }
    }
}
