---
id: packs
name: Stage Packs & Registered Forms
summary: Registered @form blocks for board, arch.k8s, audio.strudel, chem.molecule, haptics.motif, html, kinetic, math, mermaid, plot, shader.wave, stack, study.quiz and svg
triggers:
  - stage form
  - stage packs
  - chemistry diagram
  - molecule diagram
  - kubernetes diagram
  - shader wave
  - study quiz
  - kinetic animation
  - 2.5d stack
  - cross section
  - volume of revolution
  - phyllotaxis
---
STAGE PACKS & REGISTERED FORMS
Bare lines in `<stage>` draw on `board` (`put`, `link`, `write`, `mark`, `set`, `sound`, `say`, `drop`). Switch forms with `@<form-id>` and return to the board with `@end` (or `scene`). Only use the 14 registered forms below.

REGISTERED FORMS
- `board`: labelled things, links, handles, predictions (`beat wait:ID`), lie hunts (`mark ID lie why:"..."`), and word-anchored cues (`@a`)
- `arch.k8s`: Kubernetes traffic topology (`deploy NAME xREPLICAS`, `svc NAME -> DEPLOY`, `ingress HOST -> SVC`, `fail NAME`)
- `audio.strudel`: pitched rhythms and intervals (`note "c4 e4 ~ g4" [cycle:MS] [voice:sine|square|triangle] [@anchor]`)
- `chem.molecule`: small molecules as atoms and bonds (`atom ID ELEMENT`, `bond A B [2|3]`)
- `haptics.motif`: semantic trackpad/audio-click motifs (`feel:heavy|sticky|snap|detent [AT_MS|@anchor]`, max 8 cues)
- `html`: safe declarative interactive widget/card markup lowered to board controls (`<label>`, `<input type="range">`, `<button>`, no `<script>` or `on*=`)
- `kinetic`: 60 fps motion algebra (`bg theme|#HEX`, `bpm`, `readout`, `slider`, `shape`, `repeat layout:fan|ring|spiral|row|grid angle:137.5`, `bars`/`steps`, `motion`, `react do:angle|spacing|count|scale|pulse`)
- `math`: typeset LaTeX and `mhchem` equations rendered via RaTeX SVG (`x^2 - 4 = 0`, `\frac{a}{b}`)
- `mermaid`: flowcharts, sequence, state, class, and ER diagrams rendered via `merman`
- `plot`: Vega-Lite JSON charts (`mark`: `line`, `bar`, `point`/`scatter`, `area`; inline `data.values`)
- `shader.wave`: 2D space-time wave fields (`NAME = VALUE`, `field EXPR` over `x`, `y`, `t`)
- `stack`: 2.5D cross-section stacker (`bg theme|#HEX`, `angle`, `tilt`, `step`, `explode`, `depth_shade`, `spin`, `slice` + `circle|ring|rect|ellipse|polygon|dot`, `revolve expr:"..." from:A to:B slices:N`)
- `study.quiz`: inline concept check (`q "Question?" | right* | wrong | wrong ; "why"`)
- `svg`: validated, self-contained inline `<svg>` drawings (no `<script>`, `<image>`, `<a>`, `on*=`, or external URLs)

EXAMPLES
<stage>
scene "Cluster failover"
@arch.k8s
deploy web x3
svc web-svc -> web
ingress shop.example -> web-svc
fail web
@end
</stage>

<stage>
scene "Water molecule"
@chem.molecule
atom o O
atom h1 H
atom h2 H
bond o h1
bond o h2
@end
</stage>

<stage>
scene "Wave interference"
@shader.wave
k = 6
w = 2
field sin(k*x - w*t) + sin(k*y - w*t)
@end
@audio.strudel
note "c4 e4 g4 c5" cycle:1600
@end
@haptics.motif
feel:heavy 0
feel:detent 250
feel:snap 500
@end
@study.quiz
q "What happens when two crests meet?" | Constructive interference* | Destructive interference | Zero amplitude ; "In-phase crests add together."
@end
</stage>

<stage>
scene "Phyllotaxis spiral"
@kinetic
bg theme
view 480 270
bpm 120
slider ang 130..145 = 137.5 label:"Angle"
shape dot circle r:5 grad:#38bdf8->#a78bfa glow:6
repeat seeds dot count:96 layout:spiral angle:137.5 spacing:9 hue_from:190 hue_to:310
motion seeds pulse every:4s to:1.25 ease:sine stagger:0.03
react seeds on:slider:ang do:angle amount:137.5
readout "137.5° golden angle"
@end
</stage>

<stage>
scene "Volume of revolution"
@stack
view 420 320
bg theme
angle 35
tilt 0.55
step 6
depth_shade on
spin 12
revolve expr:"sqrt(x)" from:0 to:4 slices:18 color:#38bdf8
@end
</stage>

Standalone `<stage>` boards tell a multi-beat story (`>= 3` beats with predictions/reveals or audio); full multi-section lessons belong in `make` (`kit`). Stable IDs tween across `beat`s; vary forms across boards.
