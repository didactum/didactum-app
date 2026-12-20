//! Pure-Rust runtime SI units and dimensional analysis.
//!
//! Uses a 7-component SI base dimension vector `[L, M, T, I, Theta, N, J]` (`[i8; 7]`)
//! paired with an `f64` SI scale factor (and affine temperature conversion for °C / °F).

use crate::types::{TruthVerdict, Value};
use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;

/// Maximum unit/equation input length in bytes.
const MAX_UNIT_INPUT_LEN: usize = 2048;

#[derive(Debug, Error, Clone, PartialEq)]
pub enum UnitError {
    #[error("empty unit or quantity string")]
    Empty,
    #[error("input too long")]
    TooLong,
    #[error("unknown unit `{0}`")]
    UnknownUnit(String),
    #[error("invalid unit syntax: {0}")]
    InvalidSyntax(String),
    #[error("invalid numeric value `{0}`")]
    InvalidNumber(String),
    #[error("dimension exponent overflow")]
    ExponentOverflow,
    #[error("incompatible dimensions: cannot convert `{from}` ({from_dim}) to `{to}` ({to_dim})")]
    IncompatibleDimensions {
        from: String,
        from_dim: String,
        to: String,
        to_dim: String,
    },
    #[error("division by zero in unit expression")]
    DivisionByZero,
}

/// 7-component SI dimension vector: `[L, M, T, I, Theta, N, J]`.
///
/// - `0`: Length `L` (m)
/// - `1`: Mass `M` (kg)
/// - `2`: Time `T` (s)
/// - `3`: Electric current `I` (A)
/// - `4`: Thermodynamic temperature `Theta` (K)
/// - `5`: Amount of substance `N` (mol)
/// - `6`: Luminous intensity `J` (cd)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Dim(pub [i8; 7]);

impl Dim {
    pub const DIMENSIONLESS: Self = Self([0, 0, 0, 0, 0, 0, 0]);
    pub const LENGTH: Self = Self([1, 0, 0, 0, 0, 0, 0]);
    pub const MASS: Self = Self([0, 1, 0, 0, 0, 0, 0]);
    pub const TIME: Self = Self([0, 0, 1, 0, 0, 0, 0]);
    pub const CURRENT: Self = Self([0, 0, 0, 1, 0, 0, 0]);
    pub const TEMPERATURE: Self = Self([0, 0, 0, 0, 1, 0, 0]);
    pub const AMOUNT: Self = Self([0, 0, 0, 0, 0, 1, 0]);
    pub const LUMINOUS: Self = Self([0, 0, 0, 0, 0, 0, 1]);

    pub const VELOCITY: Self = Self([1, 0, -1, 0, 0, 0, 0]);
    pub const ACCELERATION: Self = Self([1, 0, -2, 0, 0, 0, 0]);
    pub const FORCE: Self = Self([1, 1, -2, 0, 0, 0, 0]);
    pub const ENERGY: Self = Self([2, 1, -2, 0, 0, 0, 0]);
    pub const POWER: Self = Self([2, 1, -3, 0, 0, 0, 0]);
    pub const PRESSURE: Self = Self([-1, 1, -2, 0, 0, 0, 0]);
    pub const MOMENTUM: Self = Self([1, 1, -1, 0, 0, 0, 0]);
    pub const CHARGE: Self = Self([0, 0, 1, 1, 0, 0, 0]);
    pub const VOLTAGE: Self = Self([2, 1, -3, -1, 0, 0, 0]);
    pub const RESISTANCE: Self = Self([2, 1, -3, -2, 0, 0, 0]);
    pub const CAPACITANCE: Self = Self([-2, -1, 4, 2, 0, 0, 0]);
    pub const INDUCTANCE: Self = Self([2, 1, -2, -2, 0, 0, 0]);
    pub const FREQUENCY: Self = Self([0, 0, -1, 0, 0, 0, 0]);
    pub const VOLUME: Self = Self([3, 0, 0, 0, 0, 0, 0]);

    pub fn is_dimensionless(self) -> bool {
        self.0 == [0; 7]
    }

    pub fn checked_mul(self, rhs: Self) -> Result<Self, UnitError> {
        let mut out = [0i8; 7];
        for i in 0..7 {
            out[i] = self.0[i]
                .checked_add(rhs.0[i])
                .ok_or(UnitError::ExponentOverflow)?;
        }
        Ok(Self(out))
    }

    pub fn checked_div(self, rhs: Self) -> Result<Self, UnitError> {
        let mut out = [0i8; 7];
        for i in 0..7 {
            out[i] = self.0[i]
                .checked_sub(rhs.0[i])
                .ok_or(UnitError::ExponentOverflow)?;
        }
        Ok(Self(out))
    }

    pub fn pow(self, exp: i8) -> Result<Self, UnitError> {
        let mut out = [0i8; 7];
        for i in 0..7 {
            out[i] = self.0[i]
                .checked_mul(exp)
                .ok_or(UnitError::ExponentOverflow)?;
        }
        Ok(Self(out))
    }

    /// Format canonical SI base unit representation (e.g., `m/s^2`, `kg*m/s^2`).
    pub fn format_si(self) -> String {
        const SYMS: [&str; 7] = ["m", "kg", "s", "A", "K", "mol", "cd"];
        let mut num = Vec::new();
        let mut den = Vec::new();
        // Put kg before m for familiar physics convention like kg*m/s^2
        let order = [1, 0, 2, 3, 4, 5, 6];
        for i in order {
            let e = self.0[i];
            if e > 0 {
                if e == 1 {
                    num.push(SYMS[i].to_string());
                } else {
                    num.push(format!("{}^{e}", SYMS[i]));
                }
            } else if e < 0 {
                let p = e.unsigned_abs();
                if p == 1 {
                    den.push(SYMS[i].to_string());
                } else {
                    den.push(format!("{}^{p}", SYMS[i]));
                }
            }
        }
        match (num.is_empty(), den.is_empty()) {
            (true, true) => "1".to_string(),
            (false, true) => num.join("*"),
            (true, false) => {
                if den.len() == 1 {
                    format!("1/{}", den[0])
                } else {
                    format!("1/({})", den.join("*"))
                }
            }
            (false, false) => {
                if den.len() == 1 {
                    format!("{}/{}", num.join("*"), den[0])
                } else {
                    format!("{}/({})", num.join("*"), den.join("*"))
                }
            }
        }
    }
}

impl fmt::Display for Dim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format_si())
    }
}

/// Optional affine temperature scale for single-unit temperature conversions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TempScale {
    Kelvin,
    Celsius,
    Fahrenheit,
}

/// Parsed runtime unit with dimension vector and multiplicative SI factor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParsedUnit {
    pub raw: String,
    pub dim: Dim,
    pub scale_to_si: f64,
    pub temp_scale: Option<TempScale>,
}

/// A physical quantity with its original value/unit and normalized SI value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Quantity {
    pub value: f64,
    pub si_value: f64,
    pub unit: String,
    pub dim: Dim,
    pub temp_scale: Option<TempScale>,
}

impl Quantity {
    pub fn to_value(&self) -> Value {
        Value::Quantity {
            value: self.value,
            si_value: self.si_value,
            unit: self.unit.clone(),
            dim: self.dim.0,
        }
    }
}

/// Lookup an atomic (non-compound) unit symbol with SI prefixes.
fn lookup_atom_unit(sym: &str) -> Option<(Dim, f64, Option<TempScale>)> {
    // 1. Exact special / affine / non-prefixed units first
    match sym {
        "1" | "" => return Some((Dim::DIMENSIONLESS, 1.0, None)),
        "rad" => return Some((Dim::DIMENSIONLESS, 1.0, None)),
        "sr" => return Some((Dim::DIMENSIONLESS, 1.0, None)),
        "deg" | "°" => return Some((Dim::DIMENSIONLESS, std::f64::consts::PI / 180.0, None)),
        "%" => return Some((Dim::DIMENSIONLESS, 0.01, None)),

        // Affine temperatures
        "degC" | "°C" | "℃" => return Some((Dim::TEMPERATURE, 1.0, Some(TempScale::Celsius))),
        "degF" | "°F" | "℉" => {
            return Some((Dim::TEMPERATURE, 5.0 / 9.0, Some(TempScale::Fahrenheit)))
        }
        "K" => return Some((Dim::TEMPERATURE, 1.0, Some(TempScale::Kelvin))),

        // Mass (base SI is kg, gram is 1e-3 kg)
        "kg" => return Some((Dim::MASS, 1.0, None)),
        "g" => return Some((Dim::MASS, 1e-3, None)),
        "t" | "tonne" => return Some((Dim::MASS, 1e3, None)),
        "lb" | "lbm" => return Some((Dim::MASS, 0.453_592_37, None)),
        "oz" => return Some((Dim::MASS, 0.028_349_523_125, None)),
        "u" | "Da" | "amu" => return Some((Dim::MASS, 1.660_539_066_60e-27, None)),

        // Non-SI length
        "in" => return Some((Dim::LENGTH, 0.0254, None)),
        "ft" => return Some((Dim::LENGTH, 0.3048, None)),
        "yd" => return Some((Dim::LENGTH, 0.9144, None)),
        "mi" => return Some((Dim::LENGTH, 1609.344, None)),
        "AU" => return Some((Dim::LENGTH, 1.495_978_707e11, None)),
        "ly" => return Some((Dim::LENGTH, 9.460_730_472_580_8e15, None)),
        "Å" | "Angstrom" => return Some((Dim::LENGTH, 1e-10, None)),

        // Non-SI time
        "sec" => return Some((Dim::TIME, 1.0, None)),
        "min" => return Some((Dim::TIME, 60.0, None)),
        "h" | "hr" => return Some((Dim::TIME, 3600.0, None)),
        "d" | "day" => return Some((Dim::TIME, 86_400.0, None)),
        "yr" => return Some((Dim::TIME, 31_557_600.0, None)),

        // Common energy / pressure / volume units
        "cal" => return Some((Dim::ENERGY, 4.184, None)),
        "kcal" => return Some((Dim::ENERGY, 4184.0, None)),
        "Wh" => return Some((Dim::ENERGY, 3600.0, None)),
        "kWh" => return Some((Dim::ENERGY, 3.6e6, None)),
        "atm" => return Some((Dim::PRESSURE, 101_325.0, None)),
        "bar" => return Some((Dim::PRESSURE, 1e5, None)),
        "mbar" => return Some((Dim::PRESSURE, 100.0, None)),
        "torr" | "mmHg" => return Some((Dim::PRESSURE, 101_325.0 / 760.0, None)),
        "psi" => return Some((Dim::PRESSURE, 6_894.757_293_168, None)),
        "lbf" => return Some((Dim::FORCE, 4.448_221_615_260_5, None)),
        _ => {}
    }

    // 2. Base / derived units that accept SI prefixes
    const PREFIXABLE: &[(&str, Dim, f64)] = &[
        ("m", Dim::LENGTH, 1.0),
        ("g", Dim::MASS, 1e-3),
        ("s", Dim::TIME, 1.0),
        ("A", Dim::CURRENT, 1.0),
        ("K", Dim::TEMPERATURE, 1.0),
        ("mol", Dim::AMOUNT, 1.0),
        ("cd", Dim::LUMINOUS, 1.0),
        ("Hz", Dim::FREQUENCY, 1.0),
        ("N", Dim::FORCE, 1.0),
        ("J", Dim::ENERGY, 1.0),
        ("eV", Dim::ENERGY, 1.602_176_634e-19),
        ("W", Dim::POWER, 1.0),
        ("Pa", Dim::PRESSURE, 1.0),
        ("C", Dim::CHARGE, 1.0),
        ("V", Dim::VOLTAGE, 1.0),
        ("Ohm", Dim::RESISTANCE, 1.0),
        ("ohm", Dim::RESISTANCE, 1.0),
        ("Ω", Dim::RESISTANCE, 1.0),
        ("S", Dim([-2, -1, 3, 2, 0, 0, 0]), 1.0),
        ("F", Dim::CAPACITANCE, 1.0),
        ("H", Dim::INDUCTANCE, 1.0),
        ("Wb", Dim([2, 1, -2, -1, 0, 0, 0]), 1.0),
        ("T", Dim([0, 1, -2, -1, 0, 0, 0]), 1.0),
        ("L", Dim::VOLUME, 1e-3),
        ("l", Dim::VOLUME, 1e-3),
    ];

    for &(base, dim, factor) in PREFIXABLE {
        if sym == base {
            return Some((dim, factor, None));
        }
    }

    const PREFIXES: &[(&str, f64)] = &[
        ("da", 1e1),
        ("T", 1e12),
        ("G", 1e9),
        ("M", 1e6),
        ("k", 1e3),
        ("h", 1e2),
        ("d", 1e-1),
        ("c", 1e-2),
        ("m", 1e-3),
        ("u", 1e-6),
        ("µ", 1e-6),
        ("μ", 1e-6),
        ("n", 1e-9),
        ("p", 1e-12),
        ("f", 1e-15),
    ];

    for &(prefix, p_scale) in PREFIXES {
        if let Some(rest) = sym.strip_prefix(prefix) {
            if rest.is_empty() {
                continue;
            }
            for &(base, dim, b_factor) in PREFIXABLE {
                if rest == base {
                    return Some((dim, p_scale * b_factor, None));
                }
            }
        }
    }

    None
}

/// Normalize Unicode superscripts and multiplication dots in unit strings.
fn normalize_unit_str(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    let chars: Vec<char> = raw.trim().chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '·' | '⋅' | '×' => out.push('*'),
            '−' | '–' => out.push('-'),
            '⁻' => {
                out.push_str("^-");
                while i + 1 < chars.len() {
                    if let Some(d) = superscript_digit(chars[i + 1]) {
                        out.push(d);
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            c if superscript_digit(c).is_some() => {
                out.push('^');
                out.push(superscript_digit(c).unwrap());
                while i + 1 < chars.len() {
                    if let Some(d) = superscript_digit(chars[i + 1]) {
                        out.push(d);
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    out
}

fn superscript_digit(c: char) -> Option<char> {
    match c {
        '⁰' => Some('0'),
        '¹' => Some('1'),
        '²' => Some('2'),
        '³' => Some('3'),
        '⁴' => Some('4'),
        '⁵' => Some('5'),
        '⁶' => Some('6'),
        '⁷' => Some('7'),
        '⁸' => Some('8'),
        '⁹' => Some('9'),
        _ => None,
    }
}

/// Parse a compound SI unit expression such as `"m/s^2"`, `"kg*m/s^2"`, `"J/(mol*K)"`, `"km/h"`.
pub fn parse_unit(unit_str: &str) -> Result<ParsedUnit, UnitError> {
    let trimmed = unit_str.trim();
    if trimmed.is_empty() {
        return Err(UnitError::Empty);
    }
    if trimmed.len() > MAX_UNIT_INPUT_LEN {
        return Err(UnitError::TooLong);
    }
    let norm = normalize_unit_str(trimmed);
    let mut parser = UnitParser::new(&norm);
    let (dim, scale, temp_scale) = parser.parse_expr()?;
    parser.skip_ws();
    if parser.pos < parser.chars.len() {
        return Err(UnitError::InvalidSyntax(format!(
            "unexpected trailing token `{}`",
            parser.chars[parser.pos..].iter().collect::<String>()
        )));
    }
    Ok(ParsedUnit {
        raw: trimmed.to_string(),
        dim,
        scale_to_si: scale,
        temp_scale,
    })
}

struct UnitParser {
    chars: Vec<char>,
    pos: usize,
    depth: usize,
}

impl UnitParser {
    fn new(s: &str) -> Self {
        Self {
            chars: s.chars().collect(),
            pos: 0,
            depth: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.chars.len() && self.chars[self.pos].is_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<char> {
        self.skip_ws();
        self.chars.get(self.pos).copied()
    }

    fn parse_expr(&mut self) -> Result<(Dim, f64, Option<TempScale>), UnitError> {
        let (mut dim, mut scale, mut temp) = self.parse_power()?;
        loop {
            let ws_before = self.pos;
            self.skip_ws();
            let had_ws = self.pos > ws_before;
            match self.chars.get(self.pos).copied() {
                Some('*') => {
                    self.pos += 1;
                    let (d2, s2, _) = self.parse_power()?;
                    dim = dim.checked_mul(d2)?;
                    scale *= s2;
                    temp = None;
                }
                Some('/') => {
                    self.pos += 1;
                    let (d2, s2, _) = self.parse_power()?;
                    if s2 == 0.0 {
                        return Err(UnitError::DivisionByZero);
                    }
                    dim = dim.checked_div(d2)?;
                    scale /= s2;
                    temp = None;
                }
                // Space-separated unit multiplication like `kg m / s^2`
                Some(c) if had_ws && (c.is_alphabetic() || c == '(' || c == '°' || c == 'Ω' || c == 'µ' || c == 'μ') => {
                    let (d2, s2, _) = self.parse_power()?;
                    dim = dim.checked_mul(d2)?;
                    scale *= s2;
                    temp = None;
                }
                _ => break,
            }
        }
        Ok((dim, scale, temp))
    }

    fn parse_power(&mut self) -> Result<(Dim, f64, Option<TempScale>), UnitError> {
        let (dim, scale, temp) = self.parse_atom()?;
        if self.peek() == Some('^') {
            self.pos += 1;
            let exp = self.parse_signed_i8()?;
            let new_dim = dim.pow(exp)?;
            let new_scale = scale.powi(i32::from(exp));
            if !new_scale.is_finite() {
                return Err(UnitError::ExponentOverflow);
            }
            Ok((new_dim, new_scale, if exp == 1 { temp } else { None }))
        } else {
            Ok((dim, scale, temp))
        }
    }

    fn parse_atom(&mut self) -> Result<(Dim, f64, Option<TempScale>), UnitError> {
        match self.peek() {
            Some('(') => {
                self.depth += 1;
                if self.depth > 32 {
                    return Err(UnitError::InvalidSyntax("parentheses nested too deeply".into()));
                }
                self.pos += 1;
                let inner = self.parse_expr()?;
                if self.peek() != Some(')') {
                    return Err(UnitError::InvalidSyntax("missing closing `)`".into()));
                }
                self.pos += 1;
                self.depth -= 1;
                Ok(inner)
            }
            Some('1') if !self.chars.get(self.pos + 1).is_some_and(|c| c.is_ascii_digit()) => {
                self.pos += 1;
                Ok((Dim::DIMENSIONLESS, 1.0, None))
            }
            Some(c) if c == '%' || c == '°' || c == '℃' || c == '℉' => {
                let start = self.pos;
                self.pos += 1;
                if c == '°' && self.chars.get(self.pos).is_some_and(|n| *n == 'C' || *n == 'F') {
                    self.pos += 1;
                }
                let tok: String = self.chars[start..self.pos].iter().collect();
                lookup_atom_unit(&tok).ok_or(UnitError::UnknownUnit(tok))
            }
            Some(c) if c.is_alphabetic() || c == 'Ω' || c == 'µ' || c == 'μ' || c == 'Å' => {
                let start = self.pos;
                while self.pos < self.chars.len() {
                    let ch = self.chars[self.pos];
                    if ch.is_alphabetic() || ch == 'Ω' || ch == 'µ' || ch == 'μ' || ch == 'Å' {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                let tok: String = self.chars[start..self.pos].iter().collect();
                lookup_atom_unit(&tok).ok_or(UnitError::UnknownUnit(tok))
            }
            Some(c) => Err(UnitError::InvalidSyntax(format!("unexpected character `{c}`"))),
            None => Err(UnitError::InvalidSyntax("unexpected end of unit".into())),
        }
    }

    fn parse_signed_i8(&mut self) -> Result<i8, UnitError> {
        self.skip_ws();
        let start = self.pos;
        if self.chars.get(self.pos).is_some_and(|c| *c == '+' || *c == '-') {
            self.pos += 1;
        }
        let digit_start = self.pos;
        while self.pos < self.chars.len() && self.chars[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.pos == digit_start {
            return Err(UnitError::InvalidSyntax("expected integer exponent after `^`".into()));
        }
        let s: String = self.chars[start..self.pos].iter().collect();
        let val: i8 = s.parse().map_err(|_| UnitError::ExponentOverflow)?;
        if val.unsigned_abs() > 16 {
            return Err(UnitError::ExponentOverflow);
        }
        Ok(val)
    }
}

/// Parse a physical quantity such as `"9.81 m/s^2"`, `"100 km/h"`, `"-40 degC"`, or `"42"` (dimensionless).
pub fn parse_quantity(input: &str) -> Result<Quantity, UnitError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(UnitError::Empty);
    }
    if trimmed.len() > MAX_UNIT_INPUT_LEN {
        return Err(UnitError::TooLong);
    }

    // Scan leading signed float (including scientific notation like -1.6e-19)
    let bytes: Vec<char> = trimmed.chars().collect();
    let mut i = 0;
    if bytes.get(i).is_some_and(|c| *c == '+' || *c == '-' || *c == '−') {
        i += 1;
    }
    let mut saw_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        saw_digit = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == '.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            saw_digit = true;
            i += 1;
        }
    }
    if !saw_digit {
        return Err(UnitError::InvalidNumber(trimmed.to_string()));
    }
    // Scientific notation exponent
    if i < bytes.len() && (bytes[i] == 'e' || bytes[i] == 'E') {
        let mut j = i + 1;
        if j < bytes.len() && (bytes[j] == '+' || bytes[j] == '-') {
            j += 1;
        }
        let d_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > d_start {
            i = j;
        }
    }

    let num_str: String = bytes[..i]
        .iter()
        .map(|&c| if c == '−' { '-' } else { c })
        .collect();
    let value: f64 = num_str
        .parse()
        .map_err(|_| UnitError::InvalidNumber(num_str.clone()))?;
    if !value.is_finite() {
        return Err(UnitError::InvalidNumber(num_str));
    }

    let unit_part: String = bytes[i..].iter().collect::<String>().trim().to_string();
    if unit_part.is_empty() {
        return Ok(Quantity {
            value,
            si_value: value,
            unit: "1".to_string(),
            dim: Dim::DIMENSIONLESS,
            temp_scale: None,
        });
    }

    let parsed = parse_unit(&unit_part)?;
    let si_value = match parsed.temp_scale {
        Some(TempScale::Celsius) => value + 273.15,
        Some(TempScale::Fahrenheit) => (value - 32.0) * (5.0 / 9.0) + 273.15,
        Some(TempScale::Kelvin) | None => value * parsed.scale_to_si,
    };

    Ok(Quantity {
        value,
        si_value,
        unit: parsed.raw,
        dim: parsed.dim,
        temp_scale: parsed.temp_scale,
    })
}

/// Verify that two unit strings have identical SI dimensions.
pub fn check_dimension_match(lhs_unit: &str, rhs_unit: &str) -> TruthVerdict {
    let l = match parse_unit(lhs_unit) {
        Ok(u) => u,
        Err(e) => {
            return TruthVerdict::Refuted {
                line: 0,
                reason: format!("invalid LHS unit `{lhs_unit}`: {e}"),
                expected: "valid SI unit".into(),
                got: lhs_unit.into(),
                fix_hint: "Use standard SI symbols like m, kg, s, N, J, m/s, m/s^2.".into(),
            };
        }
    };
    let r = match parse_unit(rhs_unit) {
        Ok(u) => u,
        Err(e) => {
            return TruthVerdict::Refuted {
                line: 0,
                reason: format!("invalid RHS unit `{rhs_unit}`: {e}"),
                expected: "valid SI unit".into(),
                got: rhs_unit.into(),
                fix_hint: "Use standard SI symbols like m, kg, s, N, J, m/s, m/s^2.".into(),
            };
        }
    };

    if l.dim == r.dim {
        TruthVerdict::Verified {
            computed: Value::Bool(true),
            latex: None,
            summary: format!(
                "Dimensions match: `{}` and `{}` both have SI dimension `{}`",
                l.raw,
                r.raw,
                l.dim.format_si()
            ),
        }
    } else {
        TruthVerdict::Refuted {
            line: 0,
            reason: format!(
                "dimensional mismatch: got {}, expected {}",
                r.dim.format_si(),
                l.dim.format_si()
            ),
            expected: l.dim.format_si(),
            got: r.dim.format_si(),
            fix_hint: format!(
                "Convert or fix the formula so both sides have dimension `{}` instead of `{}`.",
                l.dim.format_si(),
                r.dim.format_si()
            ),
        }
    }
}

/// Convert a quantity string (e.g., `"100 km/h"`, `"0 degC"`) into `target_unit` (e.g., `"m/s"`, `"K"`).
pub fn convert_quantity(input: &str, target_unit: &str) -> Result<Quantity, UnitError> {
    let q = parse_quantity(input)?;
    let target = parse_unit(target_unit)?;
    if q.dim != target.dim {
        return Err(UnitError::IncompatibleDimensions {
            from: q.unit,
            from_dim: q.dim.format_si(),
            to: target.raw,
            to_dim: target.dim.format_si(),
        });
    }
    let converted_val = match target.temp_scale {
        Some(TempScale::Celsius) => q.si_value - 273.15,
        Some(TempScale::Fahrenheit) => (q.si_value - 273.15) * (9.0 / 5.0) + 32.0,
        Some(TempScale::Kelvin) | None => q.si_value / target.scale_to_si,
    };
    Ok(Quantity {
        value: converted_val,
        si_value: q.si_value,
        unit: target.raw,
        dim: target.dim,
        temp_scale: target.temp_scale,
    })
}

/// Verify dimensional (and numeric, when values are present) consistency of a unit equation
/// such as `"10 kg * 9.8 m/s^2 = 98 N"`, `"100 m / 10 s = 10 m/s^2"`, or `"m/s = m/s^2"`.
pub fn verify_equation_units(equation: &str, line: usize) -> TruthVerdict {
    let trimmed = equation.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_UNIT_INPUT_LEN {
        return TruthVerdict::Refuted {
            line,
            reason: "empty or oversized unit equation".into(),
            expected: "equation of the form LHS = RHS".into(),
            got: trimmed.into(),
            fix_hint: "Write a physical equation with units on both sides of `=`.".into(),
        };
    }

    let Some((lhs_raw, rhs_raw)) = trimmed.split_once('=') else {
        return TruthVerdict::Refuted {
            line,
            reason: "unit equation missing `=`".into(),
            expected: "LHS = RHS".into(),
            got: trimmed.into(),
            fix_hint: "Include `=` separating left and right physical expressions.".into(),
        };
    };
    if rhs_raw.contains('=') {
        return TruthVerdict::Refuted {
            line,
            reason: "chained `=` not supported in a single unit equation".into(),
            expected: "single `LHS = RHS`".into(),
            got: trimmed.into(),
            fix_hint: "Split chained equalities into one `LHS = RHS` check per line.".into(),
        };
    }

    let lhs = match eval_quantity_expr(lhs_raw.trim()) {
        Ok(q) => q,
        Err(e) => {
            return TruthVerdict::Refuted {
                line,
                reason: format!("LHS unit error: {e}"),
                expected: "dimensionally valid expression".into(),
                got: lhs_raw.trim().into(),
                fix_hint: "Check unit symbols and ensure added/subtracted terms share the same dimension.".into(),
            };
        }
    };
    let rhs = match eval_quantity_expr(rhs_raw.trim()) {
        Ok(q) => q,
        Err(e) => {
            return TruthVerdict::Refuted {
                line,
                reason: format!("RHS unit error: {e}"),
                expected: "dimensionally valid expression".into(),
                got: rhs_raw.trim().into(),
                fix_hint: "Check unit symbols and ensure added/subtracted terms share the same dimension.".into(),
            };
        }
    };

    if lhs.dim != rhs.dim {
        return TruthVerdict::Refuted {
            line,
            reason: format!(
                "unit dimension mismatch: got {}, expected {}",
                rhs.dim.format_si(),
                lhs.dim.format_si()
            ),
            expected: lhs.dim.format_si(),
            got: rhs.dim.format_si(),
            fix_hint: format!(
                "LHS has dimension `{}` while RHS has `{}`; fix the unit or formula.",
                lhs.dim.format_si(),
                rhs.dim.format_si()
            ),
        };
    }

    // If both sides had explicit numeric values, verify numeric agreement in SI units (0.5% default tolerance for rounded textbook values like g=9.8)
    if lhs.has_number && rhs.has_number {
        let diff = (lhs.si_value - rhs.si_value).abs();
        let scale = lhs.si_value.abs().max(rhs.si_value.abs()).max(1e-12);
        if diff > 1e-3 * scale && diff > 1e-9 {
            return TruthVerdict::Refuted {
                line,
                reason: format!(
                    "units match (`{}`), but SI magnitudes disagree: LHS = {:.6} {}, RHS = {:.6} {}",
                    lhs.dim.format_si(),
                    lhs.si_value,
                    lhs.dim.format_si(),
                    rhs.si_value,
                    rhs.dim.format_si()
                ),
                expected: format!("{:.6} {}", lhs.si_value, lhs.dim.format_si()),
                got: format!("{:.6} {}", rhs.si_value, rhs.dim.format_si()),
                fix_hint: "Recompute the conversion factor or arithmetic between the two sides.".into(),
            };
        }
    }

    TruthVerdict::Verified {
        computed: Value::Quantity {
            value: lhs.si_value,
            si_value: lhs.si_value,
            unit: lhs.dim.format_si(),
            dim: lhs.dim.0,
        },
        latex: None,
        summary: format!(
            "Unit equation verified: both sides have dimension `{}` (SI value {:.6})",
            lhs.dim.format_si(),
            lhs.si_value
        ),
    }
}

#[derive(Debug, Clone, Copy)]
struct EvalQty {
    si_value: f64,
    dim: Dim,
    has_number: bool,
}

/// Evaluate an arithmetic expression of quantities/units supporting `+`, `-`, `*`, `/`, `(...)`.
///
/// Examples:
/// - `"10 kg * 9.8 m/s^2"` → `98 kg*m/s^2` (`Dim::FORCE`)
/// - `"100 m / 10 s"` → `10 m/s` (`Dim::VELOCITY`)
/// - `"5 m + 20 cm"` → `5.2 m` (`Dim::LENGTH`)
/// - `"5 m + 2 s"` → `Err(IncompatibleDimensions)`
/// - `"kg * m / s^2"` → unit-only `Dim::FORCE`
fn eval_quantity_expr(expr: &str) -> Result<EvalQty, UnitError> {
    // Fast path: pure unit expression (no spaces around binary +/- or starts with letter)
    if let Ok(q) = parse_quantity(expr) {
        return Ok(EvalQty {
            si_value: q.si_value,
            dim: q.dim,
            has_number: true,
        });
    }
    // Split on top-level `+` or `-` (not inside parentheses, not immediately after `e`/`E` or `^` or `*` or `/`)
    let terms = split_top_level_add_sub(expr)?;
    if terms.len() > 1 {
        let mut iter = terms.into_iter();
        let (first_sign, first_s) = iter.next().unwrap();
        let mut acc = eval_mul_div_term(first_s)?;
        acc.si_value *= first_sign;
        for (sign, term_s) in iter {
            let rhs = eval_mul_div_term(term_s)?;
            if acc.dim != rhs.dim {
                return Err(UnitError::IncompatibleDimensions {
                    from: rhs.dim.format_si(),
                    from_dim: rhs.dim.format_si(),
                    to: acc.dim.format_si(),
                    to_dim: acc.dim.format_si(),
                });
            }
            acc.si_value += sign * rhs.si_value;
            acc.has_number = acc.has_number && rhs.has_number;
        }
        return Ok(acc);
    }

    eval_mul_div_term(expr)
}

fn eval_mul_div_term(expr: &str) -> Result<EvalQty, UnitError> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Err(UnitError::Empty);
    }
    if let Ok(q) = parse_quantity(trimmed) {
        return Ok(EvalQty {
            si_value: q.si_value,
            dim: q.dim,
            has_number: true,
        });
    }
    // Split on top-level `*` or `/` only when surrounded by spaces OR separating distinct quantities
    let factors = split_top_level_mul_div(trimmed)?;
    if factors.len() == 1 {
        // Try unit-only parse (e.g. `m/s^2`, `kg*m/s^2`)
        let u = parse_unit(trimmed)?;
        return Ok(EvalQty {
            si_value: u.scale_to_si,
            dim: u.dim,
            has_number: false,
        });
    }

    let mut acc = EvalQty {
        si_value: 1.0,
        dim: Dim::DIMENSIONLESS,
        has_number: false,
    };
    for (op, part) in factors {
        let q = eval_factor(part)?;
        match op {
            '*' => {
                acc.si_value *= q.si_value;
                acc.dim = acc.dim.checked_mul(q.dim)?;
                acc.has_number = acc.has_number || q.has_number;
            }
            '/' => {
                if q.si_value == 0.0 {
                    return Err(UnitError::DivisionByZero);
                }
                acc.si_value /= q.si_value;
                acc.dim = acc.dim.checked_div(q.dim)?;
                acc.has_number = acc.has_number || q.has_number;
            }
            _ => unreachable!(),
        }
    }
    Ok(acc)
}

fn eval_factor(part: &str) -> Result<EvalQty, UnitError> {
    let t = part.trim();
    if t.starts_with('(') && t.ends_with(')') && matching_outer_parens(t) {
        return eval_quantity_expr(&t[1..t.len() - 1]);
    }
    if let Ok(q) = parse_quantity(t) {
        return Ok(EvalQty {
            si_value: q.si_value,
            dim: q.dim,
            has_number: true,
        });
    }
    let u = parse_unit(t)?;
    Ok(EvalQty {
        si_value: u.scale_to_si,
        dim: u.dim,
        has_number: false,
    })
}

fn matching_outer_parens(s: &str) -> bool {
    let mut depth = 0usize;
    for (idx, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
                if depth == 0 && idx + 1 < s.len() {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

fn split_top_level_add_sub(s: &str) -> Result<Vec<(f64, &str)>, UnitError> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut cur_sign = 1.0;

    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth < 0 {
                    return Err(UnitError::InvalidSyntax("unmatched `)`".into()));
                }
            }
            b'+' | b'-' if depth == 0 => {
                // Skip unary sign at start or after `^`, `*`, `/`, or scientific notation `e`/`E`
                let prev_non_ws = s[start..i].trim_end().bytes().last();
                let is_binary = match prev_non_ws {
                    None => false,
                    Some(b'^' | b'*' | b'/' | b'e' | b'E') => false,
                    Some(_) => {
                        // Also make sure `-` is not part of `e-3` without space
                        let direct_prev = i.checked_sub(1).map(|p| bytes[p]);
                        !matches!(direct_prev, Some(b'e' | b'E' | b'^'))
                    }
                };
                if is_binary {
                    out.push((cur_sign, s[start..i].trim()));
                    cur_sign = if bytes[i] == b'+' { 1.0 } else { -1.0 };
                    start = i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    if depth != 0 {
        return Err(UnitError::InvalidSyntax("unclosed `(`".into()));
    }
    out.push((cur_sign, s[start..].trim()));
    Ok(out)
}

/// Split a multiplicative term at top-level `*` or `/` operators that separate quantities
/// (preserving tightly-bound unit slashes like `9.8 m/s^2` inside a single quantity!).
fn split_top_level_mul_div(s: &str) -> Result<Vec<(char, &str)>, UnitError> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut cur_op = '*';

    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth < 0 {
                    return Err(UnitError::InvalidSyntax("unmatched `)`".into()));
                }
            }
            b'*' | b'/' if depth == 0 => {
                // Keep tight unit compounds like `m/s^2` or `kg*m/s^2` intact when the right side does NOT start with a number or space!
                let left_ws = i > 0 && bytes[i - 1].is_ascii_whitespace();
                let right_ws = i + 1 < bytes.len() && bytes[i + 1].is_ascii_whitespace();
                let right_starts_num = s[i + 1..]
                    .trim_start()
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_digit() || c == '(');
                if left_ws || right_ws || right_starts_num {
                    out.push((cur_op, s[start..i].trim()));
                    cur_op = bytes[i] as char;
                    start = i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    if depth != 0 {
        return Err(UnitError::InvalidSyntax("unclosed `(`".into()));
    }
    out.push((cur_op, s[start..].trim()));
    Ok(out)
}
