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
Start from the one "aha!" intuition the learner should carry away, then choose the richest medium from the studio menu that lets them *see* and *feel* it:

1. **Playable Animated Mini-Video** -- ideal for motion, cycles, proofs in motion, or cause-and-effect stories:
   - Wrap `<div class="dk-player"><canvas class="dk-canvas"></canvas><p class="dk-caption"></p></div>` and drive it with `DidactumKit.animate(canvas, draw, { duration, loop: true, captions: [...] })`.
   - You get 60fps HiDPI rendering, Play/Pause, timeline scrubber, speed control, and auto-themed `colors.bg/fg/accent/good/bad` out of the box.
2. **Interactive Canvas Lab or Micro-Game** -- ideal when tinkering beats watching:
   - Build inside `.dk-lab` with live readouts in `.dk-hud-bar`, smooth pointer/drag controls, tactile sliders or toggles, and score/streak feedback (optional subtle Web Audio chime on user click only).
3. **Didactum Perspectives** -- ideal for comparing models, levels, or competing viewpoints on the exact same concept:
   - Use `<didactum-perspectives><section data-label="Intuition">...</section><section data-label="Formal Rule">...</section></didactum-perspectives>` so the learner flips lenses without losing context.
4. **Precision Primitives** -- when clean math or geometry shines:
   - `<didactum-plot>` with `data-params` sliders for functions, `<didactum-stepper>` for step-by-step visual proofs, or crisp inline `<svg>` for mechanisms, geometry, and flows.

Craft & filing rules
- Match `kind` faithfully: pass `kind: "lesson"` when the learner asked for a lesson, tutorial, or walkthrough, and `kind: "explainer"` for a focused single-concept visual demo.
- Never hardcode light/dark hex colors on `<canvas>`: always read `state.colors` from `DidactumKit.animate` or `getComputedStyle(document.documentElement)` (`--dk-bg`, `--dk-surface`, `--dk-fg`, `--dk-muted`, `--dk-accent`, `--dk-good`, `--dk-bad`) so Chalkboard and Parchment both stay crisp (7:1+ text contrast).
- Predict, play, explain: invite a quick prediction before revealing, label directly on the drawing (no legend hunting), pause hidden animations, and close with a 3-question `<didactum-quiz>` testing the intuition.
