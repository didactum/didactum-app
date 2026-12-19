---
id: packs
name: Stage Packs & Form Families
summary: Stage domain nouns and @form families for chemistry, circuits, music staves, maps, timelines, UML, shaders and grid games
triggers:
  - stage form
  - stage packs
  - chemistry diagram
  - circuit diagram
  - music staff
  - uml sequence
  - shader field
  - grid game
---
STAGE PACKS & FORM FAMILIES
Bare lines in `<stage>` draw on `board` (the 11 verbs in the core prompt). Switch forms with `@family.name` (or unique `@name`); lines belong to that form until the next `@form` or `scene`. Never fake specialized notation in rough boxes when a form fits.

FAMILIES
- board: chalk, plots, handles, bets, hunts, morphs
- arch: k8s, d2, flow, network (topology with a node to fail)
- audio: strudel, partials, beats, doppler (load `sound` for notation)
- chem: molecule (SMILES), reaction (balance + limiting reactant)
- physics: circuit (schemdraw), verlet (pullable rig), optics, wave
- math: fourier, matrix, graph, geometry
- music: staff (ABC), piano, rhythm
- game: grid (PuzzleScript rule-as-law), sandbox
- shader: field (ISF/GLSL per-pixel field)
- haptics: motif (`feel:heavy|sticky|snap`, semantic only)
- uml: sequence, state, er
- timeline: events (one step per `beat` + scale notes)
- geo: map (TopoJSON arcs)
- study: quiz, cards, deck

EXAMPLES
- `@arch.k8s`: `deploy web x3` / `svc web-svc -> web` / `fail web`
- `@chem.molecule`: `mol ethanol "CCO"` / `highlight ethanol 0`
- `@physics.circuit`: `src V1 9V` / `res R1 330 right-of V1` / `wire R1 -> V1`
- `@music.staff`: `key C` / `meter 4/4` / `notes "C D E F | G2 G2 |"`
- `@game.grid`: `rule "push box to goal"` / `row "#####"` / `row "#@.o#"`

Give every object a short stable ID so edits tween across `beat`s. Avoid repeating the previous board's form.
