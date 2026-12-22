---
id: slideshow
name: Slideshow
summary: Stage-ready 16:9 slide decks with story beats, one dominant visual per slide, manual builds, speaker notes and surgical edits
aliases:
  - deck
  - slides
triggers:
  - slideshow
  - slide show
  - slide deck
  - make slides
  - build slides
  - create slides
  - presentation
  - keynote
  - powerpoint
---
SLIDESHOW CRAFT (adapted from slideshow-skill by Eduardo De Bastiani, MIT License)
Call `make` with `kind: "slideshow"` and structured `slides`; it compiles a verified, offline 16:9 deck.

STORY FIRST
- Write each slide's one-sentence takeaway first. One main idea per slide; merge slides that repeat a point. Open with a hook, close with a synthesis.
- One dominant element per slide: a bold headline, hero number, or inline SVG diagram leading at a glance. Never a bullet wall: at most 3 short cues on screen, full narration in `notes`.
- Vary layouts: `hero` (opener/chapter), `split` (claim beside visual), `diagram` (visual leads, caption follows), `compare` (two sides together), `quiz` (self-check), `summary` (closing synthesis). Never three identical layouts in a row.
- Pick `theme` (`parchment` | `chalk` | `editorial`) and reserve `--dk-accent` for the single focal point.

BACK-ROW DIAGRAMS & TYPE
- Inline `<svg viewBox="0 0 640 420">` with >= 10% edge margins, labels >= 20px (`text-anchor="middle"`), strokes >= 3px, and `--dk-*` tokens. Label directly on the drawing; no scripts, handlers, external links, or `<foreignObject>`.
- `diagram` / `split` slides may also embed live `<didactum-kinetic>` (60fps procedural motion, `"bg":"theme"`) or `<didactum-stack>` (2.5D rotatable/explodable solids, `"bg":"theme"`, `"revolve":{...}`) via validated `<script type="application/json">` payloads alongside SVG diagrams and quizzes (see `kit` for copy-paste shapes).
- Headlines <= 8 words, cues <= 12 words; split crowded slides instead of shrinking text. Write every visible word in the learner's language.

BUILDS & SURGICAL EDITS
- Show title and context on entry; reveal `builds` / `data-build="1"`, `"2"`... one beat per advance (label with its object, evidence before conclusion, connector after both ends).
- Keep stable kebab-case `data-slide-id` on every slide. Revise one slide with `make`, `update` and that slide alone, by `id`.
- Present with Left/Right, Space, PageUp/PageDown, Home/End, G (grid), N (notes), F (fullscreen); exports as one offline `.html` file.
