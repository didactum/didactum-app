//! Bundled offline starter lessons: a populated library on first launch, no model required.

use protocol::types::{Difficulty, ExplainerKind, LinkRelation};
use serde_json::json;

use crate::db::DidactumDb;
use crate::error::DbError;
use crate::explainers::CreateExplainerInput;
use crate::sm2::NewFlashcard;

/// Settings key that records the seed ran, so a deleted starter is never brought back.
pub const STARTER_SEEDED_KEY: &str = "starter_seeded";
/// Slug of the lesson first-run onboarding opens.
pub const FLAGSHIP_STARTER_SLUG: &str = "waves-and-superposition";

const WAVES_SLUG: &str = FLAGSHIP_STARTER_SLUG;
const SLOPE_SLUG: &str = "slope-and-derivatives";
const ATOMS_SLUG: &str = "balancing-chemical-equations";

const WAVES_HTML: &str = r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Waves and Superposition</title></head><body>
<h1>Waves and Superposition</h1>
<p>Two waves that meet add up point by point. Drag the sliders and watch the sum.</p>
<didactum-plot data-fn="a*sin(k*x)+b*sin(m*x)" data-params='{"a":{"min":0,"max":3,"value":1},"k":{"min":0.5,"max":4,"value":1},"b":{"min":0,"max":3,"value":1},"m":{"min":0.5,"max":4,"value":1.2}}' data-xmin="-12" data-xmax="12"></didactum-plot>
<p>Set both frequencies equal and the peaks line up: the sum doubles. Shift one by a little and the sum swells and fades in beats.</p>
<didactum-quiz><script type="application/json">[{"q":"Two equal waves line up crest to crest. What happens to the amplitude?","options":["It doubles","It cancels","It stays the same"],"answer":0,"explanation":"Aligned crests add, so the amplitudes add.","concept":"constructive interference"},{"q":"Which pair of waves cancels completely?","options":["Equal amplitude, crest meets trough","Equal amplitude, crest meets crest","Different frequencies"],"answer":0,"explanation":"Opposite displacements sum to zero at every point.","concept":"destructive interference"},{"q":"Two nearby frequencies are added. What do you hear or see?","options":["Beats","A single steady tone","Silence"],"answer":0,"explanation":"The sum swells and fades at the difference of the two frequencies.","concept":"beats"}]</script></didactum-quiz>
</body></html>"#;

const SLOPE_HTML: &str = r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Slope and Derivatives</title></head><body>
<h1>Slope and Derivatives</h1>
<p>The derivative is the slope of a curve at one point. Build it from slopes over shrinking gaps.</p>
<didactum-stepper>
<section data-title="Pick a curve">Take f(x) = x^2. At x = 3 the curve sits at height 9.</section>
<section data-title="Slope over a gap">Step ahead by h = 1: f(4) = 16, so the slope across the gap is (16 - 9) / 1 = 7.</section>
<section data-title="Shrink the gap">With h = 0.1 the slope is (3.1^2 - 9) / 0.1 = 6.1. With h = 0.01 it is 6.01.</section>
<section data-title="Read the limit">The slopes settle at 6. In general (x + h)^2 - x^2 over h is 2x + h, which tends to 2x.</section>
</didactum-stepper>
<p>Compare the curve with its slope. The slope of x^2 is a straight line through the origin.</p>
<didactum-plot data-fn="a*x^2" data-params='{"a":{"min":-2,"max":2,"value":1}}' data-xmin="-4" data-xmax="4"></didactum-plot>
<didactum-quiz><script type="application/json">[{"q":"What is the derivative of x^2?","options":["2x","x","x^3"],"answer":0,"explanation":"The slope across a gap h is 2x + h, which tends to 2x.","concept":"power rule"},{"q":"The slope of f(x) = x^2 at x = 0 is...","options":["0","1","2"],"answer":0,"explanation":"2x at x = 0 is 0: the curve is flat at the bottom.","concept":"slope at a point"},{"q":"As the gap h shrinks, the slope across it approaches...","options":["The slope at the point","Zero","Infinity"],"answer":0,"explanation":"That limit is the definition of the derivative.","concept":"limit"}]</script></didactum-quiz>
</body></html>"#;

const ATOMS_HTML: &str = r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Balancing Chemical Equations</title>
<style>.lab{display:grid;gap:.75rem;max-width:32rem}.row{display:flex;align-items:center;gap:.5rem;flex-wrap:wrap}.row button{min-width:2.25rem;padding:.25rem .5rem;border:1px solid var(--dk-line);background:var(--dk-surface);color:var(--dk-fg);border-radius:6px}.row output{min-width:1.5rem;text-align:center}.tally{color:var(--dk-muted)}.ok{color:var(--dk-good)}.no{color:var(--dk-bad)}</style></head><body>
<h1>Balancing Chemical Equations</h1>
<p>Atoms are never made or lost. Both sides of an arrow hold the same count of each element.</p>
<div class="lab">
<div class="row"><button type="button" data-i="0" data-d="-1" aria-label="Fewer H2">-</button><output id="c0">1</output><span>H<sub>2</sub> +</span><button type="button" data-i="0" data-d="1" aria-label="More H2">+</button>
<button type="button" data-i="1" data-d="-1" aria-label="Fewer O2">-</button><output id="c1">1</output><span>O<sub>2</sub> &rarr;</span><button type="button" data-i="1" data-d="1" aria-label="More O2">+</button>
<button type="button" data-i="2" data-d="-1" aria-label="Fewer H2O">-</button><output id="c2">1</output><span>H<sub>2</sub>O</span><button type="button" data-i="2" data-d="1" aria-label="More H2O">+</button></div>
<p class="tally" id="tally" aria-live="polite"></p>
</div>
<script>
(function () {
  var c = [1, 1, 1];
  function draw() {
    for (var i = 0; i < 3; i++) document.getElementById('c' + i).textContent = c[i];
    var h = [2 * c[0], 2 * c[2]], o = [2 * c[1], c[2]];
    var ok = h[0] === h[1] && o[0] === o[1];
    var t = document.getElementById('tally');
    t.className = 'tally ' + (ok ? 'ok' : 'no');
    t.textContent = 'H ' + h[0] + ' : ' + h[1] + '   O ' + o[0] + ' : ' + o[1] + (ok ? '   Balanced' : '');
  }
  document.addEventListener('click', function (e) {
    var b = e.target.closest ? e.target.closest('button[data-i]') : null;
    if (!b) return;
    var i = Number(b.getAttribute('data-i'));
    c[i] = Math.max(1, Math.min(9, c[i] + Number(b.getAttribute('data-d'))));
    draw();
  });
  draw();
})();
</script>
<didactum-stepper>
<section data-title="Count each side">H2 + O2 gives H2O. Left: 2 H and 2 O. Right: 2 H and 1 O.</section>
<section data-title="Fix the odd element">Oxygen is short on the right. Use 2 H2O: now 4 H and 2 O on the right.</section>
<section data-title="Rebalance the rest">Hydrogen is short on the left. Use 2 H2. Both sides hold 4 H and 2 O.</section>
</didactum-stepper>
<didactum-quiz><script type="application/json">[{"q":"Which coefficients balance H2 + O2 -> H2O?","options":["2, 1, 2","1, 1, 1","2, 2, 1"],"answer":0,"explanation":"2 H2 + O2 -> 2 H2O holds 4 H and 2 O on each side.","concept":"balancing"},{"q":"Changing a subscript, such as H2O to H2O2, balances an equation.","options":["False: it changes the substance","True: it adds atoms"],"answer":0,"explanation":"Only coefficients change the amount; subscripts change what the substance is.","concept":"coefficients"},{"q":"Atoms on the left of a balanced equation compared with the right:","options":["Equal in every element","More on the left","More on the right"],"answer":0,"explanation":"Mass is conserved in a chemical reaction.","concept":"conservation of mass"}]</script></didactum-quiz>
</body></html>"#;

struct Starter {
    slug: &'static str,
    title: &'static str,
    summary: &'static str,
    subject: &'static str,
    topic: &'static str,
    tags: &'static [&'static str],
    difficulty: Difficulty,
    html: &'static str,
    cards: &'static [(&'static str, &'static str, &'static str)],
}

const STARTERS: [Starter; 3] = [
    Starter {
        slug: WAVES_SLUG,
        title: "Waves and Superposition",
        summary: "Add two waves with live sliders and see interference and beats.",
        subject: "Physics",
        topic: "Waves",
        tags: &["waves", "interference"],
        difficulty: Difficulty::Introductory,
        html: WAVES_HTML,
        cards: &[
            ("What is the superposition principle?", "Overlapping waves add their displacements point by point.", "Add, do not replace."),
            ("What does constructive interference do to amplitude?", "It adds the amplitudes: aligned crests make a larger wave.", "Crest meets crest."),
            ("What does destructive interference do?", "Crest meets trough and the displacements cancel.", "Opposite signs."),
            ("What are beats?", "A slow swell and fade heard when two nearby frequencies are added.", "Rate is the frequency difference."),
        ],
    },
    Starter {
        slug: SLOPE_SLUG,
        title: "Slope and Derivatives",
        summary: "Step from the slope over a gap to the slope at a point.",
        subject: "Mathematics",
        topic: "Calculus",
        tags: &["calculus", "derivative"],
        difficulty: Difficulty::Introductory,
        html: SLOPE_HTML,
        cards: &[
            ("What is a derivative?", "The slope of a curve at one point.", "Shrink the gap."),
            ("Derivative of x^2?", "2x", "Power rule: bring the exponent down."),
            ("Slope across a gap h for f(x)?", "(f(x + h) - f(x)) / h", "Rise over run."),
            ("Slope of f(x) = x^2 at x = 0?", "0: the curve is flat at its lowest point.", "Evaluate 2x."),
        ],
    },
    Starter {
        slug: ATOMS_SLUG,
        title: "Balancing Chemical Equations",
        summary: "Tune coefficients until atoms match on both sides.",
        subject: "Chemistry",
        topic: "Reactions",
        tags: &["chemistry", "conservation"],
        difficulty: Difficulty::Introductory,
        html: ATOMS_HTML,
        cards: &[
            ("Why must an equation balance?", "Atoms are conserved: none appear or vanish in a reaction.", "Conservation of mass."),
            ("What changes when you balance an equation?", "Only the coefficients in front of each formula.", "Never the subscripts."),
            ("Balance H2 + O2 -> H2O.", "2 H2 + O2 -> 2 H2O", "Fix oxygen first."),
            ("What does a subscript tell you?", "How many atoms of that element sit in one molecule.", "H2O has two H."),
        ],
    },
];

impl DidactumDb {
    /// Seeds the three starter lessons with flashcards and prerequisite links once per database.
    /// An existing library is left alone, and a deleted starter is never recreated. Returns
    /// whether lessons were added. `persist(id, version, html)` stores each lesson's page, which
    /// lives outside the database; a lesson whose page cannot be stored is removed again.
    pub fn seed_starter_lessons(
        &self,
        mut persist: impl FnMut(&str, i64, &str) -> Result<(), String>,
    ) -> Result<bool, DbError> {
        if self.get_setting(STARTER_SEEDED_KEY)?.is_some() {
            return Ok(false);
        }
        let library_has_lessons = self.get_study_stats()?.total_explainers > 0;
        let mut seeded = false;
        if !library_has_lessons {
            for s in &STARTERS {
                if self.get_explainer(s.slug).is_ok() {
                    continue;
                }
                let made = self.create_explainer(CreateExplainerInput {
                    title: s.title.to_string(),
                    slug: Some(s.slug.to_string()),
                    kind: ExplainerKind::Lesson,
                    difficulty: s.difficulty,
                    summary: s.summary.to_string(),
                    subject: Some(s.subject.to_string()),
                    topic: Some(s.topic.to_string()),
                    tags: s.tags.iter().map(|t| t.to_string()).collect(),
                    html_body: s.html.to_string(),
                    version_note: Some("Bundled starter".to_string()),
                    ..Default::default()
                })?;
                let (id, version) = (made.summary.id, made.summary.current_version);
                if let Err(e) = persist(&id, version, s.html) {
                    self.delete_explainer(&id)?;
                    return Err(DbError::InvalidInput(format!("starter page not stored: {e}")));
                }
                self.add_flashcards(
                    s.slug,
                    s.cards
                        .iter()
                        .map(|(front, back, hint)| NewFlashcard {
                            front: front.to_string(),
                            back: back.to_string(),
                            hint: Some(hint.to_string()),
                        })
                        .collect(),
                )?;
            }
            self.link_explainers(SLOPE_SLUG, WAVES_SLUG, LinkRelation::Prerequisite)?;
            self.link_explainers(WAVES_SLUG, ATOMS_SLUG, LinkRelation::Related)?;
            seeded = true;
        }
        self.set_setting(STARTER_SEEDED_KEY, &json!(true))?;
        Ok(seeded)
    }
}
