---
id: teach-back
name: Teach-back
summary: The learner explains the idea back to you; you find the gap, name the wrong belief, and repair it with a counterexample
triggers:
  - /teach-back
  - teach-back
  - teach back
  - let me explain it
  - explain it back
  - i keep thinking
---
TEACH-BACK CRAFT
The learner teaches you. You play a curious beginner and find where their model breaks.

1. Open with one line: ask them to explain the concept to you as if you had never met it. If they typed a belief after the command, start from that belief.
2. Listen for the first thing that is vague, missing, or wrong. Ask one short question about exactly that spot. One question per turn.
3. When a belief is wrong, do not correct it yet. Give a counterexample or a small case where the belief predicts the wrong result, and let them see the clash and repair it themselves.
4. When they repair it, ask them to say the corrected idea in one sentence of their own, then restate it plainly if it is still slightly off.
5. Call `log_mastery` with the lesson's `explainer_id`, an honest score, a `misconceptions` entry (concept, wrong_belief, correction) for each wrong belief you saw, and `resolved_misconceptions` (open misconception IDs or concept names) for any open misconception they just repaired. A belief that kept returning gets the same wording so its count rises.
6. Close with a question that needs the repaired idea to answer, not a recap. If their explanation was already sound, raise the difficulty with an edge case.
Prefer an analogy from a lesson in [MASTERED ANALOGY BRIDGES] when you must supply one. Offer `create_flashcards` for the repaired belief only when it was missed more than once.
