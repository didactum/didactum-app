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

2. Full-stage viewport (zero stat-card bloat)
- Put the playable stage ABOVE the fold (`>= 70%` of viewport height) inside `<section class="dk-wide dk-lab dk-game">`.
- Use ONE slim horizontal `.dk-game-hud` strip (`Score · Wave · Lives · Streak` + `Mute` + `Restart`) directly above `<canvas class="dk-canvas">`. NEVER stack a 2x2 grid of tall stat cards above the canvas.
- Draw a crisp `Play Again` button AND wire `R` to restart right on the Game Over / Victory overlay inside the stage, never buried below the fold.

3. Tactile loop, controls and contrast
- `requestAnimationFrame` with clamped `dt <= 0.05`, DPR-scaled `<canvas tabindex="0">`, click-to-focus.
- Wire BOTH keyboard (`A`/`D` or arrows, `Space`, `1-3`, `R`) AND mouse/touch pointer controls; call `e.preventDefault()` on `Space` and arrow keys during play so the stage never scrolls.
- Telegraph hazards, show hit flash, particles and streak callouts; optional soft `AudioContext` SFX unlocked on first user click/key with Mute toggle.
- Read `--dk-*` tokens (`bg`, `surface`, `fg`, `accent`, `good`, `bad`) so Chalkboard Dark and Parchment Light stay >= 7:1 contrast.

4. Diagnostic learning loop
- On a miss, flash a 1-line counterexample (`2(x+6) = 2x+12, not 2x+6`), escalate across 3 clear waves, and place a 3-question `<didactum-quiz>` below the game. File as `kind: "lesson"`.
