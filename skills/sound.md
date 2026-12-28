---
id: sound
name: Stage Sound, Voice & Word Anchors
summary: Board earcons (sound rise|fall), @audio.strudel note cycles, @kinetic reactive audio-visuals, @haptics.motif cues, and word-anchored @anchor timing
triggers:
  - strudel
  - rhythm pattern
  - earcon
  - word anchor
  - haptic motif
  - reactive visual
  - beat synced
---
STAGE SOUND, VOICE & WORD ANCHORS
Use sound when the ear resolves a relation faster than the eye (ratios, intervals, timing, tension).

BOARD EARCONS IN `<stage>`
- `sound rise` — upward earcon (confirmation, lift, or reveal)
- `sound fall` — downward earcon (for a broken assumption, never the learner)

RHYTHM & PITCH CYCLES (`@audio.strudel`)
Write one `note` line per voice; use note names (`c4`, `f#3`) and `~` for rests:
- `note "c4 e4 g4 c5" cycle:1600`
- `note "c3 ~ g3 ~" cycle:1600 voice:triangle` (voices: `sine`, `square`, `triangle`)
- Optional trailing `@anchor` fires the cycle on a spoken word.

SEMANTIC TACTILE CUES (`@haptics.motif`)
Never write raw vibration ms/Hz specs; use semantic cues (`feel:heavy|sticky|snap|detent` or `tick|snap|thud|detent`, up to 8 lines):
- `feel:heavy 0`
- `feel:detent 250`
- `feel:snap 500`

WORD ANCHORS (`@anchor`)
Tag any word in `say` and fire visuals, sound, or cues on that syllable across all 12 locales:
<stage>
scene "Dividing by zero"
write s5 "$a + b = b$"
mark s5 lie why:"Divided by a - b = 0."
say "Step five divides by [zero]{z}."
mark s5 reveal @z
sound fall @z
@audio.strudel
note "c4 e4 ~ g4" cycle:1600 voice:triangle @z
@end
@haptics.motif
feel:heavy 0
feel:snap 300
@end
</stage>

REACTIVE AUDIO-VISUALS (`@kinetic`)
Pair `bpm` and `react ... on:beat|audio:low|mid|high` with Strudel cycles so motion drift-locks to the clock (effect sounds like `sound:pop|bell|kick` bypass the analyzer so visuals never trigger themselves):
<stage>
scene "Beat-locked pulse"
@audio.strudel
note "c4 ~ g4 ~" cycle:1000 voice:sine
@end
@kinetic
bpm 120
shape orb circle r:28 grad:#38bdf8->#a78bfa glow:10
motion orb pulse beats:2 to:1.22 ease:sine
react orb on:beat do:pulse amount:1.15 sound:pop
@end
</stage>

BUDGET
Every sound adds information or confirms an action. No music under speech. Never rely on sound alone (Stage starts silent until first gesture; learners may be muted or deaf). Detents arrive only after a prediction is revealed.
