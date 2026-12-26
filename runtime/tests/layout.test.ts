// @ts-expect-error no @types/node in runtime package; vitest runs on Node
import { readFileSync } from 'node:fs';
// @ts-expect-error no @types/node in runtime package; vitest runs on Node
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { applyDeltaToState, createEmptyState, type WireOp } from '../src/stage.js';
import { BoardLayout, placeLinkLabel, routeLink, type Point, type Rect } from '../src/stageLayout.js';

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

describe('link labels', () => {
  const box = (x: number, y: number, w: number, h: number): Rect => ({ x, y, w, h });
  const hit = (a: Rect, b: Rect) => Math.abs(a.x - b.x) < (a.w + b.w) / 2 && Math.abs(a.y - b.y) < (a.h + b.h) / 2;
  /** Walks the segment a pixel at a time, so the check shares no geometry with the code under test. */
  const onLine = ([x1, y1]: Point, [x2, y2]: Point, r: Rect) => {
    const steps = Math.ceil(Math.hypot(x2 - x1, y2 - y1));
    return Array.from({ length: steps + 1 }, (_, i) => i / steps).some(
      (t) => hit(r, box(x1 + (x2 - x1) * t, y1 + (y2 - y1) * t, 0, 0)),
    );
  };

  it.each([
    {
      name: 'a short upright arrow (Bright faculae to Earth sunlight)',
      // The faculae box sits right under the one it points at.
      path: [[400, 139], [400, 108]] as Point[],
      ends: [box(400, 166, 150, 50), box(400, 75, 150, 50)] as [Rect, Rect],
      width: 56,
      upright: true,
    },
    {
      name: 'a four-point detour',
      path: [[122, 80], [96, 80], [96, 250], [118, 250]] as Point[],
      ends: [box(190, 80, 132, 40), box(180, 250, 108, 20)] as [Rect, Rect],
      width: 52,
      upright: true,
    },
    {
      name: 'a diagonal',
      path: [[100, 100], [220, 220]] as Point[],
      ends: [box(70, 80, 60, 40), box(260, 250, 80, 40)] as [Rect, Rect],
      width: 72,
      upright: false,
    },
  ])('keeps the words off the line and arrowhead of $name', ({ path, ends, width, upright }) => {
    const spot = placeLinkLabel(path, width, ends, [...ends]);
    path.slice(1).forEach((end, i) => expect(onLine(path[i]!, end, spot), `segment ${i}`).toBe(false));
    const [px, py] = path[path.length - 2]!;
    const [ex, ey] = path[path.length - 1]!;
    const back = 5 / Math.hypot(ex - px, ey - py);
    expect(hit(spot, box(ex - (ex - px) * back, ey - (ey - py) * back, 14, 14))).toBe(false);
    ends.forEach((end) => expect(hit(spot, end)).toBe(false));
    // Beside the long run of an upright route, not squeezed into a corner or parked above it all.
    if (upright) {
      const ys = path.map((p) => p[1]);
      expect(spot.y).toBeGreaterThan(Math.min(...ys));
      expect(spot.y).toBeLessThan(Math.max(...ys));
    }
  });
});

describe('cycle and bidirectional link routing', () => {
  it('routes a 4-node horizontal cycle return edge clear of intermediate nodes', () => {
    const layout = new BoardLayout();
    const size = { w: 148, h: 52, lines: 1 };
    layout.put('ocean', size, { at: 'auto' });
    layout.put('air', size, { at: 'rel', rel: 'right-of', of: 'ocean' });
    layout.put('living', size, { at: 'rel', rel: 'right-of', of: 'air' });
    layout.put('ground', size, { at: 'rel', rel: 'right-of', of: 'living' });
    const ocean = layout.get('ocean')!;
    const air = layout.get('air')!;
    const living = layout.get('living')!;
    const ground = layout.get('ground')!;
    expect(ocean.y).toBe(ground.y);

    const path = routeLink(layout, ground, ocean);
    expect(path.length).toBe(4);
    const detourY = path[1]![1];
    expect(path[2]![1]).toBe(detourY);
    expect(
      detourY > Math.max(air.y + air.h / 2, living.y + living.h / 2) ||
        detourY < Math.min(air.y - air.h / 2, living.y - living.h / 2),
    ).toBe(true);
  });

  it('separates opposing bidirectional links into distinct parallel lanes', () => {
    const layout = new BoardLayout();
    const size = { w: 148, h: 52, lines: 1 };
    layout.put('ocean', size, { at: 'auto' });
    layout.put('air', size, { at: 'rel', rel: 'right-of', of: 'ocean' });
    const ocean = layout.get('ocean')!;
    const air = layout.get('air')!;

    const forward = routeLink(layout, ocean, air, 8);
    const reverse = routeLink(layout, air, ocean, 8);
    expect(forward[0]![1]).toBe(forward[1]![1]);
    expect(reverse[0]![1]).toBe(reverse[1]![1]);
    expect(Math.abs(forward[0]![1] - reverse[0]![1])).toBeGreaterThanOrEqual(12);
  });

  it('keeps diagonal bidirectional endpoints strictly outside both boxes and separated', () => {
    const layout = new BoardLayout();
    const size = { w: 148, h: 52, lines: 1 };
    layout.put('a', size, { at: 'local', x: 0, y: 0 });
    layout.put('b', size, { at: 'local', x: 200, y: 100 });
    const a = layout.get('a')!;
    const b = layout.get('b')!;

    const forward = routeLink(layout, a, b, 8);
    const reverse = routeLink(layout, b, a, 8);
    const strictlyOutside = ([x, y]: Point, box: { x: number; y: number; w: number; h: number }) =>
      Math.abs(x - box.x) > box.w / 2 || Math.abs(y - box.y) > box.h / 2;

    expect(strictlyOutside(forward[0]!, a)).toBe(true);
    expect(strictlyOutside(forward[1]!, b)).toBe(true);
    expect(strictlyOutside(reverse[0]!, b)).toBe(true);
    expect(strictlyOutside(reverse[1]!, a)).toBe(true);

    // Perpendicular separation between opposing parallel lines.
    const fdx = forward[1]![0] - forward[0]![0];
    const fdy = forward[1]![1] - forward[0]![1];
    const sep =
      Math.abs(fdy * (reverse[0]![0] - forward[0]![0]) - fdx * (reverse[0]![1] - forward[0]![1])) /
      Math.hypot(fdx, fdy);
    expect(sep).toBeGreaterThanOrEqual(12);
  });
});
