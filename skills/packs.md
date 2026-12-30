---
id: packs
name: Stage Packs & Registered Forms
summary: Registered @form blocks for board, arch.k8s, audio.strudel, chem.molecule, cutaway, explainer, haptics.motif, html, kinetic, math, math.lab, mermaid, motion, plot, sculpt, shader.wave, stack, study.quiz and svg
triggers:
  - stage form
  - stage packs
  - chemistry diagram
  - molecule diagram
  - kubernetes diagram
  - shader wave
  - study quiz
  - kinetic animation
  - motion explainer
  - 2.5d stack
  - cross section
  - solid geometry
  - volume of revolution
  - 3d cutaway
  - phyllotaxis
---
STAGE PACKS & REGISTERED FORMS
Bare lines in `<stage>` draw on `board` (`put`, `link`, `write`, `mark`, `set`, `sound`, `say`, `drop`). `@<form-id>` switches form; `@end` (or `scene`) returns to the board. Use only these forms.

- `board`: labelled things, links, handles, predictions (`beat wait:ID`), lie hunts (`mark ID lie why:"..."`), word-anchored cues (`@a`)
- `arch.k8s`: Kubernetes traffic (`deploy NAME xREPLICAS`, `svc NAME -> DEPLOY`, `ingress HOST -> SVC`, `fail NAME`)
- `audio.strudel`: pitched rhythms (`note "c4 e4 ~ g4" [cycle:MS] [voice:sine|square|triangle] [@anchor]`)
- `chem.molecule`: atoms and bonds (`atom ID ELEMENT`, `bond A B [2|3]`)
- `cutaway`: a 3D object to take apart (`part ID SHAPE`, `shell` is cut open; `box|sphere|cylinder|cone|tube|torus|lathe|extrude|gear`; `at:x,y,z` a centre, `on:ID`, `axis:x|z`, `note:"its job"`; parts must touch; `turn`, `slide by:`, `mesh with:`, `crank rod: piston:`)
- `explainer`: plain words, laid out for you (`show box ID "words"`, `connect a -> b`, `narrate ".."`)
- `haptics.motif`: click motifs (`feel:heavy|sticky|snap|detent [AT_MS|@anchor]`, max 8 cues)
- `html`: controls (`<label>`, `<input type="range">`, `<button>`, no `<script>` or `on*=`)
- `kinetic`: motion algebra (`bg theme|#HEX`, `bpm`, `readout`, `slider`, `shape`, `repeat layout:fan|ring|spiral|row|grid angle:137.5`, `bars`/`steps`, `motion`, `react do:angle|spacing|count|scale|pulse`)
- `math`: LaTeX and `mhchem` equations (`x^2 - 4 = 0`, `\frac{a}{b}`)
- `math.lab`: computed labs (load `math-lab`)
- `mermaid`: flow, sequence, state, class and ER diagrams
- `motion`: a process in steps (`step T "NAME"`; `circle|rect|text|line|arrow|path|limb ID X,Y`; `anim ID pos|x|y|scale|rotate|opacity|draw|fill T0..T1 A->B ease:easeOut|spring`; `along ID PATH T0..T1`; `repeat ID SRC count:N layout:ring stagger:0.1`); labels hold 1.2s+
- `plot`: Vega-Lite JSON charts (`mark`: `line`, `bar`, `point`/`scatter`, `area`; inline `data.values`)
- `sculpt`: a measured solid (`box|sphere|cylinder|cone|prism|capsule|torus ID size: r: h: at:x,y,z axis:x`, clay `sdf_sphere`; `subtract|union|intersect NEW A B`, `smooth_union NEW A B k:0.25`; `slice normal:(0,1,0) at:0`; `units cm`)
- `shader.wave`: wave fields (`NAME = VALUE`, `field EXPR` over `x`, `y`, `t`)
- `stack`: 2.5D cross-sections (`bg theme|#HEX`, `angle`, `tilt`, `step`, `explode`, `depth_shade`, `spin`, `slice` + `circle|ring|rect|ellipse|polygon|dot`, `revolve expr:"sqrt(x)" from:0 to:4 slices:18`)
- `study.quiz`: concept check (`q "Question?" | right* | wrong | wrong ; "why"`)
- `svg`: `<svg>` drawings (no scripts, images, links or external URLs)

EXAMPLES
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
@study.quiz
q "Two crests meet?" | They add* | They cancel ; "In phase, crests add."
@end
</stage>

<stage>
scene "Phyllotaxis"
@kinetic
bg theme
slider ang 130..145 = 137.5 label:"Angle"
shape dot circle r:5 grad:#38bdf8->#a78bfa
repeat seeds dot count:96 layout:spiral angle:137.5 spacing:9
motion seeds pulse every:4s to:1.25 ease:sine stagger:0.03
react seeds on:slider:ang do:angle amount:137.5
readout "137.5° golden angle"
@end
</stage>

<stage>
scene "Comet orbit"
@motion
path orbit 60,140 240,40 420,140 240,230 close:on
circle sun 340,140 r:20
circle comet r:8 fill:good 60,140
along comet orbit 0.5..5
@end
</stage>

Boards tell a story in `>= 3` beats with predictions, reveals or audio; lessons belong in `make` (`kit`). Stable IDs tween across `beat`s; vary forms.
