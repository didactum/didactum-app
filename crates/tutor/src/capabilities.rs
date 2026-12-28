//! What a lesson can be built from. One registry covers the Study Kit elements and the Stage
//! forms, so the tutor can ask for a blend, the builder gets the syntax for exactly that blend,
//! and the last few lessons can be told apart by what they used.

use protocol::markup::{attr_value, parse_attrs, raw_element_bounds};
use protocol::types::ExplainerKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::sanitizer::for_each_start_tag;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Visual,
    Simulation,
    Interactive,
    Audio,
    Practice,
}

/// One thing a lesson or a board can be made of.
#[derive(Debug, Clone, Copy)]
pub struct Capability {
    pub id: &'static str,
    pub category: Category,
    pub supported_in_lesson: bool,
    pub supported_in_stage: bool,
    /// Ids from [`DOMAINS`].
    pub best_for_domains: &'static [&'static str],
    /// The least markup that renders. Empty until the capability ships.
    pub lesson_snippet: &'static str,
}

/// A Stage form as a lesson carries it. The sanitizer compiles the script when the page is saved.
macro_rules! form_snippet {
    ($id:literal, $body:literal) => {
        concat!(
            "<didactum-stage><script type=\"text/x-didactum-form\">\n@", $id, "\n", $body,
            "\n@end\n</script></didactum-stage>"
        )
    };
}

/// An element or form that is planned: known by name, never offered, never counted.
const fn planned(id: &'static str, category: Category, best_for_domains: &'static [&'static str]) -> Capability {
    Capability {
        id,
        category,
        supported_in_lesson: false,
        supported_in_stage: false,
        best_for_domains,
        lesson_snippet: "",
    }
}

const fn ready(
    id: &'static str,
    category: Category,
    supported_in_stage: bool,
    best_for_domains: &'static [&'static str],
    lesson_snippet: &'static str,
) -> Capability {
    Capability { id, category, supported_in_lesson: true, supported_in_stage, best_for_domains, lesson_snippet }
}

pub const CAPABILITIES: &[Capability] = &[
    ready("kinetic", Category::Visual, true, &["physics", "math", "biology"],
        r##"<didactum-kinetic><script type="application/json">{"bg":"theme","view":[480,270],"sliders":[{"name":"ang","min":130,"max":145,"value":137.5,"label":"Angle"}],"shapes":[{"id":"d","kind":"circle","r":4.5,"fill":"#f59e0b"}],"repeats":[{"id":"s","source":"d","count":140,"layout":"spiral","angleDeg":137.5,"spacing":8}],"motions":[{"target":"s","kind":"pulse","every":4,"to":1.18,"ease":"sine"}],"reacts":[{"target":"s","on":"slider","slider":"ang","doKind":"angle"}]}</script></didactum-kinetic>"##),
    ready("stack", Category::Visual, true, &["math", "engineering", "biology"],
        r##"<didactum-stack><script type="application/json">{"bg":"theme","view":[420,320],"angle":35,"tilt":0.55,"step":6,"explode":0.15,"depthShade":true,"revolve":{"expr":"sqrt(x)","from":0,"to":4,"slices":16,"color":"#38bdf8"},"slices":[]}</script></didactum-stack>"##),
    ready("lab", Category::Simulation, false, &["physics", "engineering", "chemistry", "cs"],
        r#"<didactum-lab type="physics"><script type="application/json">{"title":"Launch","params":{"v":{"min":1,"max":9,"value":4,"label":"Speed"}},"x":"v*t","y":"v*t-4.9*t^2","duration":2,"sabotage":[{"part":"y","with":"v*t","why":"Gravity is missing."}]}</script></didactum-lab>"#),
    ready("plot", Category::Simulation, true, &["math", "physics", "economics"],
        r#"<didactum-plot data-fn="a*sin(b*x)" data-params='{"a":{"min":0,"max":5,"value":1},"b":{"min":0.5,"max":4,"value":1}}' data-xmin="-6.28" data-xmax="6.28"></didactum-plot>"#),
    ready("stepper", Category::Interactive, false, &["math", "biology", "history", "cs"],
        r#"<didactum-stepper><section data-title="Set up">Given.</section><section data-title="Solve">Algebra.</section></didactum-stepper>"#),
    ready("solve", Category::Practice, false, &["math", "physics", "chemistry"],
        r#"<didactum-solve data-answer="3.14" data-tolerance="0.01" data-hint="C/d" data-traps='{"3.1":"Hundredths?"}'>Pi?</didactum-solve>"#),
    ready("perspectives", Category::Interactive, false, &["history", "economics", "language"],
        r#"<didactum-perspectives><section data-label="Intuition">...</section><section data-label="Formal">...</section></didactum-perspectives>"#),
    ready("game", Category::Interactive, false, &["math", "cs", "language"],
        r#"<section class="dk-wide dk-lab dk-game"><div class="dk-game-hud"><span class="dk-stat">Score <b id="score">0</b></span></div><canvas class="dk-canvas" tabindex="0"></canvas></section><script>/* requestAnimationFrame loop, keys + pointer, colours from --dk-* */</script>"#),
    ready("quiz", Category::Practice, true, &["biology", "history", "language"],
        r#"<didactum-quiz><script type="application/json">[{"q":"Slope of x(t)?","options":["Velocity","Mass"],"answer":0,"explanation":"Rise over run.","concept":"velocity"}]</script></didactum-quiz>"#),
    ready("flashcards", Category::Practice, false, &["language", "biology", "history"],
        r#"<didactum-flashcards><script type="application/json">[{"front":"d/dx sin(x)","back":"cos(x)","hint":"Slope at 0."}]</script></didactum-flashcards>"#),
    ready("scratchpad", Category::Practice, false, &["math", "language", "history"],
        r#"<didactum-scratchpad data-prompt="Check my reasoning?"></didactum-scratchpad>"#),
    ready("svg", Category::Visual, true, &["biology", "engineering", "history"],
        r#"<figure><svg viewBox="0 0 480 270" role="img" aria-label="What it shows"><circle cx="240" cy="135" r="60" fill="none" stroke="var(--dk-accent)" stroke-width="3"/><text x="240" y="225" text-anchor="middle" fill="var(--dk-fg)">Label</text></svg></figure>"#),
    ready("chem.molecule", Category::Visual, true, &["chemistry", "biology"],
        form_snippet!("chem.molecule", "atom o O\natom h1 H\natom h2 H\nbond o h1\nbond o h2")),
    ready("shader.wave", Category::Simulation, true, &["waves", "physics"],
        form_snippet!("shader.wave", "k = 6\nw = 2\nfield sin(k*x - w*t) + sin(k*y - w*t)")),
    ready("audio.strudel", Category::Audio, true, &["music", "waves"],
        form_snippet!("audio.strudel", "note \"c4 e4 g4 c5\" cycle:1600")),
    ready("haptics.motif", Category::Audio, true, &["music", "waves"],
        form_snippet!("haptics.motif", "feel:heavy 0\nfeel:detent 250\nfeel:snap 500")),
    ready("mermaid", Category::Visual, true, &["cs", "systems", "history"],
        form_snippet!("mermaid", "flowchart LR\n  A[Request] --> B[Queue]\n  B --> C[Worker]")),
    ready("arch.k8s", Category::Visual, true, &["systems"],
        form_snippet!("arch.k8s", "deploy web x3\nsvc web-svc -> web\ningress shop.example -> web-svc\nfail web")),
    ready("motion", Category::Visual, true, &["physics", "biology", "history"],
        form_snippet!("motion", "step 0 \"Let go\"\nstep 2 \"Land\"\nline floor 40,232 440,232 color:muted\ncircle ball 90,50 r:14\ntext law 300,90 \"Speed grows with time\" size:20\nanim ball y 0.6..2 218 ease:easeIn\nanim law opacity 2..2.6 0->1")),
    ready("math-lab", Category::Simulation, true, &["math"],
        form_snippet!("math.lab", "# one of: lu|qr|eigen|svd|cholesky 2 1; 1 2 · riemann x^2 from 0 to 2 n 8 · newton x^2-2 from 1 · descent x^2+3*y^2 from -2 1.5 lr 0.1\ntransform 2 1; 1 2")),
    ready("cutaway", Category::Visual, true, &["engineering", "biology", "physics"],
        form_snippet!("cutaway", "shell case cylinder r:1 h:2 wall:0.1 \"Casing\"\npart rotor cylinder r:0.6 h:1.2 color:copper \"Rotor\" note:\"Turns with the shaft\"\npart shaft cylinder r:0.12 h:3 color:steel \"Shaft\"\nturn rotor,shaft\ncut z at:0")),
    ready("sculpt", Category::Visual, true, &["math", "engineering", "biology", "chemistry"],
        form_snippet!("sculpt", "box block size:2,1,2\ncylinder bore r:0.5 h:2\nsubtract part block bore label:\"Bored block\"\nslice normal:(1,0,0) at:0\nunits cm")),
];

pub fn capability(id: &str) -> Option<&'static Capability> {
    CAPABILITIES.iter().find(|c| c.id == id)
}

/// The shape a lesson opens and moves in, with what that asks of the builder.
pub const ARCHETYPES: &[(&str, &str)] = &[
    ("dissection", "take one real thing apart, layer by layer, and put it back"),
    ("simulation", "open on a rig they run; the rule comes out of what it does"),
    ("visual-story", "one image that changes scene by scene; each scene causes the next"),
    ("guided-proof", "each step is theirs to justify before the next one shows"),
    ("playable-challenge", "a game they can only win by using the idea"),
    ("contrast-lab", "two cases side by side, one difference, opposite outcomes"),
    ("field-guide", "how to tell the kinds apart, then name unseen ones"),
    ("audio-visual", "hear it and see it at once; one control moves both"),
];

/// Blends that hold together: something to look at or run, something that explains, something
/// that asks. `(archetype, elements, domains)`; the first element carries the lesson.
const BLENDS: &[(&str, &[&str], &[&str])] = &[
    ("simulation", &["lab", "plot", "solve"], &["physics", "engineering"]),
    ("dissection", &["cutaway", "stepper", "quiz"], &["engineering", "biology", "physics"]),
    ("dissection", &["svg", "stepper", "quiz"], &["biology", "engineering", "history"]),
    ("contrast-lab", &["plot", "perspectives", "quiz"], &["economics", "math"]),
    ("playable-challenge", &["game", "stepper", "solve"], &["math", "cs", "language"]),
    ("visual-story", &["kinetic", "perspectives", "scratchpad"], &["physics", "biology", "history"]),
    ("guided-proof", &["stepper", "plot", "solve"], &["math", "physics"]),
    ("field-guide", &["svg", "flashcards", "quiz"], &["biology", "language", "history"]),
    ("audio-visual", &["shader.wave", "audio.strudel", "quiz"], &["waves", "physics", "music"]),
    ("dissection", &["stack", "stepper", "solve"], &["math", "engineering", "biology"]),
    ("dissection", &["sculpt", "stepper", "solve"], &["math", "engineering"]),
    ("visual-story", &["mermaid", "perspectives", "quiz"], &["history", "economics", "systems"]),
    ("simulation", &["kinetic", "stepper", "solve"], &["math", "physics", "biology"]),
    ("contrast-lab", &["lab", "perspectives", "scratchpad"], &["chemistry", "physics", "engineering", "cs"]),
    ("guided-proof", &["mermaid", "stepper", "scratchpad"], &["cs", "systems"]),
    ("field-guide", &["chem.molecule", "flashcards", "solve"], &["chemistry", "biology"]),
    ("dissection", &["arch.k8s", "stepper", "quiz"], &["systems"]),
    ("audio-visual", &["audio.strudel", "plot", "scratchpad"], &["music", "waves"]),
    ("visual-story", &["motion", "perspectives", "quiz"], &["physics", "biology", "history"]),
    ("simulation", &["motion", "plot", "solve"], &["physics", "engineering"]),
    ("simulation", &["math-lab", "stepper", "solve"], &["math"]),
];

/// Word beginnings in a subject's name, and the domains they mean.
const DOMAINS: &[(&str, &[&str])] = &[
    ("math", &["math"]),
    ("algebra", &["math"]),
    ("calculus", &["math"]),
    ("geometr", &["math"]),
    ("statistic", &["math"]),
    ("physic", &["physics", "waves"]),
    ("engineer", &["engineering", "physics"]),
    ("bio", &["biology"]),
    ("anatom", &["biology"]),
    ("medic", &["biology"]),
    ("nurs", &["biology"]),
    ("chem", &["chemistry"]),
    ("wave", &["waves"]),
    ("acoustic", &["waves"]),
    ("music", &["music", "waves"]),
    ("histor", &["history"]),
    ("geograph", &["history"]),
    ("econom", &["economics"]),
    ("business", &["economics"]),
    ("financ", &["economics"]),
    ("comput", &["cs", "systems"]),
    ("program", &["cs"]),
    ("software", &["cs", "systems"]),
    ("network", &["systems"]),
    ("language", &["language"]),
    ("literature", &["language"]),
    ("english", &["language"]),
];

fn domains_of(subject: Option<&str>) -> Vec<&'static str> {
    let subject = subject.unwrap_or_default().to_lowercase();
    let mut found = Vec::new();
    for word in subject.split(|c: char| !c.is_alphanumeric()) {
        for (_, domains) in DOMAINS.iter().filter(|(stem, _)| word.starts_with(stem)) {
            found.extend_from_slice(domains);
        }
    }
    found
}

/// The registry id a detected modality or a model's spelling stands for.
fn canonical(raw: &str) -> String {
    let id = raw.trim().to_ascii_lowercase();
    let id = id.trim_start_matches('@').trim_start_matches("didactum-");
    match id {
        "canvas-game" => "game",
        "study.quiz" => "quiz",
        "molecule" => "chem.molecule",
        "wave" => "shader.wave",
        "audio" => "audio.strudel",
        "haptics" => "haptics.motif",
        "k8s" => "arch.k8s",
        "math.lab" | "math_lab" => "math-lab",
        other => other,
    }
    .to_string()
}

/// The most elements one blend keeps.
pub const MAX_BLEND: usize = 3;

/// The `blend` a `make` asked for: registry ids a lesson can carry, no repeats, at most three.
/// A name nothing answers to is dropped; it is a wish, not a reason to refuse.
pub fn parse_blend(raw: Option<&Value>) -> Vec<String> {
    let named: Vec<String> = match raw {
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).map(canonical).collect(),
        Some(Value::String(text)) => text.split([',', '+']).map(canonical).collect(),
        _ => Vec::new(),
    };
    let mut blend: Vec<String> = Vec::new();
    for id in named {
        if capability(&id).is_some_and(|c| c.supported_in_lesson) && !blend.contains(&id) {
            blend.push(id);
        }
    }
    blend.truncate(MAX_BLEND);
    blend
}

/// The `archetype` a `make` asked for, if it is one.
pub fn parse_archetype(raw: Option<&Value>) -> Option<String> {
    let wanted = raw?.as_str()?.trim().to_ascii_lowercase().replace([' ', '_'], "-");
    ARCHETYPES.iter().find(|(id, _)| *id == wanted).map(|(id, _)| id.to_string())
}

/// What a saved or drafted page is made of, in page order: registry ids, plus `canvas-game`,
/// `canvas`, `controls` (hand-written inputs), `image`, `slides`, `test` and `board`.
pub fn detect_modalities(kind: &str, html: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut add = |id: &str| {
        if !found.iter().any(|f| f == id) {
            found.push(id.to_string());
        }
    };
    let (mut controls, mut scripted) = (false, false);
    for_each_start_tag(html, |_, tag_end, name, raw_attrs| {
        let attrs = parse_attrs(raw_attrs);
        if attr_value(&attrs, &["class"])
            .is_some_and(|c| c.split_whitespace().any(|c| c == "dk-game" || c.starts_with("dk-game-")))
        {
            add("canvas-game");
        }
        match name {
            "svg" => add("svg"),
            "canvas" => add("canvas"),
            "img" | "picture" | "video" => add("image"),
            "input" | "button" | "select" | "textarea" => controls = true,
            "didactum-deck" => add("slides"),
            "didactum-test" => add("test"),
            "script" => {
                let body = &html[tag_end..raw_element_bounds(html, tag_end, "script").0];
                match attr_value(&attrs, &["type"]).unwrap_or_default() {
                    FORM_SCRIPT => forms_in(body).iter().for_each(|f| add(f)),
                    "" | "module" | "text/javascript" => {
                        scripted = true;
                        if body.contains("createElement('canvas'") || body.contains("createElement(\"canvas\"") {
                            add("canvas");
                        }
                        if body.contains("createElementNS(") {
                            add("svg");
                        }
                    }
                    _ => {}
                }
            }
            _ => {
                if let Some(c) = name.strip_prefix("didactum-").and_then(capability) {
                    if c.supported_in_lesson {
                        add(c.id);
                    }
                }
            }
        }
    });
    if let Some(source) = stage::page::extract_stage_source(html) {
        forms_in(&source).iter().for_each(|f| add(f));
    }
    match kind {
        "slideshow" => add("slides"),
        "quiz" | "test" | "flashcards" => add(kind),
        _ => {}
    }
    let game = found.iter().any(|f| f == "canvas-game");
    if game {
        found.retain(|f| f != "canvas");
    } else if controls && scripted {
        found.push("controls".to_string());
    }
    found
}

/// The script type a Stage form carries inside a lesson.
pub(crate) const FORM_SCRIPT: &str = "text/x-didactum-form";

/// The forms a Stage script switches to; a script that never does is a plain board.
fn forms_in(source: &str) -> Vec<&'static str> {
    let mut forms = Vec::new();
    for line in source.lines() {
        let Some(id) = line.trim().strip_prefix('@').and_then(|l| l.split_whitespace().next()) else {
            continue;
        };
        if let Some(c) = capability(&canonical(id)).filter(|c| c.supported_in_stage) {
            forms.push(c.id);
        }
    }
    if forms.is_empty() {
        forms.push("board");
    }
    forms
}

/// The shape a finished artifact most likely has, read from what it is made of.
fn archetype_of(kind: &str, modalities: &[String]) -> Option<&'static str> {
    let has = |id: &str| modalities.iter().any(|m| canonical(m) == id);
    Some(match () {
        () if has("game") => "playable-challenge",
        () if has("audio.strudel") || has("haptics.motif") => "audio-visual",
        () if has("perspectives") && (has("lab") || has("plot")) => "contrast-lab",
        () if has("lab") || has("math-lab") || has("shader.wave") => "simulation",
        () if has("stepper") && (has("svg") || has("stack") || has("cutaway") || has("sculpt") || has("arch.k8s")) => "dissection",
        () if has("flashcards") && kind != "flashcards" => "field-guide",
        () if has("kinetic") && has("stepper") => "simulation",
        () if has("stepper") && (has("solve") || has("scratchpad")) => "guided-proof",
        () if has("kinetic") || has("motion") || has("mermaid") || kind == "slideshow" => "visual-story",
        () if has("plot") || has("canvas") || has("controls") => "simulation",
        () => return None,
    })
}

/// One of the last few lessons, as the next one should differ from it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RecentFormat {
    pub title: String,
    pub kind: String,
    pub archetype: Option<String>,
    pub modalities: Vec<String>,
}

impl RecentFormat {
    pub fn read(title: &str, kind: ExplainerKind, html: &str) -> Self {
        let kind = kind.as_str();
        let modalities = detect_modalities(kind, html);
        Self {
            title: title.to_string(),
            kind: kind.to_string(),
            archetype: archetype_of(kind, &modalities).map(str::to_string),
            modalities,
        }
    }

    /// Whether artifacts of this kind have a shape to vary. A quiz is always a quiz.
    pub fn varies(kind: ExplainerKind) -> bool {
        matches!(
            kind,
            ExplainerKind::Lesson
                | ExplainerKind::Explainer
                | ExplainerKind::Notebook
                | ExplainerKind::Slideshow
                | ExplainerKind::Board
        )
    }
}

/// How many recent lessons are remembered.
pub const MAX_RECENT_FORMATS: usize = 4;
/// The most bytes `[RECENT FORMATS]` may take of a turn.
pub const RECENT_FORMATS_MAX_BYTES: usize = 220;

/// The `[RECENT FORMATS]` block, newest first. Detail goes before a lesson does, so three or four
/// lessons always fit.
pub fn recent_formats_block(recent: &[RecentFormat]) -> String {
    let recent = &recent[..recent.len().min(MAX_RECENT_FORMATS)];
    let render = |lessons: &[RecentFormat], elements: usize, shapes: usize| {
        let lines: Vec<String> = lessons
            .iter()
            .enumerate()
            .map(|(at, f)| {
                let shape = f.archetype.as_deref().filter(|_| at < shapes).map(|a| format!(" {a}")).unwrap_or_default();
                let used: Vec<&str> = f.modalities.iter().take(elements).map(String::as_str).collect();
                let used = if used.is_empty() { "text".to_string() } else { used.join("+") };
                format!("{}{shape}: {used}", f.kind)
            })
            .collect();
        format!(
            "\n[RECENT FORMATS]\n{}\nOpen differently, repeat no combo above, blend 2-3 that fit.\n",
            lines.join("; ")
        )
    };
    if recent.is_empty() {
        return String::new();
    }
    for count in (1..=recent.len()).rev() {
        for (elements, shapes) in [(3, 4), (3, 2), (2, 2), (2, 1), (2, 0), (1, 0)] {
            let block = render(&recent[..count], elements, shapes);
            if block.len() <= RECENT_FORMATS_MAX_BYTES {
                return block;
            }
        }
    }
    String::new()
}

/// Two or three blends that look unlike the last lessons and unlike each other, best first.
/// `recent_modalities` is newest first; none of the last four combinations comes back.
pub fn suggest_fresh_blends(
    recent_modalities: &[Vec<String>],
    subject: Option<&str>,
) -> Vec<(&'static str, Vec<&'static str>)> {
    let mut picked: Vec<(&'static str, Vec<&'static str>)> = Vec::new();
    for (archetype, blend) in ranked_blends(recent_modalities, subject) {
        if picked.iter().all(|(a, b)| *a != archetype && b[0] != blend[0]) {
            picked.push((archetype, blend.to_vec()));
        }
        if picked.len() == 3 {
            break;
        }
    }
    picked
}

fn ranked_blends(
    recent_modalities: &[Vec<String>],
    subject: Option<&str>,
) -> Vec<(&'static str, &'static [&'static str])> {
    let domains = domains_of(subject);
    let recent: Vec<Vec<String>> = recent_modalities
        .iter()
        .take(MAX_RECENT_FORMATS)
        .map(|used| used.iter().map(|m| canonical(m)).collect())
        .collect();
    let mut scored: Vec<(i32, &'static str, &'static [&'static str])> = BLENDS
        .iter()
        // A lesson that held all of a blend already was that blend.
        .filter(|(_, blend, _)| !recent.iter().any(|used| blend.iter().all(|id| used.iter().any(|u| u == id))))
        .map(|(archetype, blend, fits)| {
            let mut score = if fits.iter().any(|d| domains.contains(d)) { 12 } else { 0 };
            for (age, used) in recent.iter().enumerate() {
                let weight = (MAX_RECENT_FORMATS - age) as i32;
                for (at, id) in blend.iter().enumerate() {
                    if used.iter().any(|u| u == id) {
                        // The element that carries the lesson is the one they would recognise.
                        score -= weight * if at == 0 { 3 } else { 1 };
                    }
                }
            }
            (score, *archetype, *blend)
        })
        .collect();
    scored.sort_by_key(|(score, ..)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(_, archetype, blend)| (archetype, blend)).collect()
}

/// The direction a builder works from: what the tutor asked for, or the freshest blend that fits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Direction {
    pub archetype: Option<String>,
    pub blend: Vec<String>,
}

pub fn direction(
    archetype: Option<&str>,
    blend: &[String],
    recent: &[RecentFormat],
    subject: Option<&str>,
) -> Direction {
    if !blend.is_empty() {
        return Direction { archetype: archetype.map(str::to_string), blend: blend.to_vec() };
    }
    let used: Vec<Vec<String>> = recent.iter().map(|f| f.modalities.clone()).collect();
    let ranked = ranked_blends(&used, subject);
    let pick = match archetype {
        // A shape that was asked for wins over freshness.
        Some(wanted) => ranked.iter().copied().find(|(a, _)| *a == wanted).or_else(|| {
            BLENDS.iter().find(|(a, ..)| *a == wanted).map(|(a, b, _)| (*a, *b))
        }),
        None => ranked.first().copied(),
    };
    Direction {
        archetype: archetype.or(pick.map(|(a, _)| a)).map(str::to_string),
        blend: pick.map(|(_, b)| b.iter().map(|id| id.to_string()).collect()).unwrap_or_default(),
    }
}

/// How much a lesson's richness is still insisted on. Each refusal asks for less, so a builder
/// that cannot do better still saves its lesson.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Richness {
    /// The blend that was asked for, and never bare text.
    #[default]
    Blend,
    /// Only never bare text.
    NotBare,
    Any,
}

impl Richness {
    #[must_use]
    pub fn eased(self) -> Self {
        match self {
            Self::Blend => Self::NotBare,
            Self::NotBare | Self::Any => Self::Any,
        }
    }
}

/// Why a page is too plain to save, with the fix; `None` when it is fine.
pub fn richness_problem(
    kind: ExplainerKind,
    html: &str,
    blend: &[String],
    subject: Option<&str>,
    asked: Richness,
) -> Option<String> {
    if asked == Richness::Any || !matches!(kind, ExplainerKind::Lesson | ExplainerKind::Explainer) {
        return None;
    }
    let used = detect_modalities(kind.as_str(), html);
    if used.is_empty() {
        let fitting = direction(None, blend, &[], subject).blend;
        let snippet = fitting.first().and_then(|id| capability(id)).map_or("", |c| c.lesson_snippet);
        return Some(format!(
            "Nothing was saved: this {} is text only. fix: carry the idea with {} and send the complete HTML again. {}: {snippet}",
            kind.as_str(),
            fitting.join(", "),
            fitting.first().map_or("", String::as_str),
        ));
    }
    let centrepiece = used.iter().any(|m| matches!(m.as_str(), "canvas-game" | "canvas" | "svg"));
    if asked == Richness::Blend && blend.len() >= 2 && used.len() < 2 && !centrepiece {
        let missing: Vec<&str> =
            blend.iter().map(String::as_str).filter(|id| !used.iter().any(|u| canonical(u) == *id)).collect();
        return Some(format!(
            "Nothing was saved: the brief asks for {} and this page only has {}. fix: add {} where it moves the idea on, then send the complete HTML again.",
            blend.join(" + "),
            used.join(", "),
            missing.join(" and "),
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sanitizer::sanitize_explainer_html;
    use serde_json::json;

    fn ids(found: &[&str]) -> Vec<String> {
        found.iter().map(|s| s.to_string()).collect()
    }

    fn lesson(title: &str, modalities: &[&str]) -> RecentFormat {
        let modalities = ids(modalities);
        RecentFormat {
            title: title.into(),
            kind: "lesson".into(),
            archetype: archetype_of("lesson", &modalities).map(str::to_string),
            modalities,
        }
    }

    #[test]
    fn every_offered_element_renders_from_its_snippet_and_is_recognised() {
        let forms: Vec<&str> = stage::registry().entries().iter().map(|(id, _)| *id).collect();
        for c in CAPABILITIES {
            if !c.supported_in_lesson {
                assert!(c.lesson_snippet.is_empty() && parse_blend(Some(&json!([c.id]))).is_empty(), "{}", c.id);
                assert!(detect_modalities("lesson", &format!("<didactum-{0}></didactum-{0}>", c.id)).is_empty());
                continue;
            }
            let page = sanitize_explainer_html(c.lesson_snippet);
            assert!(page.errors.is_empty(), "{}: {:?}", c.id, page.errors);
            let found = detect_modalities("lesson", &page.html);
            assert_eq!(found.iter().map(|m| canonical(m)).collect::<Vec<_>>(), [c.id]);
            // Saving a page again changes nothing.
            assert_eq!(sanitize_explainer_html(&page.html).html, page.html, "{}", c.id);
            if c.supported_in_stage {
                let names = [c.id.to_string(), c.id.replace('-', "."), format!("study.{}", c.id)];
                assert!(names.iter().any(|n| forms.contains(&n.as_str())), "{}", c.id);
            }
        }
        for (archetype, blend, _) in BLENDS {
            assert!(ARCHETYPES.iter().any(|(id, _)| id == archetype));
            assert!((2..=MAX_BLEND).contains(&blend.len()));
            assert_eq!(parse_blend(Some(&json!(blend))), ids(blend), "a blend uses only what a lesson can carry");
        }
    }

    #[test]
    fn an_embedded_form_is_compiled_and_a_broken_one_is_refused() {
        let molecule = capability("chem.molecule").unwrap().lesson_snippet;
        let page = sanitize_explainer_html(&format!("<h1>Water</h1>{molecule}"));
        assert!(page.html.contains("data-embedded") && page.html.contains("\"op\":\"put\""), "{}", page.html);
        assert_eq!(stage::page::extract_stage_source(&page.html), None, "a lesson is not a board to edit");
        let broken = sanitize_explainer_html(&molecule.replace("bond o h1", "glue o h1"));
        assert!(broken.errors[0].contains("glue o h1") && broken.errors[0].contains("Fix:"), "{:?}", broken.errors);
    }

    #[test]
    fn a_page_is_known_by_what_it_uses() {
        let cases: &[(&str, &str, &[&str])] = &[
            ("lesson", "<h1>T</h1><p>a</p><ul><li>b</li></ul><!-- <svg></svg> -->", &[]),
            ("lesson", "<didactum-kinetic></didactum-kinetic><didactum-solve>1</didactum-solve>", &["kinetic", "solve"]),
            (
                "lesson",
                "<didactum-lab></didactum-lab><didactum-perspectives></didactum-perspectives><didactum-quiz></didactum-quiz>",
                &["lab", "perspectives", "quiz"],
            ),
            ("lesson", "<section class=\"dk-wide dk-game\"><canvas></canvas><button>Mute</button></section><script>go()</script>", &["canvas-game"]),
            ("lesson", "<svg></svg><canvas></canvas><svg></svg>", &["svg", "canvas"]),
            ("explainer", "<input type=range><script>draw()</script>", &["controls"]),
            ("explainer", "<div></div><script>document.createElement('canvas')</script>", &["canvas"]),
            ("notebook", "<didactum-plot></didactum-plot><didactum-stepper></didactum-stepper>", &["plot", "stepper"]),
            ("quiz", "<didactum-quiz></didactum-quiz>", &["quiz"]),
            ("slideshow", "<didactum-deck><didactum-slide><svg></svg></didactum-slide></didactum-deck>", &["slides", "svg"]),
        ];
        for (kind, html, want) in cases {
            assert_eq!(detect_modalities(kind, html), ids(want), "{html}");
        }
        let mut board = stage::Session::new("b");
        board.feed("scene \"W\"\n@shader.wave\nfield sin(x)\n@end\n@study.quiz\nq \"Q?\" | a* | b\n@end\n");
        board.finish();
        let page = stage::page::stage_html(&board, "W", "en", "ltr");
        assert_eq!(detect_modalities("board", &page), ids(&["shader.wave", "quiz"]));
    }

    #[test]
    fn suggestions_never_bring_back_a_recent_combination() {
        // Follow the first suggestion for a while: whatever came of the last four never returns.
        for subject in [None, Some("Physics"), Some("World History"), Some("Computer Science"), Some("Musiklehre")] {
            let mut recent: Vec<Vec<String>> = Vec::new();
            for round in 0..12 {
                let fresh = suggest_fresh_blends(&recent, subject);
                assert!((2..=3).contains(&fresh.len()), "{subject:?} round {round}: {fresh:?}");
                for (archetype, blend) in &fresh {
                    assert!(!recent.iter().any(|r| *r == ids(blend)), "{subject:?}: {archetype} {blend:?}");
                }
                assert!(fresh[0].0 != fresh[1].0 && fresh[0].1[0] != fresh[1].1[0], "they contrast: {fresh:?}");
                recent.insert(0, ids(&fresh[0].1));
                recent.truncate(MAX_RECENT_FORMATS);
            }
        }
        // The page's own spelling counts, and so does a page that held more than the blend.
        let last = vec![ids(&["canvas-game", "stepper", "solve", "quiz"])];
        assert!(suggest_fresh_blends(&last, Some("Math")).iter().all(|(a, _)| *a != "playable-challenge"));
        assert!(suggest_fresh_blends(&[], Some("Music")).iter().any(|(a, _)| *a == "audio-visual"));
    }

    #[test]
    fn recent_formats_fit_their_budget_and_keep_three_lessons() {
        assert_eq!(recent_formats_block(&[]), "");
        let long = [
            lesson("A", &["canvas-game", "perspectives", "flashcards"]),
            lesson("B", &["audio.strudel", "shader.wave", "haptics.motif"]),
            lesson("C", &["perspectives", "plot", "scratchpad"]),
            lesson("D", &[]),
            lesson("E", &["quiz"]),
        ];
        for n in 1..=long.len() {
            let block = recent_formats_block(&long[..n]);
            assert!(block.len() <= RECENT_FORMATS_MAX_BYTES, "{}: {block}", block.len());
            assert_eq!(block.matches("lesson").count(), n.min(MAX_RECENT_FORMATS), "{block}");
        }
        let block = recent_formats_block(&[lesson("A", &["kinetic", "solve"]), lesson("B", &[])]);
        assert!(block.starts_with("\n[RECENT FORMATS]\nlesson visual-story: kinetic+solve; lesson: text\n"), "{block}");
        assert!(block.contains("repeat no combo above") && block.contains("blend 2-3"));
    }

    #[test]
    fn wishes_are_read_leniently() {
        assert_eq!(parse_blend(Some(&json!(["Game", "@shader.wave", "sculpt", "nope", "game", "quiz", "svg"]))), ids(&["game", "shader.wave", "quiz"]));
        assert_eq!(parse_blend(Some(&json!("lab + solve"))), ids(&["lab", "solve"]));
        assert_eq!(parse_blend(None), Vec::<String>::new());
        assert_eq!(parse_archetype(Some(&json!("Guided proof"))).as_deref(), Some("guided-proof"));
        assert_eq!(parse_archetype(Some(&json!("masterpiece"))), None);
    }

    #[test]
    fn a_shape_that_was_asked_for_wins_over_freshness() {
        let recent = [lesson("A", &["game", "stepper", "solve"])];
        let way = direction(Some("playable-challenge"), &[], &recent, None);
        assert_eq!(way, Direction { archetype: Some("playable-challenge".into()), blend: ids(&["game", "stepper", "solve"]) });
        let fresh = direction(None, &[], &recent, None);
        assert_ne!(fresh.blend, way.blend);
    }
}
