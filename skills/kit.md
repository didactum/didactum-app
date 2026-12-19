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
---
OFFLINE STUDY KIT CRAFT
Use `create_explainer`/`patch_explainer` for offline HTML lessons, labs, games, quizzes, or cheatsheets.

1. OFFLINE, THEME & LOCALIZATION
- Complete `<!doctype html>`, ZERO network: no CDNs, fonts, `http(s)://`, `//`, or `<iframe>` (`connect-src 'none'`).
- Open `<html lang="{code}" dir="{dir}">` in the learner's language; localize visible text. Keep JSON keys, `data-fn`, math, code Latin/LTR. RTL: logical CSS + `<bdi dir="ltr">` for inline math/code.
- Tokens: `--dk-bg/surface/fg/muted/accent/on-accent/line/good/bad` (>=7:1 Dark/Light); read `state.colors` or `getComputedStyle` on `<canvas>`.
- File as `kind: "lesson"` (`"explainer"` for brief demos, `"cheatsheet"` for reference). Call `get_explainer` before `patch_explainer`; patch instead of duplicating.

2. STUDY KIT ELEMENTS (bare JSON array in `<script type="application/json">`)
<didactum-quiz><script type="application/json">[{"q":"Slope of x(t)?","options":["Velocity","Mass"],"answer":0,"explanation":"Rise over run.","concept":"velocity"}]</script></didactum-quiz>
<didactum-flashcards><script type="application/json">[{"front":"d/dx sin(x)","back":"cos(x)","hint":"Slope at 0."}]</script></didactum-flashcards>
<didactum-stepper><section data-title="Set up">Given.</section><section data-title="Solve">Algebra.</section></didactum-stepper>
<didactum-plot data-fn="a*sin(b*x)" data-params='{"a":{"min":0,"max":5,"value":1},"b":{"min":0.5,"max":4,"value":1}}' data-xmin="-6.28" data-xmax="6.28"></didactum-plot>
- `data-fn`: `x`, params, `+ - * / ^ ( )`, `sin cos tan sqrt abs log ln exp floor ceil round min max`, `pi`, `e` (no `Math.`, no `**`).
- `<didactum-solve data-answer="3.14" data-tolerance="0.01" data-hint="C/d">Pi?</didactum-solve>` (no answer in prompt).
- `<didactum-scratchpad data-prompt="Where did my working go wrong?"></didactum-scratchpad>`
- `<didactum-perspectives><section data-label="Intuition">...</section><section data-label="Formal">...</section></didactum-perspectives>`
- `<didactum-lab type="physics|trace|reaction|nodes">` (JSON object, optional `sabotage:[{"part","with","why"}]`):
<didactum-lab type="physics"><script type="application/json">{"params":{"v":{"min":5,"max":30,"value":18}},"x":"v*0.7*t","y":"v*0.7*t-4.9*t^2","duration":"v*0.7/4.9","readouts":[{"label":"H","expr":"y"}]}</script></didactum-lab>
<didactum-lab type="trace"><script type="application/json">{"code":["a=[3]","a.append(4)"],"steps":[{"line":1,"vars":{"a":"@h"},"heap":{"h":[3]}},{"line":2,"vars":{"a":"@h"},"heap":{"h":[3,4]}}]}</script></didactum-lab>
<didactum-lab type="reaction"><script type="application/json">{"reactants":["H2","O2"],"products":["H2O"],"available":{"H2":6,"O2":2}}</script></didactum-lab>
<didactum-lab type="nodes"><script type="application/json">{"nodes":[{"id":"l","label":"Light","min":0,"max":10,"value":6},{"id":"c","label":"CO2","min":0,"max":10,"value":3},{"id":"s","label":"Sugar","expr":"min(l,c)"}]}</script></didactum-lab>

3. MINI-VIDEOS & GAMES (zero overflow)
- `.dk-player` + `DidactumKit.animate(canvas, draw, {duration, loop:true, captions})`; settled still under `prefers-reduced-motion`.
- Game: `<section class="dk-wide dk-lab dk-game">`, `.dk-game-hud` above `<canvas class="dk-canvas" tabindex="0">`, `ResizeObserver` (`clientWidth`, never fixed px), `requestAnimationFrame` (`dt<=0.05`), DPR, keyboard+pointer (`touch-action:none`, `preventDefault` on Space/arrows), click-gated SFX+Mute, 1-line counterexample on miss.
- Overflow: `minmax(0,1fr)` grids, `min-width:0; overflow-wrap:break-word`, >=10% SVG margins, `ctx.measureText`.
