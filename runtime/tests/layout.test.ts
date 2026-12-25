// @ts-expect-error no @types/node in runtime package; vitest runs on Node
import { readFileSync } from 'node:fs';
// @ts-expect-error no @types/node in runtime package; vitest runs on Node
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { applyDeltaToState, createEmptyState, type WireOp } from '../src/stage.js';

declare const __dirname: string;

interface Board {
  name: string;
  ops: WireOp[];
  boxes: Record<string, [number, number, number, number]>;
}

// `crates/stage` audits the same file with its own copy of the layout.
const { boards } = JSON.parse(
  readFileSync(resolve(__dirname, '../../crates/stage/tests/fixtures/layout.json'), 'utf8'),
) as { boards: Board[] };

describe('board layout', () => {
  it.each(boards)('places $name where the audit expects it', ({ ops, boxes }) => {
    const state = createEmptyState();
    applyDeltaToState(state, { seq: 1, ir: 1, frame: '', ops });
    const got = Object.fromEntries([...state.nodes.values()].map((n) => [n.id, [n.x, n.y, n.w, n.h]]));
    expect(Object.keys(got).sort()).toEqual(Object.keys(boxes).sort());
    for (const [id, want] of Object.entries(boxes)) {
      want.forEach((value, i) => expect(Math.abs(got[id]![i]! - value), `${id}[${i}]`).toBeLessThanOrEqual(0.5));
    }
  });
});
