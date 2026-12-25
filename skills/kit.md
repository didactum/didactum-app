---
id: kit
name: Offline Study Kit & Interactive HTML
summary: Self-contained offline HTML rules, canonical Study Kit elements, interactive labs, mini-videos and playable canvas games
aliases:
  - learning-game
  - interactive-lab
  - visual-explainer
  - lesson
triggers:
  - study kit
  - html lesson
  - video game
  - arcade
  - mini-game
  - minigame
  - boss battle
  - interactive lab
  - visualize
  - phyllotaxis
  - kinetic
  - 2.5d
  - volume of revolution
  - cross-section
  - teach me
---
OFFLINE STUDY KIT CRAFT
`make` `kind: "lesson"` for offline HTML pages (lessons, labs, games), `"explainer"` for one figure. Match the skin, never a bare black box. Vary rhythm: hero, experiment, derivation, check. Before an `update`, `get_explainer` unless given.

1. OFFLINE, THEME & FILING
- `<!doctype html>`, zero network (no CDNs, `http(s)://`, `//`, `<iframe>`).
- `<html lang="{code}" dir="{dir}">`; localize prose, keep JSON keys/`data-fn`/math/code LTR (RTL: logical CSS + `<bdi dir="ltr">`).
- Tokens: `--dk-bg/surface/fg/muted/accent/on-accent/line/good/bad` (>=7:1); read `state.colors`/`getComputedStyle` on `<canvas>`.
- The pane is ~520px: group in `.dk-panel`, columns in `.dk-cols`, never `repeat(3,1fr)`.
- Never redeclare `--dk-*`, set a page background or name classes `dk-`.
- One custom `<canvas>` centrepiece per lesson; other visuals and checks use Study Kit elements.

2. STUDY KIT ELEMENTS (JSON in `<script type="application/json">`)
<didactum-quiz><script type="application/json">[{"q":"Slope of x(t)?","options":["Velocity","Mass"],"answer":0,"explanation":"Rise over run.","concept":"velocity"}]</script></didactum-quiz>
<didactum-flashcards><script type="application/json">[{"front":"d/dx sin(x)","back":"cos(x)","hint":"Slope at 0."}]</script></didactum-flashcards>
<didactum-stepper><section data-title="Set up">Given.</section><section data-title="Solve">Algebra.</section></didactum-stepper>
<didactum-plot data-fn="a*sin(b*x)" data-params='{"a":{"min":0,"max":5,"value":1},"b":{"min":0.5,"max":4,"value":1}}' data-xmin="-6.28" data-xmax="6.28"></didactum-plot>
- `data-fn`: `x`, params, `+ - * / ^ ( )`, `sin cos tan sqrt abs log ln exp floor ceil round min max`, `pi`, `e`.
- `<didactum-solve data-answer="3.14" data-tolerance="0.01" data-hint="C/d" data-traps='{"3.1":"Hundredths?"}'>Pi?</didactum-solve>`
- `<didactum-scratchpad data-prompt="Check?"></didactum-scratchpad>`, `<didactum-perspectives><section data-label="Intuition">...</section></didactum-perspectives>`
- `<didactum-lab type="physics|trace|reaction|nodes">` (e.g. `params`+`x`/`y`/`duration`, `code`/`steps`/`heap`, `reactants`/`available`, `nodes`+`expr`).

3. LIVE `<didactum-kinetic>` & `<didactum-stack>`
- `"bg":"theme"` inherits `--dk-surface` (Dark/Light).
<didactum-kinetic><script type="application/json">{"bg":"theme","view":[480,270],"sliders":[{"name":"ang","min":130,"max":145,"value":137.5,"label":"Angle °"}],"shapes":[{"id":"d","kind":"circle","r":4.5,"fill":"#f59e0b"}],"repeats":[{"id":"s","source":"d","count":140,"layout":"spiral","angleDeg":137.5,"spacing":8,"hueFrom":36,"hueTo":155}],"motions":[{"target":"s","kind":"pulse","every":4,"to":1.18,"ease":"sine","stagger":0.02}],"reacts":[{"target":"s","on":"slider","slider":"ang","doKind":"angle"}],"readout":"137.5° golden angle"}</script></didactum-kinetic>
<didactum-stack><script type="application/json">{"bg":"theme","view":[420,320],"angle":35,"tilt":0.55,"step":6,"explode":0.15,"depthShade":true,"spin":12,"revolve":{"expr":"sqrt(x)","from":0,"to":4,"slices":16,"color":"#38bdf8"},"slices":[]}</script></didactum-stack>

4. MINI-VIDEOS & GAMES (zero overflow)
- `.dk-player` + `DidactumKit.animate(canvas, draw, {duration, loop:true, captions})`; honor `prefers-reduced-motion`.
- Game: `<section class="dk-wide dk-lab dk-game">`, `.dk-game-hud` over `<canvas class="dk-canvas" tabindex="0">`, `ResizeObserver`, `requestAnimationFrame` (`dt<=0.05`), DPR, keys+pointer (`touch-action:none`), Mute, 1-line counterexample.
- Layout: `minmax(0,1fr)`, `min-width:0; overflow-wrap:break-word`, >=10% SVG margins.
