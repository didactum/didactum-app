//! Pure-Rust chemistry stoichiometry balancer (`num-rational` exact Gaussian elimination),
//! chemical formula parser, and OpenSMILES formula & valence verifier.
//!
//! *Kills the caffeine missing-methyl bug* (`C6H12N4O2` vs `C8H10N4O2`) and balances
//! arbitrary chemical/redox equations with exact atom & charge conservation.
//!
//! **Depiction invariant:** Every molecular verification explicitly carries the note
//! that a 2D chemical depiction is NOT a 3D conformer.

use crate::types::{TruthVerdict, Value};
use num_bigint::BigInt;
use num_rational::Ratio;
use num_traits::{One, Signed, Zero};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

/// Explicit scientific caveat attached to every molecular formula/structure verification.
pub const DEPICTION_2D_NOTE: &str =
    "2D depiction != 3D conformer (connectivity and formula verified; 3D geometry/conformers require 3D coordinates).";

const MAX_CHEM_INPUT_LEN: usize = 2048;
const MAX_NESTING_DEPTH: usize = 32;

#[derive(Debug, Error, Clone, PartialEq)]
pub enum ChemError {
    #[error("empty chemical input")]
    Empty,
    #[error("chemical input exceeds maximum length of {MAX_CHEM_INPUT_LEN} bytes")]
    TooLong,
    #[error("unknown chemical element `{0}`")]
    UnknownElement(String),
    #[error("invalid chemical syntax: {0}")]
    InvalidSyntax(String),
    #[error("count overflow in chemical formula")]
    CountOverflow,
    #[error("equation cannot be balanced with positive integer coefficients")]
    Unbalanceable,
    #[error("equation is underdetermined (multiple independent reactions; nullity = {0})")]
    Underdetermined(usize),
    #[error("SMILES valence violation on atom #{atom_index} ({element}): bond order {observed} exceeds max valence {max_valence}")]
    ValenceViolation {
        atom_index: usize,
        element: String,
        observed: i32,
        max_valence: i32,
    },
    #[error("unclosed ring closure `{0}` in SMILES")]
    UnclosedRing(u16),
}

/// Complete 118 IUPAC element symbols for strict validation.
const ELEMENTS: &[&str] = &[
    "H", "He", "Li", "Be", "B", "C", "N", "O", "F", "Ne", "Na", "Mg", "Al", "Si", "P", "S", "Cl",
    "Ar", "K", "Ca", "Sc", "Ti", "V", "Cr", "Mn", "Fe", "Co", "Ni", "Cu", "Zn", "Ga", "Ge", "As",
    "Se", "Br", "Kr", "Rb", "Sr", "Y", "Zr", "Nb", "Mo", "Tc", "Ru", "Rh", "Pd", "Ag", "Cd", "In",
    "Sn", "Sb", "Te", "I", "Xe", "Cs", "Ba", "La", "Ce", "Pr", "Nd", "Pm", "Sm", "Eu", "Gd", "Tb",
    "Dy", "Ho", "Er", "Tm", "Yb", "Lu", "Hf", "Ta", "W", "Re", "Os", "Ir", "Pt", "Au", "Hg", "Tl",
    "Pb", "Bi", "Po", "At", "Rn", "Fr", "Ra", "Ac", "Th", "Pa", "U", "Np", "Pu", "Am", "Cm", "Bk",
    "Cf", "Es", "Fm", "Md", "No", "Lr", "Rf", "Db", "Sg", "Bh", "Hs", "Mt", "Ds", "Rg", "Cn", "Nh",
    "Fl", "Mc", "Lv", "Ts", "Og",
];

/// Return `true` if `sym` is a valid IUPAC element symbol (1..=118).
pub fn is_valid_element(sym: &str) -> bool {
    ELEMENTS.contains(&sym)
}

/// Parsed chemical formula with exact atom counts and formal charge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChemicalFormula {
    /// Original species string without leading stoichiometric coefficient.
    pub raw: String,
    /// Hill-system canonical molecular formula (e.g., `"C8H10N4O2"`).
    pub canonical: String,
    /// Map from element symbol to atom count.
    pub atoms: BTreeMap<String, i32>,
    /// Net electric charge (e.g., `0`, `+2`, `-1`).
    pub charge: i32,
}

/// Result of balancing a chemical equation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BalancedEquation {
    /// Formatted balanced equation (e.g., `"4Fe + 3O2 -> 2Fe2O3"`).
    pub formatted: String,
    /// `(coefficient, species)` pairs on the left-hand side.
    pub reactants: Vec<(u64, String)>,
    /// `(coefficient, species)` pairs on the right-hand side.
    pub products: Vec<(u64, String)>,
    /// Exact conserved atom count per element on each side.
    pub atom_counts: BTreeMap<String, u64>,
    /// Conserved net charge on each side.
    pub net_charge: i64,
}

/// Result of parsing and valence-checking a SMILES string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmilesAnalysis {
    pub smiles: String,
    pub canonical_formula: String,
    pub atoms: BTreeMap<String, i32>,
    pub net_charge: i32,
    pub heavy_atom_count: usize,
    pub bond_count: usize,
    pub depiction_note: String,
}

/// Format an atom count map into canonical Hill-system order:
/// `C` first, `H` second (when `C` is present), then remaining elements alphabetically.
pub fn canonical_hill_formula(atoms: &BTreeMap<String, i32>) -> String {
    let mut out = String::new();
    let mut push_elem = |sym: &str, count: i32| {
        if count <= 0 {
            return;
        }
        out.push_str(sym);
        if count > 1 {
            out.push_str(&count.to_string());
        }
    };

    if let Some(&c) = atoms.get("C") {
        push_elem("C", c);
        if let Some(&h) = atoms.get("H") {
            push_elem("H", h);
        }
        for (sym, &count) in atoms {
            if sym != "C" && sym != "H" {
                push_elem(sym, count);
            }
        }
    } else {
        for (sym, &count) in atoms {
            push_elem(sym, count);
        }
    }
    if out.is_empty() {
        out.push_str("e-");
    }
    out
}

/// Parse a chemical formula string such as `"H2O"`, `"C8H10N4O2"`, `"Ca(OH)2"`, `"Fe4[Fe(CN)6]3"`,
/// `"CuSO4·5H2O"`, `"Fe^3+"`, `"SO4^2-"`, `"MnO4-"`, `"e-"`.
pub fn parse_formula(raw: &str) -> Result<ChemicalFormula, ChemError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ChemError::Empty);
    }
    if trimmed.len() > MAX_CHEM_INPUT_LEN {
        return Err(ChemError::TooLong);
    }

    // Special case: free electron `e-` or `e^-`
    if trimmed == "e-" || trimmed == "e^-" {
        return Ok(ChemicalFormula {
            raw: trimmed.to_string(),
            canonical: "e-".to_string(),
            atoms: BTreeMap::new(),
            charge: -1,
        });
    }

    // Split hydrate dot components (`CuSO4·5H2O` or `CuSO4.5H2O`)
    let (body, charge) = split_trailing_charge(trimmed)?;
    let mut total_atoms: BTreeMap<String, i32> = BTreeMap::new();

    for segment in body.split(['·', '•', '.']) {
        let seg = segment.trim();
        if seg.is_empty() {
            return Err(ChemError::InvalidSyntax(format!(
                "empty hydrate segment in `{trimmed}`"
            )));
        }
        let (mult, formula_part) = split_leading_coeff(seg)?;
        let mut parser = FormulaParser::new(formula_part);
        let seg_atoms = parser.parse_group(None)?;
        if parser.pos < parser.chars.len() {
            return Err(ChemError::InvalidSyntax(format!(
                "unexpected trailing `{}` in `{trimmed}`",
                parser.chars[parser.pos..].iter().collect::<String>()
            )));
        }
        for (elem, count) in seg_atoms {
            let scaled = count.checked_mul(mult).ok_or(ChemError::CountOverflow)?;
            let entry = total_atoms.entry(elem).or_insert(0);
            *entry = entry.checked_add(scaled).ok_or(ChemError::CountOverflow)?;
        }
    }

    if total_atoms.is_empty() {
        return Err(ChemError::InvalidSyntax(format!(
            "no chemical elements found in `{trimmed}`"
        )));
    }

    let canonical = canonical_hill_formula(&total_atoms);
    Ok(ChemicalFormula {
        raw: trimmed.to_string(),
        canonical,
        atoms: total_atoms,
        charge,
    })
}

fn split_leading_coeff(s: &str) -> Result<(i32, &str), ChemError> {
    let trimmed = s.trim();
    let digit_end = trimmed
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digit_end == 0 {
        return Ok((1, trimmed));
    }
    let coeff: i32 = trimmed[..digit_end]
        .parse()
        .map_err(|_| ChemError::CountOverflow)?;
    if coeff <= 0 {
        return Err(ChemError::InvalidSyntax(
            "stoichiometric coefficient must be positive".into(),
        ));
    }
    let rest = trimmed[digit_end..].trim();
    if rest.is_empty() {
        return Err(ChemError::InvalidSyntax(format!(
            "missing species after coefficient `{coeff}`"
        )));
    }
    Ok((coeff, rest))
}

fn split_trailing_charge(s: &str) -> Result<(&str, i32), ChemError> {
    // 1. Explicit caret charge: `SO4^2-`, `Fe^3+`, `NH4^+`, `O2^2-`, `MnO4^-`
    if let Some((body, charge_s)) = s.rsplit_once('^') {
        let charge = parse_charge_str(charge_s)?;
        return Ok((body.trim(), charge));
    }

    // 2. Trailing `+` or `-` without caret
    let last = s.chars().last();
    if !matches!(last, Some('+' | '-')) {
        return Ok((s, 0));
    }
    let sign = if last == Some('+') { 1 } else { -1 };
    let sign_char = last.unwrap();

    // Count repeated trailing signs like `Fe++` or `SO4--`
    let mut sign_count = 0usize;
    for ch in s.chars().rev() {
        if ch == sign_char {
            sign_count += 1;
        } else {
            break;
        }
    }
    let before_signs = &s[..s.len() - sign_count];
    if sign_count > 1 {
        return Ok((before_signs, sign * (sign_count as i32)));
    }

    // Single trailing `+` or `-`: check if preceded by digits on a monoatomic cation like `Fe3+`, `Mn2+`, `Ca2+`
    let digit_start = before_signs
        .bytes()
        .rposition(|b| !b.is_ascii_digit())
        .map_or(0, |idx| idx + 1);
    let prefix = &before_signs[..digit_start];
    let digits = &before_signs[digit_start..];
    if !digits.is_empty() && sign > 0 && is_valid_element(prefix) {
        let mag: i32 = digits.parse().map_err(|_| ChemError::CountOverflow)?;
        return Ok((prefix, sign * mag));
    }

    Ok((before_signs, sign))
}

fn parse_charge_str(s: &str) -> Result<i32, ChemError> {
    let t = s.trim();
    if t.is_empty() {
        return Err(ChemError::InvalidSyntax("empty charge after `^`".into()));
    }
    // Accept `+`, `-`, `2+`, `2-`, `+2`, `-2`
    if t == "+" {
        return Ok(1);
    }
    if t == "-" {
        return Ok(-1);
    }
    if let Some(num) = t.strip_suffix('+') {
        let v: i32 = num
            .parse()
            .map_err(|_| ChemError::InvalidSyntax(format!("invalid charge `{t}`")))?;
        return Ok(v);
    }
    if let Some(num) = t.strip_suffix('-') {
        let v: i32 = num
            .parse()
            .map_err(|_| ChemError::InvalidSyntax(format!("invalid charge `{t}`")))?;
        return Ok(-v);
    }
    t.parse::<i32>()
        .map_err(|_| ChemError::InvalidSyntax(format!("invalid charge `{t}`")))
}

struct FormulaParser {
    chars: Vec<char>,
    pos: usize,
    depth: usize,
}

impl FormulaParser {
    fn new(s: &str) -> Self {
        Self {
            chars: s.chars().collect(),
            pos: 0,
            depth: 0,
        }
    }

    fn parse_group(&mut self, closing: Option<char>) -> Result<BTreeMap<String, i32>, ChemError> {
        let mut counts: BTreeMap<String, i32> = BTreeMap::new();
        while self.pos < self.chars.len() {
            let ch = self.chars[self.pos];
            if ch.is_whitespace() {
                self.pos += 1;
                continue;
            }
            if Some(ch) == closing {
                self.pos += 1;
                return Ok(counts);
            }
            match ch {
                '(' | '[' | '{' => {
                    self.depth += 1;
                    if self.depth > MAX_NESTING_DEPTH {
                        return Err(ChemError::InvalidSyntax("nesting too deep in formula".into()));
                    }
                    let expected_close = match ch {
                        '(' => ')',
                        '[' => ']',
                        _ => '}',
                    };
                    self.pos += 1;
                    let sub = self.parse_group(Some(expected_close))?;
                    self.depth -= 1;
                    let mult = self.parse_optional_count()?;
                    for (elem, cnt) in sub {
                        let add = cnt.checked_mul(mult).ok_or(ChemError::CountOverflow)?;
                        let entry = counts.entry(elem).or_insert(0);
                        *entry = entry.checked_add(add).ok_or(ChemError::CountOverflow)?;
                    }
                }
                ')' | ']' | '}' => {
                    return Err(ChemError::InvalidSyntax(format!(
                        "unmatched closing `{ch}` in formula"
                    )));
                }
                c if c.is_ascii_uppercase() => {
                    let start = self.pos;
                    self.pos += 1;
                    if self.pos < self.chars.len() && self.chars[self.pos].is_ascii_lowercase() {
                        self.pos += 1;
                    }
                    let sym: String = self.chars[start..self.pos].iter().collect();
                    if !is_valid_element(&sym) {
                        return Err(ChemError::UnknownElement(sym));
                    }
                    let mult = self.parse_optional_count()?;
                    let entry = counts.entry(sym).or_insert(0);
                    *entry = entry.checked_add(mult).ok_or(ChemError::CountOverflow)?;
                }
                _ => {
                    return Err(ChemError::InvalidSyntax(format!(
                        "unexpected character `{ch}` in formula"
                    )));
                }
            }
        }
        if let Some(c) = closing {
            return Err(ChemError::InvalidSyntax(format!(
                "missing closing `{c}` in formula"
            )));
        }
        Ok(counts)
    }

    fn parse_optional_count(&mut self) -> Result<i32, ChemError> {
        let start = self.pos;
        while self.pos < self.chars.len() && self.chars[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.pos == start {
            return Ok(1);
        }
        let s: String = self.chars[start..self.pos].iter().collect();
        let val: i32 = s.parse().map_err(|_| ChemError::CountOverflow)?;
        if val <= 0 {
            return Err(ChemError::InvalidSyntax(
                "element subscript must be positive".into(),
            ));
        }
        Ok(val)
    }
}

// ---------------------------------------------------------------------------
// Chemical Equation Parsing & Exact Rational RREF Balancing
// ---------------------------------------------------------------------------

struct ParsedEquationSide {
    species: Vec<(i32, ChemicalFormula)>,
}

fn split_reaction_sides(eq: &str) -> Result<(&str, &str), ChemError> {
    let trimmed = eq.trim();
    if trimmed.is_empty() {
        return Err(ChemError::Empty);
    }
    if trimmed.len() > MAX_CHEM_INPUT_LEN {
        return Err(ChemError::TooLong);
    }
    for arrow in ["<->", "-->", "->", "=>", "→", "⇌", "⟶", "="] {
        if let Some((lhs, rhs)) = trimmed.split_once(arrow) {
            if !lhs.trim().is_empty() && !rhs.trim().is_empty() {
                return Ok((lhs.trim(), rhs.trim()));
            }
        }
    }
    Err(ChemError::InvalidSyntax(
        "missing reaction arrow (`->`, `=>`, `→`, `⇌`, or `=`)".into(),
    ))
}

/// Split a side of a chemical equation on `+` separators WITHOUT splitting ion charges like `Fe^3+ + e-`!
fn split_species_terms(side: &str) -> Result<Vec<&str>, ChemError> {
    let bytes = side.as_bytes();
    let mut terms = Vec::new();
    let mut start = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            // A separator `+` has whitespace before it OR is not immediately after a charge-bearing species end.
            // Specifically: in `Fe^3+ + OH-`, the first `+` has no whitespace before it, the second `+` HAS whitespace before & after!
            // In `Fe+O2`, the `+` is immediately followed by an uppercase letter or digit (`O2`, `2H2O`)!
            let prev_ws = i > 0 && bytes[i - 1].is_ascii_whitespace();
            let next_starts_species = i + 1 < bytes.len()
                && (bytes[i + 1].is_ascii_whitespace()
                    || bytes[i + 1].is_ascii_uppercase()
                    || bytes[i + 1].is_ascii_digit());
            let prev_is_caret = i > 0 && bytes[i - 1] == b'^';
            let is_charge_sign = !prev_ws
                && (prev_is_caret
                    || i + 1 == bytes.len()
                    || bytes[i + 1] == b'+'
                    || (bytes[i + 1].is_ascii_whitespace()
                        && side[i + 1..].trim_start().starts_with('+')));
            if !is_charge_sign && (prev_ws || next_starts_species) {
                let piece = side[start..i].trim();
                if !piece.is_empty() {
                    terms.push(piece);
                }
                start = i + 1;
            }
        }
        i += 1;
    }
    let tail = side[start..].trim();
    if !tail.is_empty() {
        terms.push(tail);
    }
    if terms.is_empty() {
        return Err(ChemError::InvalidSyntax("empty side in chemical equation".into()));
    }
    Ok(terms)
}

fn parse_equation_side(side: &str) -> Result<ParsedEquationSide, ChemError> {
    let terms = split_species_terms(side)?;
    let mut species = Vec::with_capacity(terms.len());
    for term in terms {
        let (coeff, formula_str) = split_leading_coeff(term)?;
        let formula = parse_formula(formula_str)?;
        species.push((coeff, formula));
    }
    Ok(ParsedEquationSide { species })
}

/// Balance a chemical equation such as `"Fe + O2 -> Fe2O3"` → `"4Fe + 3O2 -> 2Fe2O3"`.
///
/// Uses exact rational (`Ratio<BigInt>`) RREF Gaussian elimination across all elements
/// plus net electric charge, verifying exact atom and charge conservation on the output.
pub fn balance_equation(eq: &str) -> Result<BalancedEquation, ChemError> {
    let (lhs_str, rhs_str) = split_reaction_sides(eq)?;
    let lhs = parse_equation_side(lhs_str)?;
    let rhs = parse_equation_side(rhs_str)?;

    let n_left = lhs.species.len();
    let n_right = rhs.species.len();
    let n_cols = n_left + n_right;

    // Collect all unique elements in deterministic sorted order
    let mut elem_set: Vec<String> = Vec::new();
    let mut has_charge = false;
    for (_, f) in lhs.species.iter().chain(rhs.species.iter()) {
        if f.charge != 0 {
            has_charge = true;
        }
        for elem in f.atoms.keys() {
            if !elem_set.contains(elem) {
                elem_set.push(elem.clone());
            }
        }
    }
    elem_set.sort();

    let n_rows = elem_set.len() + usize::from(has_charge);
    if n_rows == 0 || n_cols < 2 {
        return Err(ChemError::Unbalanceable);
    }

    // Build exact rational matrix A where A * x = 0 (reactants positive, products negative)
    let mut matrix: Vec<Vec<Ratio<BigInt>>> =
        vec![vec![Ratio::zero(); n_cols]; n_rows];

    for (r, elem) in elem_set.iter().enumerate() {
        for (c, (_, f)) in lhs.species.iter().enumerate() {
            let cnt = *f.atoms.get(elem).unwrap_or(&0);
            matrix[r][c] = Ratio::from_integer(BigInt::from(cnt));
        }
        for (c, (_, f)) in rhs.species.iter().enumerate() {
            let cnt = *f.atoms.get(elem).unwrap_or(&0);
            matrix[r][n_left + c] = Ratio::from_integer(BigInt::from(-cnt));
        }
    }
    if has_charge {
        let r = elem_set.len();
        for (c, (_, f)) in lhs.species.iter().enumerate() {
            matrix[r][c] = Ratio::from_integer(BigInt::from(f.charge));
        }
        for (c, (_, f)) in rhs.species.iter().enumerate() {
            matrix[r][n_left + c] = Ratio::from_integer(BigInt::from(-f.charge));
        }
    }

    // Exact Reduced Row Echelon Form (RREF)
    let mut pivot_cols: Vec<usize> = Vec::new();
    let mut pivot_row = 0usize;
    for col in 0..n_cols {
        if pivot_row >= n_rows {
            break;
        }
        let Some(found) = (pivot_row..n_rows).find(|&r| !matrix[r][col].is_zero()) else {
            continue;
        };
        matrix.swap(pivot_row, found);
        let pivot_val = matrix[pivot_row][col].clone();
        for cell in matrix[pivot_row].iter_mut().take(n_cols).skip(col) {
            *cell = &*cell / &pivot_val;
        }
        for r in 0..n_rows {
            if r != pivot_row && !matrix[r][col].is_zero() {
                let factor = matrix[r][col].clone();
                for c in col..n_cols {
                    let sub = &factor * &matrix[pivot_row][c];
                    matrix[r][c] = &matrix[r][c] - &sub;
                }
            }
        }
        pivot_cols.push(col);
        pivot_row += 1;
    }

    let free_cols: Vec<usize> = (0..n_cols)
        .filter(|c| !pivot_cols.contains(c))
        .collect();
    if free_cols.is_empty() {
        return Err(ChemError::Unbalanceable);
    }
    if free_cols.len() > 1 {
        return Err(ChemError::Underdetermined(free_cols.len()));
    }

    // Construct the unique nullspace vector with free_col = 1
    let free_c = free_cols[0];
    let mut sol: Vec<Ratio<BigInt>> = vec![Ratio::zero(); n_cols];
    sol[free_c] = Ratio::one();
    for (r, &pcol) in pivot_cols.iter().enumerate() {
        sol[pcol] = -&matrix[r][free_c];
    }

    // Clear denominators via exact LCM
    let mut common_den = BigInt::one();
    for x in &sol {
        common_den = lcm_bigint(&common_den, x.denom());
    }
    let mut ints: Vec<BigInt> = sol
        .iter()
        .map(|x| (x * &common_den).to_integer())
        .collect();

    // Flip sign if all negative; reject if zero or mixed signs
    if ints.iter().all(|v| v.is_negative()) {
        for v in &mut ints {
            *v = -&*v;
        }
    }
    if ints.iter().any(|v| !v.is_positive()) {
        return Err(ChemError::Unbalanceable);
    }

    // Reduce by exact GCD
    let mut g = ints[0].clone();
    for v in &ints[1..] {
        g = gcd_bigint(&g, v);
    }
    let coeffs: Vec<u64> = ints
        .into_iter()
        .map(|v| {
            let reduced = v / &g;
            u64::try_from(reduced).map_err(|_| ChemError::CountOverflow)
        })
        .collect::<Result<_, _>>()?;

    let reactants: Vec<(u64, String)> = lhs
        .species
        .iter()
        .enumerate()
        .map(|(i, (_, f))| (coeffs[i], f.raw.clone()))
        .collect();
    let products: Vec<(u64, String)> = rhs
        .species
        .iter()
        .enumerate()
        .map(|(i, (_, f))| (coeffs[n_left + i], f.raw.clone()))
        .collect();

    // Double-check exact atom & charge conservation
    let mut left_atoms: BTreeMap<String, u64> = BTreeMap::new();
    let mut right_atoms: BTreeMap<String, u64> = BTreeMap::new();
    let mut left_charge = 0i64;
    let mut right_charge = 0i64;

    for (i, (_, f)) in lhs.species.iter().enumerate() {
        let c = coeffs[i];
        left_charge += (c as i64) * i64::from(f.charge);
        for (el, &cnt) in &f.atoms {
            *left_atoms.entry(el.clone()).or_insert(0) += c * (cnt as u64);
        }
    }
    for (i, (_, f)) in rhs.species.iter().enumerate() {
        let c = coeffs[n_left + i];
        right_charge += (c as i64) * i64::from(f.charge);
        for (el, &cnt) in &f.atoms {
            *right_atoms.entry(el.clone()).or_insert(0) += c * (cnt as u64);
        }
    }
    if left_atoms != right_atoms || left_charge != right_charge {
        return Err(ChemError::Unbalanceable);
    }

    let fmt_side = |items: &[(u64, String)]| -> String {
        items
            .iter()
            .map(|(c, s)| {
                if *c == 1 {
                    s.clone()
                } else {
                    format!("{c}{s}")
                }
            })
            .collect::<Vec<_>>()
            .join(" + ")
    };
    let formatted = format!("{} -> {}", fmt_side(&reactants), fmt_side(&products));

    Ok(BalancedEquation {
        formatted,
        reactants,
        products,
        atom_counts: left_atoms,
        net_charge: left_charge,
    })
}

fn gcd_bigint(a: &BigInt, b: &BigInt) -> BigInt {
    let mut x = a.abs();
    let mut y = b.abs();
    while !y.is_zero() {
        let r = &x % &y;
        x = y;
        y = r;
    }
    x
}

fn lcm_bigint(a: &BigInt, b: &BigInt) -> BigInt {
    if a.is_zero() || b.is_zero() {
        return BigInt::zero();
    }
    (a.abs() / gcd_bigint(a, b)) * b.abs()
}

/// Verify whether a chemical equation is balanced in both atom counts and net charge.
///
/// If unbalanced, returns [`TruthVerdict::Refuted`] with exact left vs right mismatches
/// and an automatically computed balanced equation in `fix_hint` when balanceable.
pub fn verify_equation_balance(eq: &str, line: usize) -> TruthVerdict {
    let (lhs_str, rhs_str) = match split_reaction_sides(eq) {
        Ok(pair) => pair,
        Err(e) => {
            return TruthVerdict::Refuted {
                line,
                reason: format!("invalid chemical equation `{eq}`: {e}"),
                expected: "equation of the form Reactants -> Products".into(),
                got: eq.into(),
                fix_hint: "Write a chemical equation using `->`, e.g. `4Fe + 3O2 -> 2Fe2O3`.".into(),
            };
        }
    };
    let lhs = match parse_equation_side(lhs_str) {
        Ok(s) => s,
        Err(e) => {
            return TruthVerdict::Refuted {
                line,
                reason: format!("invalid reactant side `{lhs_str}`: {e}"),
                expected: "valid chemical formulas".into(),
                got: lhs_str.into(),
                fix_hint: "Check element capitalization (e.g., `Fe`, `O2`) and brackets.".into(),
            };
        }
    };
    let rhs = match parse_equation_side(rhs_str) {
        Ok(s) => s,
        Err(e) => {
            return TruthVerdict::Refuted {
                line,
                reason: format!("invalid product side `{rhs_str}`: {e}"),
                expected: "valid chemical formulas".into(),
                got: rhs_str.into(),
                fix_hint: "Check element capitalization (e.g., `Fe2O3`, `H2O`) and brackets.".into(),
            };
        }
    };

    let mut left_atoms: BTreeMap<String, u64> = BTreeMap::new();
    let mut right_atoms: BTreeMap<String, u64> = BTreeMap::new();
    let mut left_charge = 0i64;
    let mut right_charge = 0i64;

    for (coeff, f) in &lhs.species {
        let c = *coeff as u64;
        left_charge += (*coeff as i64) * i64::from(f.charge);
        for (el, &cnt) in &f.atoms {
            *left_atoms.entry(el.clone()).or_insert(0) += c * (cnt as u64);
        }
    }
    for (coeff, f) in &rhs.species {
        let c = *coeff as u64;
        right_charge += (*coeff as i64) * i64::from(f.charge);
        for (el, &cnt) in &f.atoms {
            *right_atoms.entry(el.clone()).or_insert(0) += c * (cnt as u64);
        }
    }

    let mut mismatches = Vec::new();
    let mut all_elems: Vec<String> = left_atoms
        .keys()
        .chain(right_atoms.keys())
        .cloned()
        .collect();
    all_elems.sort();
    all_elems.dedup();

    for el in &all_elems {
        let l = *left_atoms.get(el).unwrap_or(&0);
        let r = *right_atoms.get(el).unwrap_or(&0);
        if l != r {
            mismatches.push(format!("{el}: left={l}, right={r}"));
        }
    }
    if left_charge != right_charge {
        mismatches.push(format!("charge: left={left_charge:+}, right={right_charge:+}"));
    }

    if mismatches.is_empty() {
        return TruthVerdict::Verified {
            computed: Value::ChemicalEquation {
                formatted: eq.trim().to_string(),
                atoms: left_atoms,
                net_charge: left_charge,
            },
            latex: Some(format!("\\ce{{{}}}", eq.trim())),
            summary: format!(
                "Chemical equation balanced (`{}`): all {} element(s) and net charge ({left_charge:+}) conserved.",
                eq.trim(),
                all_elems.len()
            ),
        };
    }

    let suggested = balance_equation(eq).ok().map(|b| b.formatted);
    let expected = suggested
        .clone()
        .unwrap_or_else(|| "equal atom and charge counts on both sides".to_string());
    let fix_hint = match suggested {
        Some(bal) => format!("Use balanced equation: `{bal}`."),
        None => "Check that every element on one side appears on the other side and charge balances.".into(),
    };

    TruthVerdict::Refuted {
        line,
        reason: format!("unbalanced chemical equation: {}", mismatches.join("; ")),
        expected,
        got: eq.trim().to_string(),
        fix_hint,
    }
}

// ---------------------------------------------------------------------------
// OpenSMILES Formula & Valence Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct SmilesAtom {
    element: String,
    aromatic: bool,
    bracketed: bool,
    explicit_h: i32,
    charge: i32,
    arom_bonds: i32,
    exo_bond_order: i32,
}

/// Parse an OpenSMILES string, verify ring closures and atomic valences, and compute its exact molecular formula.
pub fn parse_smiles_formula(smiles: &str) -> Result<SmilesAnalysis, ChemError> {
    let trimmed = smiles.trim();
    if trimmed.is_empty() {
        return Err(ChemError::Empty);
    }
    if trimmed.len() > MAX_CHEM_INPUT_LEN {
        return Err(ChemError::TooLong);
    }

    let chars: Vec<char> = trimmed.chars().collect();
    let mut pos = 0usize;
    let mut atoms: Vec<SmilesAtom> = Vec::new();
    let mut branch_stack: Vec<Option<usize>> = Vec::new();
    let mut open_rings: BTreeMap<u16, (usize, Option<BondOrder>)> = BTreeMap::new();
    let mut prev_atom: Option<usize> = None;
    let mut pending_bond: Option<BondOrder> = None;
    let mut bond_count = 0usize;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum BondOrder {
        Single,
        Double,
        Triple,
        Quadruple,
        Aromatic,
    }

    let add_bond = |atoms: &mut [SmilesAtom],
                    a: usize,
                    b: usize,
                    explicit: Option<BondOrder>,
                    bond_count: &mut usize| {
        let bo = explicit.unwrap_or_else(|| {
            if atoms[a].aromatic && atoms[b].aromatic {
                BondOrder::Aromatic
            } else {
                BondOrder::Single
            }
        });
        *bond_count += 1;
        match bo {
            BondOrder::Aromatic => {
                atoms[a].arom_bonds += 1;
                atoms[b].arom_bonds += 1;
            }
            BondOrder::Single => {
                atoms[a].exo_bond_order += 1;
                atoms[b].exo_bond_order += 1;
            }
            BondOrder::Double => {
                atoms[a].exo_bond_order += 2;
                atoms[b].exo_bond_order += 2;
            }
            BondOrder::Triple => {
                atoms[a].exo_bond_order += 3;
                atoms[b].exo_bond_order += 3;
            }
            BondOrder::Quadruple => {
                atoms[a].exo_bond_order += 4;
                atoms[b].exo_bond_order += 4;
            }
        }
    };

    while pos < chars.len() {
        let ch = chars[pos];
        match ch {
            '(' => {
                if branch_stack.len() >= MAX_NESTING_DEPTH {
                    return Err(ChemError::InvalidSyntax("SMILES branch nesting too deep".into()));
                }
                branch_stack.push(prev_atom);
                pos += 1;
            }
            ')' => {
                prev_atom = branch_stack
                    .pop()
                    .ok_or_else(|| ChemError::InvalidSyntax("unmatched `)` in SMILES".into()))?;
                pending_bond = None;
                pos += 1;
            }
            '.' => {
                prev_atom = None;
                pending_bond = None;
                pos += 1;
            }
            '-' | '/' | '\\' => {
                pending_bond = Some(BondOrder::Single);
                pos += 1;
            }
            '=' => {
                pending_bond = Some(BondOrder::Double);
                pos += 1;
            }
            '#' => {
                pending_bond = Some(BondOrder::Triple);
                pos += 1;
            }
            '$' => {
                pending_bond = Some(BondOrder::Quadruple);
                pos += 1;
            }
            ':' => {
                pending_bond = Some(BondOrder::Aromatic);
                pos += 1;
            }
            '%' => {
                pos += 1;
                if pos + 1 >= chars.len()
                    || !chars[pos].is_ascii_digit()
                    || !chars[pos + 1].is_ascii_digit()
                {
                    return Err(ChemError::InvalidSyntax(
                        "expected two digits after `%` ring closure".into(),
                    ));
                }
                let rnum = ((chars[pos] as u16 - b'0' as u16) * 10)
                    + (chars[pos + 1] as u16 - b'0' as u16);
                pos += 2;
                let cur = prev_atom.ok_or_else(|| {
                    ChemError::InvalidSyntax("ring closure without preceding atom".into())
                })?;
                if let Some((other, open_bond)) = open_rings.remove(&rnum) {
                    if other == cur {
                        return Err(ChemError::InvalidSyntax("self-loop ring closure".into()));
                    }
                    let bo = pending_bond.or(open_bond);
                    add_bond(&mut atoms, other, cur, bo, &mut bond_count);
                } else {
                    open_rings.insert(rnum, (cur, pending_bond));
                }
                pending_bond = None;
            }
            c if c.is_ascii_digit() => {
                let rnum = (c as u16) - (b'0' as u16);
                pos += 1;
                let cur = prev_atom.ok_or_else(|| {
                    ChemError::InvalidSyntax("ring closure without preceding atom".into())
                })?;
                if let Some((other, open_bond)) = open_rings.remove(&rnum) {
                    if other == cur {
                        return Err(ChemError::InvalidSyntax("self-loop ring closure".into()));
                    }
                    let bo = pending_bond.or(open_bond);
                    add_bond(&mut atoms, other, cur, bo, &mut bond_count);
                } else {
                    open_rings.insert(rnum, (cur, pending_bond));
                }
                pending_bond = None;
            }
            '[' => {
                pos += 1;
                let start = pos;
                while pos < chars.len() && chars[pos] != ']' {
                    pos += 1;
                }
                if pos >= chars.len() {
                    return Err(ChemError::InvalidSyntax(
                        "unclosed `[` bracket atom in SMILES".into(),
                    ));
                }
                let inner: String = chars[start..pos].iter().collect();
                pos += 1; // consume ']'
                let atom = parse_smiles_bracket_atom(&inner)?;
                let idx = atoms.len();
                atoms.push(atom);
                if let Some(p) = prev_atom {
                    add_bond(&mut atoms, p, idx, pending_bond, &mut bond_count);
                }
                prev_atom = Some(idx);
                pending_bond = None;
            }
            // Organic subset & aromatic subset
            'C' | 'B' | 'N' | 'O' | 'P' | 'S' | 'F' | 'I' => {
                let sym = if ch == 'C' && chars.get(pos + 1) == Some(&'l') {
                    pos += 2;
                    "Cl".to_string()
                } else if ch == 'B' && chars.get(pos + 1) == Some(&'r') {
                    pos += 2;
                    "Br".to_string()
                } else {
                    pos += 1;
                    ch.to_string()
                };
                let idx = atoms.len();
                atoms.push(SmilesAtom {
                    element: sym,
                    aromatic: false,
                    bracketed: false,
                    explicit_h: 0,
                    charge: 0,
                    arom_bonds: 0,
                    exo_bond_order: 0,
                });
                if let Some(p) = prev_atom {
                    add_bond(&mut atoms, p, idx, pending_bond, &mut bond_count);
                }
                prev_atom = Some(idx);
                pending_bond = None;
            }
            'b' | 'c' | 'n' | 'o' | 'p' | 's' => {
                pos += 1;
                let idx = atoms.len();
                atoms.push(SmilesAtom {
                    element: ch.to_ascii_uppercase().to_string(),
                    aromatic: true,
                    bracketed: false,
                    explicit_h: 0,
                    charge: 0,
                    arom_bonds: 0,
                    exo_bond_order: 0,
                });
                if let Some(p) = prev_atom {
                    add_bond(&mut atoms, p, idx, pending_bond, &mut bond_count);
                }
                prev_atom = Some(idx);
                pending_bond = None;
            }
            other => {
                return Err(ChemError::InvalidSyntax(format!(
                    "unexpected character `{other}` in SMILES `{trimmed}`"
                )));
            }
        }
    }

    if !branch_stack.is_empty() {
        return Err(ChemError::InvalidSyntax("unclosed `(` branch in SMILES".into()));
    }
    if let Some((&ring, _)) = open_rings.iter().next() {
        return Err(ChemError::UnclosedRing(ring));
    }
    if atoms.is_empty() {
        return Err(ChemError::InvalidSyntax("no atoms found in SMILES".into()));
    }

    // Compute implicit hydrogens + enforce valence checks on every atom
    let mut counts: BTreeMap<String, i32> = BTreeMap::new();
    let mut net_charge = 0i32;

    for (idx, a) in atoms.iter().enumerate() {
        *counts.entry(a.element.clone()).or_insert(0) += 1;
        net_charge += a.charge;

        if a.bracketed {
            if a.explicit_h > 0 {
                *counts.entry("H".to_string()).or_insert(0) += a.explicit_h;
            }
            // Validate bracketed organic carbon/oxygen/halogen obvious gross valence overflows
            let total_bo = a.arom_bonds + a.exo_bond_order + a.explicit_h;
            if let Some(max_v) = bracket_max_valence(&a.element, a.charge) {
                if total_bo > max_v {
                    return Err(ChemError::ValenceViolation {
                        atom_index: idx,
                        element: a.element.clone(),
                        observed: total_bo,
                        max_valence: max_v,
                    });
                }
            }
        } else if a.aromatic {
            let imp_h = aromatic_implicit_h(idx, a)?;
            if imp_h > 0 {
                *counts.entry("H".to_string()).or_insert(0) += imp_h;
            }
        } else {
            let total_bo = a.arom_bonds + a.exo_bond_order;
            let allowed = organic_valences(&a.element);
            let target_valence = allowed.iter().copied().find(|&v| v >= total_bo);
            match target_valence {
                Some(v) => {
                    let imp_h = v - total_bo;
                    if imp_h > 0 {
                        *counts.entry("H".to_string()).or_insert(0) += imp_h;
                    }
                }
                None => {
                    let max_v = *allowed.last().unwrap_or(&0);
                    return Err(ChemError::ValenceViolation {
                        atom_index: idx,
                        element: a.element.clone(),
                        observed: total_bo,
                        max_valence: max_v,
                    });
                }
            }
        }
    }

    let canonical_formula = canonical_hill_formula(&counts);
    Ok(SmilesAnalysis {
        smiles: trimmed.to_string(),
        canonical_formula,
        atoms: counts,
        net_charge,
        heavy_atom_count: atoms.len(),
        bond_count,
        depiction_note: DEPICTION_2D_NOTE.to_string(),
    })
}

fn organic_valences(element: &str) -> &'static [i32] {
    match element {
        "B" => &[3],
        "C" => &[4],
        "N" => &[3, 5],
        "O" => &[2],
        "P" => &[3, 5],
        "S" => &[2, 4, 6],
        "F" | "Cl" | "Br" | "I" => &[1],
        _ => &[],
    }
}

fn bracket_max_valence(element: &str, charge: i32) -> Option<i32> {
    match element {
        "C" => Some(4 - charge.abs().min(4)),
        "H" => Some(1),
        "O" => Some(if charge > 0 { 3 } else { 2 }),
        "N" => Some(if charge > 0 { 4 } else { 5 }),
        _ => None,
    }
}

fn aromatic_implicit_h(idx: usize, a: &SmilesAtom) -> Result<i32, ChemError> {
    let total_deg = a.arom_bonds + a.exo_bond_order;
    match a.element.as_str() {
        "C" => {
            if total_deg > 4 || (a.arom_bonds >= 3 && a.exo_bond_order > 1) {
                return Err(ChemError::ValenceViolation {
                    atom_index: idx,
                    element: "C".into(),
                    observed: total_deg,
                    max_valence: 4,
                });
            }
            if a.arom_bonds == 2 && a.exo_bond_order == 0 {
                Ok(1)
            } else {
                Ok(0)
            }
        }
        "B" => {
            if total_deg > 3 {
                return Err(ChemError::ValenceViolation {
                    atom_index: idx,
                    element: "B".into(),
                    observed: total_deg,
                    max_valence: 3,
                });
            }
            Ok(i32::from(a.arom_bonds == 2 && a.exo_bond_order == 0))
        }
        "N" => {
            if total_deg > 3 && a.exo_bond_order <= 1 {
                return Err(ChemError::ValenceViolation {
                    atom_index: idx,
                    element: "N".into(),
                    observed: total_deg,
                    max_valence: 3,
                });
            }
            // Per OpenSMILES, unbracketed aromatic `n` never takes implicit H (`[nH]` is required)
            Ok(0)
        }
        "O" | "S" => {
            let max_v = if a.element == "O" { 2 } else { 6 };
            if total_deg > max_v {
                return Err(ChemError::ValenceViolation {
                    atom_index: idx,
                    element: a.element.clone(),
                    observed: total_deg,
                    max_valence: max_v,
                });
            }
            Ok(0)
        }
        "P" => {
            if total_deg > 5 {
                return Err(ChemError::ValenceViolation {
                    atom_index: idx,
                    element: "P".into(),
                    observed: total_deg,
                    max_valence: 5,
                });
            }
            Ok(0)
        }
        _ => Ok(0),
    }
}

fn parse_smiles_bracket_atom(inner: &str) -> Result<SmilesAtom, ChemError> {
    let chars: Vec<char> = inner.chars().collect();
    let mut pos = 0usize;

    // 1. Optional isotope digits
    while pos < chars.len() && chars[pos].is_ascii_digit() {
        pos += 1;
    }
    if pos >= chars.len() {
        return Err(ChemError::InvalidSyntax(format!(
            "empty bracket atom `[{inner}]`"
        )));
    }

    // 2. Element symbol (uppercase + optional lowercase, or aromatic lowercase)
    let (element, aromatic) = if chars[pos].is_ascii_uppercase() {
        let start = pos;
        pos += 1;
        if pos < chars.len() && chars[pos].is_ascii_lowercase() {
            let two: String = chars[start..=pos].iter().collect();
            if is_valid_element(&two) {
                pos += 1;
                (two, false)
            } else {
                (chars[start].to_string(), false)
            }
        } else {
            (chars[start].to_string(), false)
        }
    } else if chars[pos].is_ascii_lowercase() {
        let start = pos;
        pos += 1;
        // Handle aromatic `se` / `as`
        let sym = if pos < chars.len() && chars[pos].is_ascii_lowercase() {
            let cand = format!(
                "{}{}",
                chars[start].to_ascii_uppercase(),
                chars[pos]
            );
            if cand == "Se" || cand == "As" {
                pos += 1;
                cand
            } else {
                chars[start].to_ascii_uppercase().to_string()
            }
        } else {
            chars[start].to_ascii_uppercase().to_string()
        };
        (sym, true)
    } else {
        return Err(ChemError::InvalidSyntax(format!(
            "invalid element in bracket atom `[{inner}]`"
        )));
    };

    if !is_valid_element(&element) {
        return Err(ChemError::UnknownElement(element));
    }

    // 3. Optional chirality `@` / `@@`
    while pos < chars.len() && chars[pos] == '@' {
        pos += 1;
    }

    // 4. Optional explicit hydrogens `H` or `H<digits>`
    let mut explicit_h = 0i32;
    if pos < chars.len() && chars[pos] == 'H' {
        pos += 1;
        let d_start = pos;
        while pos < chars.len() && chars[pos].is_ascii_digit() {
            pos += 1;
        }
        explicit_h = if pos == d_start {
            1
        } else {
            let s: String = chars[d_start..pos].iter().collect();
            s.parse().map_err(|_| ChemError::CountOverflow)?
        };
    }

    // 5. Optional charge `+`, `-`, `+2`, `-2`, `++`, `--`
    let mut charge = 0i32;
    if pos < chars.len() && (chars[pos] == '+' || chars[pos] == '-') {
        let sign = if chars[pos] == '+' { 1 } else { -1 };
        let sign_ch = chars[pos];
        pos += 1;
        let d_start = pos;
        while pos < chars.len() && chars[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos > d_start {
            let s: String = chars[d_start..pos].iter().collect();
            let mag: i32 = s.parse().map_err(|_| ChemError::CountOverflow)?;
            charge = sign * mag;
        } else {
            let mut count = 1i32;
            while pos < chars.len() && chars[pos] == sign_ch {
                count += 1;
                pos += 1;
            }
            charge = sign * count;
        }
    }

    // 6. Optional atom class `:digits`
    if pos < chars.len() && chars[pos] == ':' {
        pos += 1;
        while pos < chars.len() && chars[pos].is_ascii_digit() {
            pos += 1;
        }
    }

    if pos != chars.len() {
        return Err(ChemError::InvalidSyntax(format!(
            "unexpected trailing content in bracket atom `[{inner}]`"
        )));
    }

    Ok(SmilesAtom {
        element,
        aromatic,
        bracketed: true,
        explicit_h,
        charge,
        arom_bonds: 0,
        exo_bond_order: 0,
    })
}

/// Verify that a displayed `formula_label` (e.g. `"C8H10N4O2"` or buggy `"C6H12N4O2"`)
/// matches a SMILES string (e.g. caffeine `"CN1C=NC2=C1C(=O)N(C(=O)N2C)C"` or `"Cn1cnc2c1c(=O)n(C)c(=O)n2C"`)
/// OR an explicit atom count spec (`"C:8,H:10,N:4,O:2"`).
///
/// **Kills the caffeine missing-methyl bug!** Always includes an explicit note in return
/// metadata that **2D depiction != 3D conformer**.
pub fn verify_formula_match(
    formula_label: &str,
    smiles_or_atoms: &str,
    line: usize,
) -> TruthVerdict {
    let label = match parse_formula(formula_label) {
        Ok(f) => f,
        Err(e) => {
            return TruthVerdict::Refuted {
                line,
                reason: format!("invalid formula label `{formula_label}`: {e}"),
                expected: "valid chemical formula (e.g., `C8H10N4O2`)".into(),
                got: formula_label.into(),
                fix_hint: "Check element symbols and subscripts in the formula label.".into(),
            };
        }
    };

    // Determine whether `smiles_or_atoms` is an explicit `Elem:count` map or a SMILES string
    let (actual_atoms, actual_charge, actual_canonical) =
        if let Some(atom_map) = try_parse_atom_map(smiles_or_atoms) {
            let map = match atom_map {
                Ok(m) => m,
                Err(e) => {
                    return TruthVerdict::Refuted {
                        line,
                        reason: format!("invalid atom count list `{smiles_or_atoms}`: {e}"),
                        expected: "valid `Element:count` pairs or SMILES string".into(),
                        got: smiles_or_atoms.into(),
                        fix_hint: "Format atom counts as `C:8,H:10,N:4,O:2` or pass a valid SMILES.".into(),
                    };
                }
            };
            let canon = canonical_hill_formula(&map);
            (map, 0, canon)
        } else {
            match parse_smiles_formula(smiles_or_atoms) {
                Ok(analysis) => (
                    analysis.atoms,
                    analysis.net_charge,
                    analysis.canonical_formula,
                ),
                Err(e) => {
                    return TruthVerdict::Refuted {
                        line,
                        reason: format!("structure/SMILES error in `{smiles_or_atoms}`: {e}"),
                        expected: "valid SMILES with satisfied atomic valences".into(),
                        got: smiles_or_atoms.into(),
                        fix_hint: "Check SMILES ring closures, brackets, and atomic valences.".into(),
                    };
                }
            }
        };

    let mut diffs = Vec::new();
    let mut all_elems: Vec<String> = label
        .atoms
        .keys()
        .chain(actual_atoms.keys())
        .cloned()
        .collect();
    all_elems.sort();
    all_elems.dedup();

    for el in &all_elems {
        let lbl_c = *label.atoms.get(el).unwrap_or(&0);
        let act_c = *actual_atoms.get(el).unwrap_or(&0);
        if lbl_c != act_c {
            diffs.push(format!(
                "{el}: label={lbl_c}, structure={act_c} ({:+})",
                lbl_c - act_c
            ));
        }
    }
    if label.charge != actual_charge {
        diffs.push(format!(
            "charge: label={:+}, structure={:+}",
            label.charge, actual_charge
        ));
    }

    if diffs.is_empty() {
        TruthVerdict::Verified {
            computed: Value::Formula {
                canonical: actual_canonical.clone(),
                atoms: actual_atoms,
                charge: actual_charge,
                depiction_note: DEPICTION_2D_NOTE.to_string(),
            },
            latex: Some(format!("\\ce{{{actual_canonical}}}")),
            summary: format!(
                "Formula `{}` matches structure (`{actual_canonical}`, valence valid). Note: {DEPICTION_2D_NOTE}",
                label.raw
            ),
        }
    } else {
        TruthVerdict::Refuted {
            line,
            reason: format!(
                "formula mismatch between label `{}` and structure `{actual_canonical}`: {} (Note: {DEPICTION_2D_NOTE})",
                label.raw,
                diffs.join("; ")
            ),
            expected: actual_canonical.clone(),
            got: label.canonical,
            fix_hint: format!(
                "Update the formula label to `{actual_canonical}` or fix the molecular structure (missing/extra groups such as methyl CH3)."
            ),
        }
    }
}

fn try_parse_atom_map(input: &str) -> Option<Result<BTreeMap<String, i32>, ChemError>> {
    let trimmed = input.trim();
    if !trimmed.contains(':') || trimmed.contains('[') || trimmed.contains('(') || trimmed.contains('=') {
        return None;
    }
    // Check if every comma/semicolon/whitespace-separated token looks like `Elem:count`
    let mut map: BTreeMap<String, i32> = BTreeMap::new();
    let parts: Vec<&str> = trimmed
        .split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    for part in parts {
        let (el, cnt_s) = part.split_once(':')?;
        let el_t = el.trim();
        let cnt_t = cnt_s.trim();
        if !is_valid_element(el_t) {
            return Some(Err(ChemError::UnknownElement(el_t.to_string())));
        }
        let cnt: i32 = match cnt_t.parse() {
            Ok(v) if v >= 0 => v,
            _ => {
                return Some(Err(ChemError::InvalidSyntax(format!(
                    "invalid count `{cnt_t}` for `{el_t}`"
                ))))
            }
        };
        if cnt > 0 {
            *map.entry(el_t.to_string()).or_insert(0) += cnt;
        }
    }
    Some(Ok(map))
}
