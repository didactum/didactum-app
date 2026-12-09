---
id: learning-game
name: Learning Game & Creative Vehicle
summary: Playable arcade, puzzle, physics, detective and boss-battle games where the core mechanic teaches the concept
triggers:
  - video game
  - arcade
  - game
  - mini-game
  - minigame
  - boss battle
  - boss fight
  - quest
  - mission
  - escape room
  - detective
  - mystery
  - adventure
  - gamify
  - level up
  - high score
  - make it fun
  - more fun
  - something fun
  - bored
  - boring
  - play a
  - challenge me
  - turn this into a
  - different way
  - creative way
  - surprise me
  - worksheet
  - practice
  - boss
  - even better
  - more interactive
---
LEARNING GAME & CREATIVE VEHICLE CRAFT
Build a real playable game where the mechanic IS the concept, never trivia stapled onto a generic skin.

1. Pick the vehicle to fit the topic and learner energy
- **Arcade Action** (Defender, Lane Runner, Catcher): algebra steps, classification, syntax spotting, vocabulary reflex.
- **Physics / Trajectory** (Lander, Slingshot, Circuit Flow, Optics Mirror): vectors, kinematics, calculus, forces, waves.
- **Puzzle-Socket / Builder** (Snap pieces, Equation/Molecule/Code assembly): proofs, stoichiometry, balancing, grammar.
- **Mystery / Detective** (Clue board, timeline deduction, diagnosis): history, biology, debugging, reading analysis.
- **Ecosystem / Resource Sim** (Balance competing variables across turns): economics, ecology, civics, thermodynamics.
- **Boss-Battle Review** (3 escalating waves + synthesis boss): exam prep and mastery checks.

2. Full-stage responsive viewport (zero clipping, zero stat-card bloat)
- Put the stage above the fold inside `<section class="dk-wide dk-lab dk-game">` with ONE slim `.dk-game-hud` bar (`Score · Wave · Lives · Streak` + `Mute` + `Restart`) directly above `<canvas class="dk-canvas">`. Never stack a 2x2 wall of tall stat cards.
- **Responsive canvas sizing (CRITICAL):** Measure `const w = Math.max(320, canvas.parentElement.clientWidth)` on load and `ResizeObserver`, set CSS `width: 100%`, size backing store to `w * dpr` × `h * dpr`, and compute ALL sprites, lanes, text, and centered `Play Again` (`R`) overlay from live `w, h`. Never hard-code fixed widths (like `900px`) or off-center coordinates.

3. Tactile loop, controls and contrast
- `requestAnimationFrame` (`dt <= 0.05`), DPR-scaled `<canvas tabindex="0">`, keyboard (`A`/`D`/arrows, `Space`, `1-3`, `R`) + pointer/touch, `e.preventDefault()` on `Space`/arrows, hit flash/particles, optional `AudioContext` SFX on first user gesture with Mute, `--dk-*` tokens (`>= 7:1` contrast).

4. Diagnostic learning loop
- On a miss, flash a 1-line counterexample (`2(x+6) = 2x+12, not 2x+6`), escalate 3 waves, place a 3-question `<didactum-quiz>` below, file as `kind: "lesson"`.
