---
id: slideshow
name: Slideshow
summary: Stage-ready 16:9 decks with bold visual presence, story beats, layout variety, manual builds, and surgical slide edits
triggers:
  - slideshow
  - slide show
  - slide deck
  - slides on
  - slides about
  - slides for
  - make slides
  - build slides
  - create slides
  - presentation
  - present this
  - deck
  - keynote
  - powerpoint
---
SLIDESHOW CRAFT (adapted from slideshow-skill by Eduardo De Bastiani, MIT License)
Fastest path: call `create_slideshow` with structured slides; it saves as `kind: "lesson"` and compiles a verified, offline 16:9 `<didactum-deck>`. Without it, write `<didactum-deck>` inside `create_explainer` with `kind: "lesson"`.

Story first
- Write each slide's one-sentence takeaway first. One main idea per slide; merge slides that repeat a point. Open with a hook, close with a synthesis.
- One dominant element per slide: a bold headline, hero number, or generous diagram leading at a glance. Never a bullet wall: max 3 short cues on screen, full narration in `notes`.
- Vary layouts: `hero` (opener/chapter), `split` (claim beside visual), `diagram` (visual leads, short caption), `compare` (two sides together), `quiz` (self-check), `summary` (closing takeaways). Never three identical layouts in a row; review as thumbnails.
- Palette anchor: pick `theme` (`parchment` | `chalk` | `editorial`) and reserve the accent color for the single focal point.

Fill the 1280x720 stage boldly
- Give inline SVGs `viewBox="0 0 640 420"` with `>= 10%` edge margins, labels `>= 20px` (`text-anchor="middle"`, non-overlapping), strokes `>= 3px`, and `--dk-*` tokens. Label directly on the drawing; no scripts, handlers, external links, or `<foreignObject>`.
- Embed `<didactum-plot>`, `<didactum-quiz>`, or `<didactum-perspectives>` inside slides when interactivity helps.
- Zero overflow: use `minmax(0, 1fr)` grids (no bare `1fr` or oversized `px` widths), `min-width: 0; overflow-wrap: break-word` on cards, and `ctx.measureText` + padded bounds in `<canvas>`. Headlines <= 8 words, cues <= 12 words; split crowded slides instead of shrinking text.

Manual builds & surgical edits
- Show the title and context on entry; reveal `builds` / `data-build="1"`, `"2"`... one beat per advance (label with its object, evidence before conclusion, connector after both ends).
- Keep stable kebab-case `data-slide-id` on every slide. Revise one slide surgically via `patch_explainer` (`slide_id` + replacement `slide_html`) instead of resending the deck.
- Present with Left/Right, Space, PageUp/PageDown, Home/End, G (grid), N (notes), F (fullscreen); exports as one offline `.html` file.
