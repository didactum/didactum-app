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
`make` `kind: "lesson"` for offline HTML pages (lessons, labs, games), `"explainer"` for one figure. Match the skin, never a bare black box. Before an `update`, `get_explainer` unless given.

1. OFFLINE, THEME & FILING
- `<!doctype html>`, zero network (no CDNs, `http(s)://`, `//`, `<iframe>`).
- `<html lang="{code}" dir="{dir}">`; localize prose, keep JSON keys/`data-fn`/math/code LTR (RTL: logical CSS + `<bdi dir="ltr">`).
- Tokens: `--dk-bg/surface/fg/muted/accent/on-accent/line/good/bad` (>=7:1); read `state.colors`/`getComputedStyle` on `<canvas>`.
- The pane is ~520px: group in `.dk-panel`, columns in `.dk-cols`, never `repeat(3,1fr)`.
- Never redeclare `--dk-*`, set a page background or name classes `dk-`.
- One custom `<canvas>` centrepiece per lesson; other visuals and checks use Study Kit elements.

2. STUDY KIT ELEMENTS (JSON in `<script type="application/json">`)
<didactum-quiz><script type="application/json">[{"q":"Slope of x(t)?","options":["Velocity","Mass"],"answer":0,"explanation":"Rise over run.","concept":"velocity"}]</script></didactum-quiz>
<didactum-flashcards><script type="application/json">[{"front":"d/dx sin(x)","back":"cos(x)"}]</script></didactum-flashcards>
<didactum-stepper><section data-title="Set up">Given.</section><section data-title="Solve">Algebra.</section></didactum-stepper>
<didactum-plot data-fn="a*sin(x)" data-params='{"a":{"min":0,"max":5,"value":1}}' data-xmin="-6.28" data-xmax="6.28"></didactum-plot>
- `data-fn`: `x`, params, `+ - * / ^ ( )`, `sin cos tan sqrt abs log ln exp floor ceil round min max`, `pi`, `e`.
- `<didactum-solve data-answer="3.14" data-tolerance="0.01" data-hint="C/d" data-traps='{"3.1":"Hundredths?"}'>Pi?</didactum-solve>`
- `<didactum-scratchpad data-prompt="Check?"></didactum-scratchpad>`, `<didactum-perspectives><section data-label="Intuition">...</section></didactum-perspectives>`
- `<didactum-lab type="physics|trace|reaction|nodes">` (`params`+`x`/`y`/`duration`, `code`/`steps`/`heap`, `reactants`/`available`, `nodes`+`expr`).

3. MOTION, SOLIDS & STAGE FORMS
<didactum-kinetic><script type="application/json">{"bg":"theme","sliders":[{"name":"n","min":3,"max":48}],"shapes":[{"id":"d","kind":"circle","r":5}],"repeats":[{"id":"s","source":"d","count":3,"layout":"ring","radius":90}],"reacts":[{"target":"s","on":"slider","slider":"n","doKind":"count"}]}</script></didactum-kinetic>
<didactum-stack><script type="application/json">{"bg":"theme","revolve":{"expr":"sqrt(x)","from":0,"to":4}}</script></didactum-stack>
- Stage form, one action per line (or `shader.wave`, `audio.strudel`, `haptics.motif`, `mermaid`, `arch.k8s`):
<didactum-stage><script type="text/x-didactum-form">
@chem.molecule
atom o O
@end
</script></didactum-stage>

4. MINI-VIDEOS & GAMES
- `.dk-player` + `DidactumKit.animate(canvas, draw, {duration, loop:true, captions})`; honor `prefers-reduced-motion`.
- Game: `<section class="dk-wide dk-lab dk-game">`, `.dk-game-hud` over `<canvas class="dk-canvas" tabindex="0">`, `ResizeObserver`, `requestAnimationFrame` (`dt<=0.05`), DPR, keys+pointer (`touch-action:none`), Mute, 1-line counterexample.
- Layout: `minmax(0,1fr)`, `min-width:0; overflow-wrap:break-word`, >=10% SVG margins.

5. DOMAIN -> BLEND (text alone is refused)
- Math: stack+stepper+solve, game+solve
- Physics, engineering: lab+plot+solve, svg+stepper
- Bio, anatomy: svg+stepper+quiz, kinetic+perspectives
- Chem: chem.molecule+lab+solve
- Waves, music: shader.wave+audio.strudel+quiz
- History, economics: mermaid+perspectives+quiz
- CS, systems: arch.k8s+stepper+quiz, lab+solve
