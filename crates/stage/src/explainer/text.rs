//! Words as the explainer draws them: wrapped into short lines, and LaTeX-ish math turned into
//! the characters a motion label can show.

const COMMANDS: &[(&str, &str)] = &[
    ("rightarrow", "→"), ("leftarrow", "←"), ("approx", "≈"), ("times", "×"), ("cdot", "·"), ("theta", "θ"),
    ("alpha", "α"), ("beta", "β"), ("gamma", "γ"), ("delta", "δ"), ("Delta", "Δ"), ("lambda", "λ"), ("sigma", "σ"),
    ("Sigma", "Σ"), ("omega", "ω"), ("Omega", "Ω"), ("infty", "∞"), ("sqrt", "√"), ("leq", "≤"), ("geq", "≥"),
    ("neq", "≠"), ("int", "∫"), ("sum", "∑"), ("phi", "φ"), ("rho", "ρ"), ("tau", "τ"), ("pi", "π"), ("mu", "μ"),
    ("pm", "±"), ("to", "→"), ("le", "≤"), ("ge", "≥"),
];

const SUPER: &[(char, char)] = &[
    ('0', '⁰'), ('1', '¹'), ('2', '²'), ('3', '³'), ('4', '⁴'), ('5', '⁵'), ('6', '⁶'), ('7', '⁷'), ('8', '⁸'),
    ('9', '⁹'), ('+', '⁺'), ('-', '⁻'), ('n', 'ⁿ'),
];

const SUB: &[(char, char)] = &[
    ('0', '₀'), ('1', '₁'), ('2', '₂'), ('3', '₃'), ('4', '₄'), ('5', '₅'), ('6', '₆'), ('7', '₇'), ('8', '₈'),
    ('9', '₉'), ('+', '₊'), ('-', '₋'), ('a', 'ₐ'), ('e', 'ₑ'), ('h', 'ₕ'), ('i', 'ᵢ'), ('j', 'ⱼ'), ('k', 'ₖ'),
    ('l', 'ₗ'), ('m', 'ₘ'), ('n', 'ₙ'), ('o', 'ₒ'), ('p', 'ₚ'), ('r', 'ᵣ'), ('s', 'ₛ'), ('t', 'ₜ'), ('u', 'ᵤ'),
    ('v', 'ᵥ'), ('x', 'ₓ'),
];

/// The group at the front of `rest`: `{...}` or one character, and what follows it.
fn group(rest: &str) -> (&str, &str) {
    if let Some(body) = rest.strip_prefix('{') {
        let mut depth = 1;
        for (i, c) in body.char_indices() {
            depth += match c {
                '{' => 1,
                '}' => -1,
                _ => 0,
            };
            if depth == 0 {
                return (&body[..i], &body[i + 1..]);
            }
        }
        return (body, "");
    }
    rest.split_at(rest.chars().next().map_or(0, char::len_utf8))
}

fn convert(src: &str, depth: u8) -> String {
    let (mut out, mut rest) = (String::new(), src);
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        match c {
            '\\' => {
                let name: String = rest.chars().take_while(char::is_ascii_alphabetic).collect();
                rest = &rest[name.len()..];
                if name == "frac" && depth < 4 {
                    let (top, after) = group(rest);
                    let (bottom, after) = group(after);
                    rest = after;
                    let wrap = |s: &str| {
                        let s = convert(s, depth + 1);
                        if s.chars().all(char::is_alphanumeric) { s } else { format!("({s})") }
                    };
                    out.push_str(&format!("{}/{}", wrap(top), wrap(bottom)));
                } else if let Some((_, glyph)) = COMMANDS.iter().find(|(known, _)| *known == name) {
                    out.push_str(glyph);
                } else if !matches!(name.as_str(), "left" | "right" | "text" | "mathrm" | "ce" | "vec" | "displaystyle") {
                    out.push_str(&name);
                }
            }
            '^' | '_' => {
                let (body, after) = group(rest);
                let table = if c == '^' { SUPER } else { SUB };
                let mapped: Option<String> = body.chars().map(|ch| table.iter().find(|(k, _)| *k == ch).map(|(_, v)| *v)).collect();
                match mapped.filter(|m| !m.is_empty()) {
                    Some(m) => out.push_str(&m),
                    None => {
                        out.push(c);
                        out.push_str(&convert(body, depth.saturating_add(1).min(4)));
                    }
                }
                rest = after;
            }
            '{' | '}' | '$' => {}
            '-' if rest.starts_with('>') => {
                out.push('→');
                rest = &rest[1..];
            }
            c => out.push(c),
        }
    }
    out
}

/// `E = mc^2` as `E = mc²`, `\frac{a}{b}` as `a/b`.
pub fn plain_math(src: &str) -> String {
    convert(src, 0).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Greedy lines of at most `most` characters; a longer word gets a line to itself.
pub fn wrap(text: &str, most: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(last) if last.chars().count() + 1 + word.chars().count() <= most => {
                last.push(' ');
                last.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    lines
}
