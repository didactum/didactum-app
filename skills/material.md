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
- Build a slideshow (`make`, `kind: "slideshow"`) or a lesson; cite source slide and page numbers in notes.
- Follow it with a quiz on the high-yield claims and flashcards for definitions and formulas, linked with `link_concepts` (`next_step`).
- Keep chat concise and plain (no praise or recap).
