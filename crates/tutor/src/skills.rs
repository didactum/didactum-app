//! Agent skills and on-demand playbooks.
//!
//! Single source of truth: every built-in playbook lives in `skills/*.md` at the repo root and is
//! compiled in via `include_str!`. The static core prompt carries only a five-line directory;
//! full playbooks are delivered on demand as `load_skill` tool results so the system message and
//! conversation history stay 100% append-only for local-engine KV prefix caching.
//!
//! The `slideshow` playbook distills slideshow-skill by Eduardo De Bastiani
//! (<https://github.com/eduardo-de-bastiani/slideshow-skill>), used under the MIT License:
//!
//! > Copyright (c) 2026 Eduardo De Bastiani
//! >
//! > Permission is hereby granted, free of charge, to any person obtaining a copy of this
//! > software and associated documentation files (the "Software"), to deal in the Software
//! > without restriction, including without limitation the rights to use, copy, modify, merge,
//! > publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons
//! > to whom the Software is furnished to do so, subject to the following conditions: The above
//! > copyright notice and this permission notice shall be included in all copies or substantial
//! > portions of the Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND.

use std::path::Path;

/// One craft guide or on-demand playbook the tutor can load into a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentSkill {
    /// Stable canonical id: what `load_skill` returns.
    pub id: &'static str,
    pub title: &'static str,
    /// One-line summary for `load_skill({"skill_id": "list"})`.
    pub summary: &'static str,
    /// Optional legacy or shorthand ids that resolve to this playbook via `load_skill`.
    pub aliases: &'static [&'static str],
    /// Lowercase words or phrases matched whole-word by [`match_skills`].
    pub triggers: &'static [&'static str],
    /// The full playbook body, compiled directly from `skills/<id>.md`.
    pub instructions: &'static str,
}

/// At most this many skills match one message via [`match_skills`] / [`SkillRegistry::match_message`].
pub const MAX_ACTIVE_SKILLS: usize = 2;
/// Combined instruction budget for matched skills (characters).
pub const MAX_ACTIVE_SKILL_CHARS: usize = 5600;
/// Maximum file size accepted for a hot-loaded `skills/*.md` overlay file (16 KiB).
pub const MAX_HOT_SKILL_FILE_BYTES: usize = 16 * 1024;
/// Maximum character length of a hot-loaded skill's instruction body.
pub const MAX_HOT_SKILL_INSTRUCTIONS_CHARS: usize = 3600;
/// Maximum number of hot-loaded overlay skills accepted from `<hot_active>/skills/*.md`.
pub const MAX_HOT_SKILLS: usize = 16;
/// Maximum number of triggers per hot-loaded skill.
pub const MAX_HOT_SKILL_TRIGGERS: usize = 32;
/// Maximum number of aliases per hot-loaded skill.
const MAX_HOT_SKILL_ALIASES: usize = 16;
const MAX_HOT_SKILL_SUMMARY_CHARS: usize = 240;

const PACKS_MD: &str = include_str!("../../../skills/packs.md");
const SOUND_MD: &str = include_str!("../../../skills/sound.md");
const KIT_MD: &str = include_str!("../../../skills/kit.md");
const COACH_MD: &str = include_str!("../../../skills/coach.md");
const MATERIAL_MD: &str = include_str!("../../../skills/material.md");
const SLIDESHOW_MD: &str = include_str!("../../../skills/slideshow.md");
const MATH_LAB_MD: &str = include_str!("../../../skills/math_lab.md");

const BUILTIN_MARKDOWN_SOURCES: &[(&str, &str)] = &[
    ("packs", PACKS_MD),
    ("sound", SOUND_MD),
    ("kit", KIT_MD),
    ("coach", COACH_MD),
    ("material", MATERIAL_MD),
    ("slideshow", SLIDESHOW_MD),
    ("math_lab", MATH_LAB_MD),
];

const fn slice_str(s: &'static str, start: usize, end: usize) -> &'static str {
    let (_, rest) = s.split_at(start);
    let (mid, _) = rest.split_at(end - start);
    mid
}

const fn trim_ascii(s: &'static str) -> &'static str {
    let b = s.as_bytes();
    let mut start = 0;
    let mut end = b.len();
    while start < end && b[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && b[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    slice_str(s, start, end)
}

const fn eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Extract the Markdown body after the closing `---` frontmatter fence at compile time.
const fn md_body(raw: &'static str) -> &'static str {
    let b = raw.as_bytes();
    let len = b.len();
    let mut pos = 0;
    let mut fences = 0;
    while pos < len {
        let line_start = pos;
        while pos < len && b[pos] != b'\n' {
            pos += 1;
        }
        let mut line_end = pos;
        if line_end > line_start && b[line_end - 1] == b'\r' {
            line_end -= 1;
        }
        if pos < len && b[pos] == b'\n' {
            pos += 1;
        }
        let line = trim_ascii(slice_str(raw, line_start, line_end));
        if eq_bytes(line.as_bytes(), b"---") {
            fences += 1;
            if fences == 2 {
                return trim_ascii(slice_str(raw, pos, len));
            }
        }
    }
    panic!("built-in skill markdown missing closing --- frontmatter fence");
}

/// Extract a single-line YAML frontmatter scalar field (`id`, `name`, `summary`) at compile time.
const fn md_field(raw: &'static str, key: &str) -> &'static str {
    let b = raw.as_bytes();
    let len = b.len();
    let mut pos = 0;
    let mut in_frontmatter = false;
    while pos < len {
        let line_start = pos;
        while pos < len && b[pos] != b'\n' {
            pos += 1;
        }
        let mut line_end = pos;
        if line_end > line_start && b[line_end - 1] == b'\r' {
            line_end -= 1;
        }
        if pos < len && b[pos] == b'\n' {
            pos += 1;
        }
        let line = trim_ascii(slice_str(raw, line_start, line_end));
        if eq_bytes(line.as_bytes(), b"---") {
            if !in_frontmatter {
                in_frontmatter = true;
                continue;
            } else {
                break;
            }
        }
        if !in_frontmatter {
            continue;
        }
        let lb = line.as_bytes();
        let mut colon = 0;
        let mut found = false;
        while colon < lb.len() {
            if lb[colon] == b':' {
                found = true;
                break;
            }
            colon += 1;
        }
        if found {
            let k = trim_ascii(slice_str(line, 0, colon));
            if eq_bytes(k.as_bytes(), key.as_bytes()) {
                return trim_ascii(slice_str(line, colon + 1, lb.len()));
            }
        }
    }
    panic!("built-in skill markdown missing required frontmatter field");
}

/// Owned representation of a built-in or hot-loaded agent skill inside [`SkillRegistry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillSpec {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub aliases: Vec<String>,
    pub triggers: Vec<String>,
    pub instructions: String,
    pub is_builtin: bool,
}

impl From<&AgentSkill> for SkillSpec {
    fn from(s: &AgentSkill) -> Self {
        Self {
            id: s.id.to_string(),
            title: s.title.to_string(),
            summary: s.summary.to_string(),
            aliases: s.aliases.iter().map(|a| (*a).to_string()).collect(),
            triggers: s.triggers.iter().map(|t| (*t).to_string()).collect(),
            instructions: s.instructions.to_string(),
            is_builtin: true,
        }
    }
}

/// Layered skill registry: deterministic compiled-in `skills/*.md` playbooks first, plus optional
/// verified `<hot_active>/skills/*.md` overlays (bounded in size, symlink-free, and disabled for
/// untrusted directories in Kiosk Mode).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRegistry {
    skills: Vec<SkillSpec>,
}

impl Default for SkillRegistry {
    fn default() -> Self {
        Self::builtin()
    }
}

impl SkillRegistry {
    /// Returns a registry containing the built-in playbooks parsed directly from the embedded
    /// `skills/*.md` sources in deterministic index order.
    pub fn builtin() -> Self {
        let skills = BUILTIN_MARKDOWN_SOURCES
            .iter()
            .map(|(stem, raw)| {
                let mut spec = parse_skill_markdown(stem, raw)
                    .unwrap_or_else(|| panic!("embedded skills/{stem}.md must parse cleanly"));
                spec.is_builtin = true;
                spec
            })
            .collect();
        Self { skills }
    }

    /// Loads built-in playbooks first (deterministic order), then optionally layers verified
    /// `*.md` skills from `hot_skills_dir`.
    ///
    /// Security invariants:
    /// - When `kiosk_active` is `true` and `verified_hot_dir` is `false`, the overlay directory
    ///   is ignored completely.
    /// - Symlinks, non-regular files, and files exceeding [`MAX_HOT_SKILL_FILE_BYTES`] are skipped.
    /// - Files are sorted deterministically by filename before layering.
    pub fn load_layered(
        hot_skills_dir: Option<&Path>,
        verified_hot_dir: bool,
        kiosk_active: bool,
    ) -> Self {
        let mut registry = Self::builtin();
        if kiosk_active && !verified_hot_dir {
            return registry;
        }
        let Some(dir) = hot_skills_dir else {
            return registry;
        };
        let Ok(dir_meta) = std::fs::symlink_metadata(dir) else {
            return registry;
        };
        if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
            return registry;
        }
        let Ok(canonical_dir) = dir.canonicalize() else {
            return registry;
        };
        let Ok(read_dir) = std::fs::read_dir(&canonical_dir) else {
            return registry;
        };

        let mut entries: Vec<(String, std::path::PathBuf)> = read_dir
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let path = entry.path();
                let ext = path.extension().and_then(|e| e.to_str())?;
                if !ext.eq_ignore_ascii_case("md") {
                    return None;
                }
                let name = path.file_name()?.to_string_lossy().into_owned();
                Some((name, path))
            })
            .collect();
        entries.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()).then(a.0.cmp(&b.0)));

        let mut loaded_hot = 0usize;
        for (_, path) in entries {
            if loaded_hot >= MAX_HOT_SKILLS {
                break;
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink()
                || !meta.is_file()
                || meta.len() > MAX_HOT_SKILL_FILE_BYTES as u64
            {
                continue;
            }
            let Ok(canonical_file) = path.canonicalize() else {
                continue;
            };
            if !canonical_file.starts_with(&canonical_dir) {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&canonical_file) else {
                continue;
            };
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("hot-skill");
            let Some(spec) = parse_skill_markdown(stem, &content) else {
                continue;
            };
            if let Some(existing) = registry
                .skills
                .iter_mut()
                .find(|s| s.id.eq_ignore_ascii_case(&spec.id))
            {
                *existing = spec;
            } else {
                registry.skills.push(spec);
            }
            loaded_hot += 1;
        }
        registry
    }

    pub fn all(&self) -> &[SkillSpec] {
        &self.skills
    }

    /// Resolve a skill by canonical ID, slugified ID (e.g. `socratic_coach`), or declared alias.
    pub fn find(&self, id: &str) -> Option<&SkillSpec> {
        let wanted = id.trim();
        if wanted.is_empty() {
            return None;
        }
        let wanted_slug = slugify_skill_id(wanted);
        // Prefer exact/slug canonical ID matches before checking aliases.
        if let Some(hit) = self.skills.iter().find(|s| {
            s.id.eq_ignore_ascii_case(wanted)
                || (!wanted_slug.is_empty() && slugify_skill_id(&s.id) == wanted_slug)
        }) {
            return Some(hit);
        }
        self.skills.iter().find(|s| {
            s.aliases.iter().any(|alias| {
                alias.eq_ignore_ascii_case(wanted)
                    || (!wanted_slug.is_empty() && slugify_skill_id(alias) == wanted_slug)
            })
        })
    }

    pub fn match_message(&self, message: &str) -> Vec<&SkillSpec> {
        let text = message.to_lowercase();
        let text = text.replace(['\u{2019}', '\u{2018}'], "'");
        let mut scored: Vec<(usize, usize, &SkillSpec)> = self
            .skills
            .iter()
            .enumerate()
            .filter_map(|(order, skill)| {
                let hits = skill
                    .triggers
                    .iter()
                    .filter(|t| contains_phrase(&text, t))
                    .count();
                (hits > 0).then_some((hits, order, skill))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let mut budget = MAX_ACTIVE_SKILL_CHARS;
        let mut active = Vec::new();
        for (_, _, skill) in scored {
            if active.len() == MAX_ACTIVE_SKILLS || skill.instructions.len() > budget {
                continue;
            }
            budget -= skill.instructions.len();
            active.push(skill);
        }
        active
    }

    /// Append a compact one-line index of every registered skill in this registry.
    pub fn push_skill_index(&self, prompt: &mut String) {
        prompt.push_str(
            "\n[SKILLS] Load any playbook on demand with `load_skill` (skill_id, or \"list\"):\n",
        );
        for skill in &self.skills {
            prompt.push_str(&format!("- {}: {}\n", skill.id, skill.summary));
        }
    }

    pub fn push_active_skills(&self, prompt: &mut String, skills: &[&SkillSpec]) {
        for skill in skills {
            prompt.push_str(&format!(
                "\n[ACTIVE SKILL: {}]\n{}\n",
                skill.id, skill.instructions
            ));
        }
    }
}

fn unquote_yaml(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].trim().to_string()
    } else {
        s.to_string()
    }
}

fn slugify_skill_id(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for c in raw.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Parses a Markdown skill/playbook file with simple YAML frontmatter (`name`/`summary` +
/// optional `id`, `aliases`, `triggers`) followed by bounded Markdown instructions.
pub fn parse_skill_markdown(filename_stem: &str, raw: &str) -> Option<SkillSpec> {
    if raw.len() > MAX_HOT_SKILL_FILE_BYTES {
        return None;
    }
    let normalized = raw.replace("\r\n", "\n");
    let mut lines = normalized.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }

    let mut id_raw: Option<String> = None;
    let mut name_raw: Option<String> = None;
    let mut summary_raw: Option<String> = None;
    let mut aliases: Vec<String> = Vec::new();
    let mut triggers: Vec<String> = Vec::new();
    let mut list_field: Option<&str> = None;
    let mut closed = false;

    for line in &mut lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            closed = true;
            break;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(field) = list_field {
            if let Some(item) = trimmed.strip_prefix('-') {
                let val = unquote_yaml(item).to_lowercase();
                if !val.is_empty() {
                    if field == "triggers" && triggers.len() < MAX_HOT_SKILL_TRIGGERS {
                        triggers.push(val);
                    } else if field == "aliases" && aliases.len() < MAX_HOT_SKILL_ALIASES {
                        let slug = slugify_skill_id(&val);
                        if !slug.is_empty() && !slug.eq_ignore_ascii_case("list") {
                            aliases.push(slug);
                        }
                    }
                }
                continue;
            }
            list_field = None;
        }
        let Some((key, val)) = trimmed.split_once(':') else {
            continue;
        };
        let key_lc = key.trim().to_ascii_lowercase();
        let val_trim = val.trim();
        match key_lc.as_str() {
            "id" => {
                let v = unquote_yaml(val_trim);
                if !v.is_empty() {
                    id_raw = Some(v);
                }
            }
            "name" | "title" => {
                let v = unquote_yaml(val_trim);
                if !v.is_empty() {
                    name_raw = Some(v);
                }
            }
            "summary" => {
                let v = unquote_yaml(val_trim)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if !v.is_empty() {
                    summary_raw = Some(v.chars().take(MAX_HOT_SKILL_SUMMARY_CHARS).collect());
                }
            }
            "aliases" => {
                if val_trim.is_empty() {
                    list_field = Some("aliases");
                } else {
                    let inner = if val_trim.starts_with('[') && val_trim.ends_with(']') {
                        &val_trim[1..val_trim.len() - 1]
                    } else {
                        val_trim
                    };
                    for part in inner.split(',') {
                        let slug = slugify_skill_id(&unquote_yaml(part));
                        if !slug.is_empty()
                            && !slug.eq_ignore_ascii_case("list")
                            && aliases.len() < MAX_HOT_SKILL_ALIASES
                        {
                            aliases.push(slug);
                        }
                    }
                }
            }
            "triggers" => {
                if val_trim.is_empty() {
                    list_field = Some("triggers");
                } else {
                    let inner = if val_trim.starts_with('[') && val_trim.ends_with(']') {
                        &val_trim[1..val_trim.len() - 1]
                    } else {
                        val_trim
                    };
                    for part in inner.split(',') {
                        let trig = unquote_yaml(part).to_lowercase();
                        if !trig.is_empty() && triggers.len() < MAX_HOT_SKILL_TRIGGERS {
                            triggers.push(trig);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if !closed {
        return None;
    }

    let body: String = lines.collect::<Vec<_>>().join("\n").trim().to_string();
    if body.is_empty() || body.chars().count() > MAX_HOT_SKILL_INSTRUCTIONS_CHARS {
        return None;
    }

    let title = name_raw?;
    let summary = summary_raw?;
    let id = slugify_skill_id(id_raw.as_deref().unwrap_or(filename_stem));
    if id.is_empty() || id.eq_ignore_ascii_case("list") {
        return None;
    }

    Some(SkillSpec {
        id,
        title,
        summary,
        aliases,
        triggers,
        instructions: body,
        is_builtin: false,
    })
}

/// Every built-in playbook, compiled directly from `skills/*.md` (single source of truth).
pub const BUILTIN_SKILLS: &[AgentSkill] = &[
    AgentSkill {
        id: md_field(PACKS_MD, "id"),
        title: md_field(PACKS_MD, "name"),
        summary: md_field(PACKS_MD, "summary"),
        aliases: &[],
        triggers: &[
            "stage form",
            "stage packs",
            "chemistry diagram",
            "molecule diagram",
            "kubernetes diagram",
            "shader wave",
            "study quiz",
            "kinetic animation",
            "motion explainer",
            "2.5d stack",
            "cross section",
            "solid geometry",
            "volume of revolution",
            "3d cutaway",
            "phyllotaxis",
        ],
        instructions: md_body(PACKS_MD),
    },
    AgentSkill {
        id: md_field(SOUND_MD, "id"),
        title: md_field(SOUND_MD, "name"),
        summary: md_field(SOUND_MD, "summary"),
        aliases: &[],
        triggers: &[
            "strudel",
            "rhythm pattern",
            "earcon",
            "word anchor",
            "haptic motif",
            "reactive visual",
            "beat synced",
        ],
        instructions: md_body(SOUND_MD),
    },
    AgentSkill {
        id: md_field(KIT_MD, "id"),
        title: md_field(KIT_MD, "name"),
        summary: md_field(KIT_MD, "summary"),
        aliases: &["learning-game", "interactive-lab", "visual-explainer", "lesson"],
        triggers: &[
            "study kit",
            "html lesson",
            "video game",
            "arcade",
            "mini-game",
            "minigame",
            "boss battle",
            "interactive lab",
            "visualize",
            "phyllotaxis",
            "kinetic",
            "2.5d",
            "volume of revolution",
            "cross-section",
            "teach me",
        ],
        instructions: md_body(KIT_MD),
    },
    AgentSkill {
        id: md_field(COACH_MD, "id"),
        title: md_field(COACH_MD, "name"),
        summary: md_field(COACH_MD, "summary"),
        aliases: &["socratic-coach", "teach-back"],
        triggers: &[
            "/teach-back",
            "teach-back",
            "teach back",
            "coach me",
            "quiz me",
            "drill me",
            "socratic",
            "check my reasoning",
        ],
        instructions: md_body(COACH_MD),
    },
    AgentSkill {
        id: md_field(MATERIAL_MD, "id"),
        title: md_field(MATERIAL_MD, "name"),
        summary: md_field(MATERIAL_MD, "summary"),
        aliases: &["slide-to-lesson"],
        triggers: &[
            "these slides",
            "my slides",
            "lecture slides",
            "uploaded slides",
            "cast snapshots",
            "these notes",
            "lecture notes",
            "this pdf",
            "these pdfs",
        ],
        instructions: md_body(MATERIAL_MD),
    },
    AgentSkill {
        id: md_field(SLIDESHOW_MD, "id"),
        title: md_field(SLIDESHOW_MD, "name"),
        summary: md_field(SLIDESHOW_MD, "summary"),
        aliases: &["deck", "slides"],
        triggers: &[
            "slideshow",
            "slide show",
            "slide deck",
            "make slides",
            "build slides",
            "create slides",
            "presentation",
            "keynote",
            "powerpoint",
        ],
        instructions: md_body(SLIDESHOW_MD),
    },
    AgentSkill {
        id: md_field(MATH_LAB_MD, "id"),
        title: md_field(MATH_LAB_MD, "name"),
        summary: md_field(MATH_LAB_MD, "summary"),
        aliases: &[
            "matrix-lab",
            "calc-lab",
        ],
        triggers: &[
            "math lab",
            "eigenvalue",
            "eigenvalues",
            "eigenvector",
            "matrix decomposition",
            "lu decomposition",
            "gram-schmidt",
            "svd",
            "cholesky",
            "linear transformation",
            "riemann sum",
            "newton's method",
            "gradient descent",
        ],
        instructions: md_body(MATH_LAB_MD),
    },
];

/// Every built-in playbook, in deterministic index order.
pub fn all_skills() -> &'static [AgentSkill] {
    BUILTIN_SKILLS
}

/// Resolve a built-in playbook by canonical ID, slugified ID, or alias.
pub fn find_skill(id: &str) -> Option<&'static AgentSkill> {
    let wanted = id.trim();
    if wanted.is_empty() {
        return None;
    }
    let wanted_slug = slugify_skill_id(wanted);
    if let Some(hit) = BUILTIN_SKILLS.iter().find(|s| {
        s.id.eq_ignore_ascii_case(wanted)
            || (!wanted_slug.is_empty() && slugify_skill_id(s.id) == wanted_slug)
    }) {
        return Some(hit);
    }
    BUILTIN_SKILLS.iter().find(|s| {
        s.aliases.iter().any(|alias| {
            alias.eq_ignore_ascii_case(wanted)
                || (!wanted_slug.is_empty() && slugify_skill_id(alias) == wanted_slug)
        })
    })
}

/// `phrase` occurs in `haystack` (already lowercase) with no letter or digit glued to either end.
fn contains_phrase(haystack: &str, phrase: &str) -> bool {
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    haystack.match_indices(phrase).any(|(at, _)| {
        !word(haystack[..at].chars().next_back()) && !word(haystack[at + phrase.len()..].chars().next())
    })
}

/// Match a message against the built-in playbooks (ranked by distinct whole-word trigger hits,
/// capped at [`MAX_ACTIVE_SKILLS`] and [`MAX_ACTIVE_SKILL_CHARS`]).
pub fn match_skills(message: &str) -> Vec<&'static AgentSkill> {
    let text = message.to_lowercase();
    let text = text.replace(['\u{2019}', '\u{2018}'], "'");
    let mut scored: Vec<(usize, usize, &'static AgentSkill)> = BUILTIN_SKILLS
        .iter()
        .enumerate()
        .filter_map(|(order, skill)| {
            let hits = skill.triggers.iter().filter(|t| contains_phrase(&text, t)).count();
            (hits > 0).then_some((hits, order, skill))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut budget = MAX_ACTIVE_SKILL_CHARS;
    let mut active = Vec::new();
    for (_, _, skill) in scored {
        if active.len() == MAX_ACTIVE_SKILLS || skill.instructions.len() > budget {
            continue;
        }
        budget -= skill.instructions.len();
        active.push(skill);
    }
    active
}

/// Append the built-in skill index (thin wrapper over [`SkillRegistry::push_skill_index`]).
pub fn push_skill_index(prompt: &mut String) {
    SkillRegistry::builtin().push_skill_index(prompt);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sanitizer::normalize_and_validate_study_kit;

    #[test]
    fn builtin_skills_match_embedded_markdown_files_with_zero_drift() {
        let registry = SkillRegistry::builtin();
        assert_eq!(BUILTIN_SKILLS.len(), BUILTIN_MARKDOWN_SOURCES.len());
        assert_eq!(registry.all().len(), BUILTIN_SKILLS.len());

        for (agent, spec) in BUILTIN_SKILLS.iter().zip(registry.all().iter()) {
            assert_eq!(agent.id, spec.id, "id drift for {}", agent.id);
            assert_eq!(agent.title, spec.title, "title drift for {}", agent.id);
            assert_eq!(agent.summary, spec.summary, "summary drift for {}", agent.id);
            assert_eq!(agent.instructions, spec.instructions, "body drift for {}", agent.id);
            let agent_aliases: Vec<&str> = agent.aliases.to_vec();
            let spec_aliases: Vec<&str> = spec.aliases.iter().map(String::as_str).collect();
            assert_eq!(agent_aliases, spec_aliases, "aliases drift for {}", agent.id);
            let agent_triggers: Vec<&str> = agent.triggers.to_vec();
            let spec_triggers: Vec<&str> = spec.triggers.iter().map(String::as_str).collect();
            assert_eq!(agent_triggers, spec_triggers, "triggers drift for {}", agent.id);
        }
    }

    #[test]
    fn ids_and_aliases_are_unique_triggers_lowercase_and_kit_examples_validate() {
        let mut seen = std::collections::HashSet::new();
        for skill in BUILTIN_SKILLS {
            assert!(seen.insert(skill.id), "duplicate skill id {}", skill.id);
            for alias in skill.aliases {
                assert!(seen.insert(*alias), "duplicate alias {alias}");
            }
            for trigger in skill.triggers {
                assert_eq!(*trigger, trigger.to_lowercase(), "{}: {trigger}", skill.id);
            }
            assert!(!skill.summary.contains('\n'), "{}: summary must be one line", skill.id);
            assert!(
                skill.instructions.chars().count() <= MAX_HOT_SKILL_INSTRUCTIONS_CHARS,
                "{}: {} chars exceeds {}",
                skill.id,
                skill.instructions.chars().count(),
                MAX_HOT_SKILL_INSTRUCTIONS_CHARS
            );
        }

        // Legacy IDs resolve cleanly to their canonical playbooks.
        for (alias, canonical) in [
            ("socratic-coach", "coach"),
            ("socratic_coach", "coach"),
            ("teach-back", "coach"),
            ("visual-explainer", "kit"),
            ("visual_explainer", "kit"),
            ("learning-game", "kit"),
            ("interactive-lab", "kit"),
            ("lesson", "kit"),
            ("slide-to-lesson", "material"),
            ("deck", "slideshow"),
        ] {
            assert_eq!(find_skill(alias).map(|s| s.id), Some(canonical), "find_skill({alias})");
            assert_eq!(
                SkillRegistry::builtin().find(alias).map(|s| s.id.as_str()),
                Some(canonical),
                "registry.find({alias})"
            );
        }

        // Every canonical Study Kit example in skills/kit.md validates clean and unchanged.
        let kit = find_skill("kit").expect("kit playbook");
        let mut checked = 0;
        for tag in ["didactum-quiz", "didactum-flashcards", "didactum-stepper", "didactum-plot"] {
            let line = kit
                .instructions
                .lines()
                .find(|l| l.starts_with(&format!("<{tag}")))
                .unwrap_or_else(|| panic!("no canonical {tag} example in skills/kit.md"));
            let report = normalize_and_validate_study_kit(line);
            assert!(report.errors.is_empty(), "{tag}: {:?}", report.errors);
            assert!(report.warnings.is_empty(), "{tag}: {:?}", report.warnings);
            checked += 1;
        }
        assert_eq!(checked, 4);
    }

    #[test]
    fn whole_words_only() {
        assert!(contains_phrase("make a slideshow, please", "slideshow"));
        assert!(!contains_phrase("the deckhand", "deck"));
        assert!(!contains_phrase("a sundeck", "deck"));
        assert!(match_skills("Tell me about decking boards").is_empty());
        assert!(match_skills("What is 7 times 8?").is_empty());
        assert!(match_skills("Explain photosynthesis").is_empty());
    }

    #[test]
    fn layered_registry_loads_hot_markdown_skills_respects_bounds_and_kiosk_gate() {
        let dir = std::env::temp_dir().join(format!("didactum-hot-skills-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp skills dir");

        // Valid skill with inline trigger array and alias.
        std::fs::write(
            dir.join("01-lab-report.md"),
            "---\nname: Lab Report Coach\nsummary: Guides experimental design and error bars\naliases: [error-bars]\ntriggers: [lab report, error bars, uncertainty propagation]\n---\nLAB REPORT CRAFT\n- State hypothesis, apparatus, uncertainty propagation, and residuals.\n",
        )
        .expect("write lab-report");

        // Valid on-demand skill with YAML list triggers.
        std::fs::write(
            dir.join("02-code-trace.md"),
            "---\nid: code-tracer\nname: Code Tracer\nsummary: Walks through state tables line by line\ntriggers:\n  - trace this code\n  - dry run\n---\nCODE TRACE CRAFT\n- Show a variable state table before running.\n",
        )
        .expect("write code-trace");

        // Oversized skill (> MAX_HOT_SKILL_FILE_BYTES) must be rejected.
        let huge_body = "x".repeat(MAX_HOT_SKILL_FILE_BYTES + 128);
        std::fs::write(
            dir.join("03-too-big.md"),
            format!("---\nname: Huge\nsummary: Too big\ntriggers: [huge]\n---\n{huge_body}\n"),
        )
        .expect("write too-big");

        // Untrusted directory in Kiosk Mode MUST be ignored.
        let kiosk_untrusted = SkillRegistry::load_layered(Some(&dir), false, true);
        assert_eq!(kiosk_untrusted.all().len(), BUILTIN_SKILLS.len());
        assert!(kiosk_untrusted.find("01-lab-report").is_none());

        // Verified hot bundle directory loads even in Kiosk Mode, keeping built-ins first.
        let verified = SkillRegistry::load_layered(Some(&dir), true, true);
        let ids: Vec<&str> = verified.all().iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            &ids[..BUILTIN_SKILLS.len()],
            &["packs", "sound", "kit", "coach", "material", "slideshow", "math-lab"],
            "built-in playbooks must stay first in deterministic order"
        );
        assert_eq!(&ids[BUILTIN_SKILLS.len()..], &["01-lab-report", "code-tracer"]);
        assert!(verified.find("03-too-big").is_none(), "oversized file must be rejected");
        assert_eq!(verified.find("error-bars").map(|s| s.id.as_str()), Some("01-lab-report"));

        let matched = verified.match_message("Help me write my lab report with error bars");
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].id, "01-lab-report");

        let matched2 = verified.match_message("Let's dry run this loop");
        assert_eq!(matched2.len(), 1);
        assert_eq!(matched2[0].id, "code-tracer");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repo_skills_directory_is_single_source_of_truth_and_loads_cleanly() {
        let skills_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
        assert!(skills_dir.is_dir(), "repo skills/ directory must exist at {}", skills_dir.display());

        let md_files: Vec<String> = std::fs::read_dir(&skills_dir)
            .expect("read repo skills/")
            .filter_map(Result::ok)
            .filter_map(|e| {
                let p = e.path();
                let ext = p.extension().and_then(|s| s.to_str())?;
                ext.eq_ignore_ascii_case("md").then(|| {
                    p.file_name()
                        .expect("file name")
                        .to_string_lossy()
                        .into_owned()
                })
            })
            .filter(|name| name != "teach.md")
            .collect();
        assert_eq!(md_files.len(), BUILTIN_SKILLS.len(), "every repo skills/*.md file must be compiled in: {md_files:?}");

        let registry = SkillRegistry::load_layered(Some(&skills_dir), true, false);
        let overlaid: Vec<&SkillSpec> = registry.all().iter().filter(|s| !s.is_builtin).collect();
        assert_eq!(
            overlaid.len(),
            md_files.len(),
            "every skills/*.md file must parse and overlay cleanly without duplicates"
        );
        assert_eq!(registry.all().len(), BUILTIN_SKILLS.len());

        for expected_id in ["packs", "sound", "kit", "coach", "material", "slideshow", "math-lab"] {
            let spec = registry
                .find(expected_id)
                .unwrap_or_else(|| panic!("expected playbook '{expected_id}' to be loaded"));
            assert!(!spec.is_builtin, "expected '{expected_id}' overlay from skills/*.md");
            let builtin = find_skill(expected_id).expect("builtin skill");
            assert_eq!(spec.instructions, builtin.instructions, "disk and compiled-in copy must be identical");
        }
    }
}
