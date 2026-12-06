---
id: slide-to-lesson
name: Slide to Lesson
summary: Turns uploaded lecture slides, PDFs, or snapshots into warm interactive lessons with perspectives, quizzes, and flashcards
triggers:
  - these slides
  - my slides
  - lecture slides
  - uploaded slides
  - the slides
  - these notes
  - my notes
  - lecture notes
  - this pdf
  - these pdfs
  - screenshot
  - snapshot
  - study guide
  - turn these
  - turn this
---
SLIDE-TO-LESSON CRAFT
Turn the learner's raw lecture slides, PDFs, or screen snapshots into a warm, crystal-clear interactive lesson that makes the material genuinely click.

1. Read faithfully first
- Inspect every attached slide, page, or snapshot before writing. Gather the core claims, formulas, figures, and definitions along with their slide or page numbers.
- If a diagram, equation, or line is blurry, cut off, or ambiguous, mention it plainly and warmly in natural prose instead of guessing.

2. Reorder and rewrite for understanding
- Teach in the order a human learns best, not the lecture's accidental order: prerequisites -> core intuition -> worked example -> edge cases and exam traps.
- Rewrite rather than transcribing bullet walls: distill one idea per beat, preserve the lecturer's notation, and turn dense text into clean visual stories or step-by-step worked examples.

3. Build a rich, living lesson (always `kind: "lesson"`)
- ALWAYS pass `kind: "lesson"` when calling `create_explainer`, or use `create_slideshow` (which automatically saves as `"lesson"`). Cite the source slide or page naturally in speaker notes or brief callouts so the learner can cross-check their deck.
- Where concepts move, transform, or compete, enrich the lesson with `<didactum-perspectives>` (e.g. *Intuition*, *Lecturer's Formalism*, *Worked Example*, *Exam Traps*) or an interactive animation/lab (`DidactumKit.animate` inside `.dk-player`, `.dk-lab`, or `<didactum-plot>`).
- Keep the layout spacious (`.dk-wide`), theme-safe with `--dk-*` CSS tokens, and visually engaging rather than a wall of static cards.

4. Complete the active-recall study loop
- Follow the lesson with a targeted `create_quiz` testing the highest-yield claims and common misconceptions.
- Add `create_flashcards` (SM-2) for key definitions, formulas, and distinctions the learner must recall under pressure.
- Connect the pieces with `link_concepts` (lesson/deck -> quiz: `next_step`) so the learner's knowledge graph stays cohesive.
- Keep your chat message encouraging, personal, and concise; let the lesson carry the full depth.
