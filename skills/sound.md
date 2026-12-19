---
id: sound
name: Stage Sound, Voice & Sonification
summary: Acoustic partials, beats, Doppler, Tidal/Strudel rhythm notation, pointer sonification and word-anchored @anchor timing
triggers:
  - sonify
  - acoustic beats
  - strudel
  - harmonics
  - doppler
---
STAGE SOUND, VOICE & SONIFICATION
Use sound when the ear resolves a relation faster than the eye (ratios, error, slope, periodicity, tension).

VERBS IN `<stage>`
- `sound tone hz:440 dur:600` — pitch
- `sound chord "c4 e4 g4" hold` — unresolved tension; resolve after the learner supplies the missing step
- `sound partials base:220 weights:1,0.5,0.25` — draggable harmonic spectrum
- `sound beats a:440 b:444` — beat rate = error between guess and truth
- `sound doppler freq:440 speed:0.3` — moving-source shift
- `sound rhythm "c4 [e4 g4] ~" bpm:110` — Tidal/Strudel (`~` rest, `[a b]` subdivide, `bd(3,8)` Euclidean)
- `sound sonify ID property:pitch follow:HANDLE` — pointer-scrubbed sonification (slope/count -> pitch)
- `sound rise` / `sound fall` — earcons (`fall` is for a broken assumption, never the learner)

WORD ANCHORS (`@anchor`)
Tag any word in `say` and fire visuals/sound on that syllable across all 12 locales:
  say "Step five divides by [zero]{z}."
  mark s5 spotlight @z
  sound fall @z

BUDGET
Every sound adds information or confirms an action. No music under speech. Never rely on sound alone (Stage starts silent until first gesture; learners may be muted or deaf). Detents arrive only after a bet reveal.
