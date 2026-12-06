---
id: visual-explainer
name: Visual Explainer
summary: Creative visual studio: playable animated mini-videos, interactive canvas labs, multi-lens perspectives, and live plots
triggers:
  - visualize
  - visual
  - visualise
  - visualization
  - visual proof
  - diagram
  - interactive
  - explorable
  - simulation
  - simulate
  - plot
  - graph
  - explainer
  - explain
  - how does
  - why does
  - show me
  - demonstrate
  - intuition
  - perspective
  - perspectives
  - compare
---
VISUAL EXPLAINER STUDIO
Start from the one "aha!" intuition the learner should keep, then pick the richest studio medium to *see* and *feel* it:

1. **Playable Animated Mini-Video** -- for motion, cycles, proofs in motion, or cause-and-effect stories:
   - Wrap `<div class="dk-player"><canvas class="dk-canvas"></canvas><p class="dk-caption"></p></div>` and drive it with `DidactumKit.animate(canvas, draw, { duration, loop: true, captions: [...] })`.
   - Built-in 60fps HiDPI rendering, Play/Pause, scrubber, speed control, and auto-themed `colors.bg/fg/accent/good/bad`.
2. **Interactive Canvas Lab or Micro-Game** -- ideal when tinkering beats watching:
   - Build inside `.dk-lab` with live readouts in `.dk-hud-bar`, smooth pointer/drag controls, tactile sliders or toggles, and score/streak feedback (optional subtle Web Audio chime on user click only).
3. **Didactum Perspectives** -- ideal for comparing models, levels, or competing viewpoints on the exact same concept:
   - Use `<didactum-perspectives><section data-label="Intuition">...</section><section data-label="Formal Rule">...</section></didactum-perspectives>` so the learner flips lenses without losing context.
4. **Precision Primitives** -- when clean math or geometry shines:
   - `<didactum-plot>` with `data-params` sliders for functions, `<didactum-stepper>` for step-by-step visual proofs, or crisp inline `<svg>` for mechanisms, geometry, and flows.

Craft & filing rules
- Match `kind` faithfully: pass `kind: "lesson"` when the learner asked for a lesson, tutorial, or walkthrough, and `kind: "explainer"` for a focused single-concept visual demo.
- Never hardcode hex colors on `<canvas>`: read `state.colors` from `DidactumKit.animate` or `getComputedStyle(document.documentElement)` (`--dk-bg/surface/fg/muted/accent/good/bad`) so Chalkboard and Parchment stay crisp (7:1+ contrast).
- Predict, play, explain: invite a prediction first, label directly on the drawing, pause hidden animations, and close with a 3-question `<didactum-quiz>`.
- Zero overflow: use CSS grid `minmax(0, 1fr)` (never bare `1fr` or oversized `px` widths), `min-width: 0; overflow-wrap: break-word` on cards, `>= 10%` `viewBox` margins (`text-anchor="middle"`, non-overlapping labels) in `<svg>`, and `ctx.measureText` + padded bounds in `<canvas>`.
