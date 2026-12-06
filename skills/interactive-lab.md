---
id: interactive-lab
name: Interactive Lab & Animation
summary: Copy-ready recipes for playable mini-videos, pointer-driven canvas physics labs, micro-games, and multi-lens perspectives
triggers:
  - animate
  - animation
  - animated
  - video
  - mini-video
  - movie
  - storyboard
  - timeline
  - game
  - micro-game
  - play
  - playable
  - puzzle
  - challenge
  - lab
  - sandbox
  - canvas
  - physics
  - experiment
  - perspectives
  - creative
  - surprise me
---
INTERACTIVE LAB & ANIMATION RECIPES
Build vivid, tactile experiences that respond the instant the learner hits Play, drags a handle, or tests a bold parameter.

1. Playable Mini-Video (`.dk-player` + `DidactumKit.animate`)
```html
<div class="dk-wide"><div class="dk-player">
  <canvas id="stage" class="dk-canvas"></canvas>
  <p class="dk-caption"></p>
</div></div>
<script>
DidactumKit.animate(document.getElementById('stage'), (ctx, { t, dt, w, h, progress, colors }) => {
  ctx.fillStyle = colors.bg; ctx.fillRect(0, 0, w, h);
  ctx.strokeStyle = colors.accent; ctx.lineWidth = 3;
  // Animate from progress (0..1) or t; use colors.fg/good/bad
}, { duration: 12, loop: true, captions: [
  { at: 0, text: 'System begins at rest.' },
  { at: 4, text: 'Energy transfers across the boundary.' },
  { at: 8, text: 'Equilibrium settles, total conserved.' }
]});
</script>
```
- Under `prefers-reduced-motion`, render a settled still frame (`progress = 0.65`) instead of looping.

2. Pointer/Drag Physics Lab & Micro-Game (`.dk-lab` + `.dk-hud-bar`)
- Wrap in `<section class="dk-wide dk-lab">` with `<div class="dk-hud-bar">` for live readouts, score/streak pills, and Reset.
- Set `touch-action: none` on `<canvas>`; wire `pointerdown/move/up` with `setPointerCapture` for mouse, trackpad, and touch dragging.
- Read `--dk-*` tokens via `getComputedStyle(document.documentElement)` for Chalkboard/Parchment contrast.
- Optional audio: soft `AudioContext` chime ONLY inside a user click/pointer handler (never on load) with a Mute toggle.
- Zero overflow: use `minmax(0, 1fr)` grids (no bare `1fr` or oversized `px` widths), `min-width: 0; overflow-wrap: break-word` on cards, `>= 10%` `viewBox` margins (`text-anchor="middle"`, spaced labels) in `<svg>`, and `ctx.measureText` + padded bounds in `<canvas>`.

3. Multi-Lens Wrapper (`<didactum-perspectives>`)
```html
<didactum-perspectives>
  <section data-label="Intuition">Everyday mental model.</section>
  <section data-label="Live Simulation">Hands-on canvas or plot.</section>
  <section data-label="Formal Math">Clean rule and derivation.</section>
  <section data-label="Counterexample">Where naive intuition breaks.</section>
</didactum-perspectives>
```
- Pair the lab with a short challenge ("Hit the target in 2 moves") and a 3-question `<didactum-quiz>`.
