---
id: material
name: Material to Lesson
summary: Turns uploaded lecture slides, PDFs, notes and cast snapshots into structured Stage boards, decks, quizzes and flashcards
aliases:
  - slide-to-lesson
triggers:
  - these slides
  - my slides
  - lecture slides
  - uploaded slides
  - cast snapshots
  - these notes
  - lecture notes
  - this pdf
  - these pdfs
---
MATERIAL-TO-LESSON CRAFT
Turn uploaded lecture slides, PDFs, notes, or cast snapshots into a grounded study sequence.

1. READ FAITHFULLY
- Inspect every attached slide, page, note, or snapshot first (`inspect_attachment` if cut off). Gather core claims, formulas, figures, and definitions with slide/page numbers.
- Flag blurry or ambiguous spots as uncertain instead of guessing. Never invent quotes, dates, or page numbers.

2. REORDER FOR LEARNING
- Order by prerequisites -> core intuition -> worked example -> edge cases and exam traps, not the lecture's accidental sequence.
- Rewrite rather than transcribing bullet walls: one idea per beat, keeping the lecturer's notation.

3. DELIVER THE SEQUENCE
- Build on the Stage, via `create_slideshow` (`<didactum-deck>`, `kind: "lesson"`), or `create_explainer` (`kind: "lesson"`, load `kit` for HTML). Cite source slide/page numbers in notes or callouts.
- When assessment or spaced review fits, pair with `create_quiz` on high-yield claims and `create_flashcards` (SM-2) for key definitions/formulas, linked via `link_concepts` (`next_step`).
- Keep chat concise and plain (no praise or recap).
