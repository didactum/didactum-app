import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { sm2Interval } from '../src/components/ReviewDeck';
import type { FlashcardRating } from '../src/types';

/** Every row is what `compute_sm2` returns: [ease (null = not finite), intervalDays, repetitions, rating, next interval]. */
const rows: [number | null, number, number, FlashcardRating, number][] = JSON.parse(
  readFileSync(new URL('../../crates/db/tests/fixtures/sm2_contract.json', import.meta.url), 'utf8'),
);

describe('rating previews', () => {
  it('give the interval the scheduler gives, over every fixture row', () => {
    const wrong = rows.filter(([ease, intervalDays, repetitions, rating, want]) => {
      const card = { easeFactor: ease ?? Number.NaN, intervalDays, repetitions };
      return sm2Interval(card, rating) !== want;
    });
    expect(rows.length).toBeGreaterThan(2000);
    expect(wrong).toEqual([]);
  });
});
