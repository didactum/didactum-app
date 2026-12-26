/**
 * Collision-free board layout and link routing. `crates/stage/src/layout.rs` mirrors the layout
 * half with the same constants, and both are held to `crates/stage/tests/fixtures/layout.json`.
 * Units are scene px and boxes are centre plus size. Sizes come only from the text, never from the
 * DOM, so a live, replayed and offline board land in the same places.
 */
import type { PlaceSpec } from './stage.js';

const GAP_X = 56;
const GAP_Y = 40;
const PAD = 14;
const HEAD = 38;
const STACK = 10;
export const LINE_HEIGHT = 19;
const X0 = 40;
const Y0 = 40;
const WRAP_X = 760;
const CLEAR = 12;

const WIDE_CHAR = /[\u1100-\u11ff\u2e80-\u9fff\uac00-\ud7af\uf900-\ufaff\uff00-\uff60]/;

export function textWidth(text: string, px: number): number {
  let width = 0;
  for (const ch of text) width += WIDE_CHAR.test(ch) ? px : px * 0.56;
  return width;
}

/** Greedy word wrap; a token wider than the line (CJK, a long formula) breaks between characters. */
export function wrapText(text: string, px: number, max: number): string[] {
  const out: string[] = [];
  let line = '';
  for (const word of text.split(/\s+/)) {
    if (!word) continue;
    const next = line ? `${line} ${word}` : word;
    if (textWidth(next, px) <= max) {
      line = next;
      continue;
    }
    if (line) out.push(line);
    line = '';
    for (const ch of word) {
      if (line && textWidth(line + ch, px) > max) {
        out.push(line);
        line = '';
      }
      line += ch;
    }
  }
  if (line || !out.length) out.push(line);
  return out;
}

export type NodeKind = 'put' | 'text';
export interface NodeSize {
  w: number;
  h: number;
  lines: number;
}

export function labelLines(kind: NodeKind, label: string): string[] {
  return kind === 'put' ? wrapText(label, 15, 190) : wrapText(label, 14, 260);
}

export function measureNode(kind: NodeKind, label: string): NodeSize {
  const lines = labelLines(kind, label);
  const px = kind === 'put' ? 15 : 14;
  const width = Math.max(...lines.map((line) => textWidth(line, px)));
  const extra = LINE_HEIGHT * (lines.length - 1);
  return kind === 'put'
    ? { w: Math.max(148, width + 28), h: 52 + extra, lines: lines.length }
    : { w: width + 12, h: 24 + extra, lines: lines.length };
}

export interface LayoutBox extends NodeSize {
  id: string;
  x: number;
  y: number;
  parent?: string;
}

const left = (b: LayoutBox) => b.x - b.w / 2;
const right = (b: LayoutBox) => b.x + b.w / 2;
const top = (b: LayoutBox) => b.y - b.h / 2;
const bottom = (b: LayoutBox) => b.y + b.h / 2;

export class BoardLayout {
  private boxes = new Map<string, LayoutBox>();

  get(id: string): LayoutBox | undefined {
    return this.boxes.get(id);
  }

  all(): LayoutBox[] {
    return [...this.boxes.values()];
  }

  private kids(id: string): LayoutBox[] {
    return this.all().filter((b) => b.parent === id);
  }

  hasKids(id: string): boolean {
    for (const b of this.boxes.values()) if (b.parent === id) return true;
    return false;
  }

  /** Where a parent's own label ends and its children start. */
  static headHeight(box: NodeSize): number {
    return HEAD + LINE_HEIGHT * (box.lines - 1);
  }

  /** Places a new node, or gives a known one the room its new text needs. */
  put(id: string, size: NodeSize, place: PlaceSpec): void {
    const had = this.boxes.get(id);
    if (had) {
      had.lines = size.lines;
      if (place.at === 'local') this.moveTo(had, place.x, place.y);
      if (size.w > had.w || size.h > had.h) this.resize(id, Math.max(size.w, had.w), Math.max(size.h, had.h));
      this.pack(id);
      return;
    }
    let b: LayoutBox = { id, x: 0, y: 0, ...size };
    const of = place.at === 'rel' ? this.boxes.get(place.of) : undefined;
    if (place.at === 'rel' && of) {
      if (place.rel === 'inside') {
        b.parent = of.id;
        this.boxes.set(id, b);
        this.pack(of.id);
        return;
      }
      const a = this.root(of);
      const dx = place.rel.includes('right') ? 1 : place.rel.includes('left') ? -1 : 0;
      const dy = place.rel.startsWith('below') ? 1 : place.rel.startsWith('above') ? -1 : 0;
      b.x = dx > 0 ? right(a) + GAP_X + b.w / 2 : dx < 0 ? left(a) - GAP_X - b.w / 2 : a.x;
      b.y = dy > 0 ? bottom(a) + GAP_Y + b.h / 2 : dy < 0 ? top(a) - GAP_Y - b.h / 2 : of.parent ? of.y : a.y;
      b = this.free(b, dx, dy);
    } else if (place.at === 'rel') {
      // A slider, or an id not drawn yet: the row nearest the controls.
      b.x = X0 + b.w / 2;
      b.y = this.lowest() + GAP_Y + b.h / 2;
    } else if (place.at === 'local') {
      b.x = place.x;
      b.y = place.y;
    } else {
      b = this.auto(b);
    }
    this.boxes.set(id, b);
  }

  /** Removes a node. Its children move up one level, and its parent closes the gap. */
  drop(id: string): void {
    const gone = this.boxes.get(id);
    if (!gone) return;
    this.boxes.delete(id);
    for (const b of this.boxes.values()) if (b.parent === id) b.parent = gone.parent;
    if (gone.parent) this.pack(gone.parent);
  }

  private moveTo(b: LayoutBox, x: number, y: number): void {
    const parent = b.parent;
    b.parent = undefined;
    b.x = x;
    b.y = y;
    if (parent) this.pack(parent);
    this.pack(b.id, true);
  }

  private root(box: LayoutBox): LayoutBox {
    let b = box;
    while (b.parent) b = this.boxes.get(b.parent)!;
    return b;
  }

  private lowest(): number {
    let y = Y0 - GAP_Y;
    for (const b of this.boxes.values()) y = Math.max(y, bottom(b));
    return y;
  }

  private hit(b: LayoutBox): LayoutBox | undefined {
    for (const o of this.boxes.values()) {
      if (o.id === b.id || o.parent) continue;
      const ox = Math.min(right(b), right(o)) - Math.max(left(b), left(o));
      const oy = Math.min(bottom(b), bottom(o)) - Math.max(top(b), top(o));
      if (ox > -CLEAR + 1e-6 && oy > -CLEAR + 1e-6) return o;
    }
    return undefined;
  }

  /** A blocked box keeps moving the way it was asked to go. */
  private free(b: LayoutBox, dx: number, dy: number): LayoutBox {
    for (let i = 0; i < 32; i++) {
      const o = this.hit(b);
      if (!o) return b;
      if (dy > 0) b.y = bottom(o) + GAP_Y + b.h / 2;
      else if (dy < 0) b.y = top(o) - GAP_Y - b.h / 2;
      else if (dx > 0) b.x = right(o) + GAP_X + b.w / 2;
      else b.x = left(o) - GAP_X - b.w / 2;
    }
    b.y = this.lowest() + GAP_Y + b.h / 2; // Below everything is always free.
    return b;
  }

  private auto(b: LayoutBox): LayoutBox {
    // The last row, if there is room on it; else a new one.
    const roots = this.all().filter((o) => !o.parent);
    const last = roots[roots.length - 1];
    if (last) {
      const beside = { ...b, x: right(last) + GAP_X + b.w / 2, y: last.y };
      if (right(beside) <= WRAP_X && !this.hit(beside)) return beside;
    }
    return { ...b, x: X0 + b.w / 2, y: this.lowest() + GAP_Y + b.h / 2 };
  }

  /** Left and top stay put; whatever is right of or below the box moves away. */
  private resize(id: string, w: number, h: number): void {
    const b = this.boxes.get(id)!;
    if (b.parent) {
      b.w = Math.max(w, b.w);
      b.h = Math.max(h, b.h);
      this.pack(b.parent);
      return;
    }
    const l = left(b);
    const t = top(b);
    const r = right(b);
    const bt = bottom(b);
    const dw = Math.max(0, w - b.w);
    const dh = Math.max(0, h - b.h);
    const toRight = new Set<string>();
    const below = new Set<string>();
    for (const o of this.boxes.values()) {
      if (o.parent || o.id === id) continue;
      if (left(o) >= r) toRight.add(o.id);
      if (top(o) >= bt) below.add(o.id);
    }
    // Roots are resolved before any of them moves.
    const roots = this.all().map((o) => [o, this.root(o).id] as const);
    for (const [o, root] of roots) {
      if (toRight.has(root)) o.x += dw;
      if (below.has(root)) o.y += dh;
    }
    b.w = Math.max(w, b.w);
    b.h = Math.max(h, b.h);
    b.x = l + b.w / 2;
    b.y = t + b.h / 2;
    this.pack(id, true);
  }

  /** Stacks a parent's children under its label, growing it first when they need more room. */
  private pack(id: string, grown = false): void {
    const p = this.boxes.get(id)!;
    const kids = this.kids(id);
    if (!kids.length) return;
    const head = BoardLayout.headHeight(p);
    const w = Math.max(p.w, ...kids.map((k) => k.w + PAD * 2));
    const h = head + kids.reduce((sum, k) => sum + k.h + STACK, 0) + PAD - STACK;
    if (!grown && (w > p.w || h > p.h)) {
      this.resize(id, w, Math.max(h, p.h));
      return;
    }
    let y = top(p) + head;
    for (const k of kids) {
      k.x = p.x;
      k.y = y + k.h / 2;
      y += k.h + STACK;
      this.pack(k.id, true);
    }
  }
}

/* ---- Link routing ---- */

export interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}
export type Point = [number, number];

function segmentHits([x1, y1]: Point, [x2, y2]: Point, b: Rect, pad = 4): boolean {
  let t0 = 0;
  let t1 = 1;
  const dx = x2 - x1;
  const dy = y2 - y1;
  for (const [p, q] of [
    [-dx, x1 - (b.x - b.w / 2 - pad)],
    [dx, b.x + b.w / 2 + pad - x1],
    [-dy, y1 - (b.y - b.h / 2 - pad)],
    [dy, b.y + b.h / 2 + pad - y1],
  ] as const) {
    if (p === 0) {
      if (q < 0) return false;
      continue;
    }
    const r = q / p;
    if (p < 0) {
      if (r > t1) return false;
      t0 = Math.max(t0, r);
    } else {
      if (r < t0) return false;
      t1 = Math.min(t1, r);
    }
  }
  return t1 > t0;
}

/** Where the line towards `(tx, ty)` leaves `b`, `pad` px outside it. */
function exitPoint(b: Rect, tx: number, ty: number, pad: number): Point {
  const dx = tx - b.x;
  const dy = ty - b.y;
  const k = Math.min((b.w / 2 + pad) / Math.abs(dx || 1e-9), (b.h / 2 + pad) / Math.abs(dy || 1e-9), 1);
  return [b.x + dx * k, b.y + dy * k];
}

/** Where the parallel-shifted line towards `(tx, ty)` exits `b`, `pad` px outside its expanded box. */
function exitShifted(b: Rect, tx: number, ty: number, pad: number, nx: number, ny: number, off: number): Point | null {
  const dx = tx - b.x;
  const dy = ty - b.y;
  const cx = b.x + nx * off;
  const cy = b.y + ny * off;
  const hx = b.w / 2 + pad;
  const hy = b.h / 2 + pad;
  let t0 = -Infinity;
  let t1 = Infinity;
  for (const [p, q] of [
    [-dx, cx - (b.x - hx)],
    [dx, b.x + hx - cx],
    [-dy, cy - (b.y - hy)],
    [dy, b.y + hy - cy],
  ] as const) {
    if (p === 0) {
      if (q < 0) return null;
      continue;
    }
    const r = q / p;
    if (p < 0) t0 = Math.max(t0, r);
    else t1 = Math.min(t1, r);
  }
  if (t1 < t0) return null;
  const t = Math.min(Math.max(t1, 0), 1);
  return [cx + t * dx, cy + t * dy];
}

/** A straight line clipped to both boxes, or around the nearer side/top/bottom when another box is in the way. */
export function routeLink(layout: BoardLayout, from: LayoutBox, to: LayoutBox, parallelOffset = 0): Point[] {
  const own = new Set<string>();
  for (const end of [from, to]) {
    for (let b: LayoutBox | undefined = end; b; b = b.parent ? layout.get(b.parent) : undefined) own.add(b.id);
  }
  const boxes = layout.all();
  const blockers = (path: Point[]) =>
    boxes.filter((o) => !own.has(o.id) && path.some((s, i) => i > 0 && segmentHits(path[i - 1]!, s, o)));
  const dx = to.x - from.x;
  const dy = to.y - from.y;
  const p0 = exitPoint(from, to.x, to.y, 2);
  const p1 = exitPoint(to, from.x, from.y, 8);
  const straight: Point[] = (() => {
    if (!parallelOffset) return [p0, p1];
    const len = Math.hypot(dx, dy) || 1;
    const nx = -dy / len;
    const ny = dx / len;
    const maxOff = Math.max(0, Math.min(from.w, from.h, to.w, to.h) / 2 - 6);
    const off = Math.sign(parallelOffset) * Math.min(Math.abs(parallelOffset), maxOff);
    const shiftedStart = exitShifted(from, to.x, to.y, 2, nx, ny, off);
    const shiftedEnd = exitShifted(to, from.x, from.y, 8, nx, ny, off);
    if (shiftedStart && shiftedEnd) return [shiftedStart, shiftedEnd];
    const clampAxis = (v: number, center: number, size: number) => {
      const inset = Math.min(6, size / 2);
      return Math.max(center - size / 2 + inset, Math.min(center + size / 2 - inset, v));
    };
    const shiftOnFace = (p: Point, box: LayoutBox): Point =>
      Math.abs(p[0] - box.x) > box.w / 2
        ? [p[0], clampAxis(p[1] + ny * off, box.y, box.h)]
        : [clampAxis(p[0] + nx * off, box.x, box.w), p[1]];
    return [shiftOnFace(p0, from), shiftOnFace(p1, to)];
  })();
  const inWay = blockers(straight);
  if (!inWay.length) return straight;
  const near = [from, to, ...boxes.filter((o) => own.has(o.id) || inWay.includes(o))];
  // For opposing long detours, prefer opposite sides so reverse cycle arrows do not stack.
  const sideOrder = parallelOffset && (dx || dy) < 0 ? [-1, 1] : [1, -1];
  const detours = [
    ...sideOrder.map((side) => {
      const x =
        side > 0 ? Math.max(...near.map((o) => o.x + o.w / 2)) + 22 : Math.min(...near.map((o) => o.x - o.w / 2)) - 22;
      const path: Point[] = [
        [from.x + side * (from.w / 2 + 2), from.y],
        [x, from.y],
        [x, to.y],
        [to.x + side * (to.w / 2 + 8), to.y],
      ];
      return {
        path,
        hits: blockers(path).length,
        length: Math.abs(x - from.x) + Math.abs(x - to.x) + Math.abs(dy),
      };
    }),
    ...sideOrder.map((side) => {
      const y =
        side > 0 ? Math.max(...near.map((o) => o.y + o.h / 2)) + 26 : Math.min(...near.map((o) => o.y - o.h / 2)) - 26;
      const path: Point[] = [
        [from.x, from.y + side * (from.h / 2 + 2)],
        [from.x, y],
        [to.x, y],
        [to.x, to.y + side * (to.h / 2 + 8)],
      ];
      return {
        path,
        hits: blockers(path).length,
        length: Math.abs(y - from.y) + Math.abs(y - to.y) + Math.abs(dx),
      };
    }),
  ];
  detours.sort((a, b) => a.hits - b.hits || a.length - b.length);
  return detours[0]!.hits < inWay.length ? detours[0]!.path : straight;
}

const overlaps = (a: Rect, b: Rect) => Math.abs(a.x - b.x) < (a.w + b.w) / 2 && Math.abs(a.y - b.y) < (a.h + b.h) / 2;

/**
 * The first spot along the route, longest segment first, that is clear of the line, its arrowhead
 * and every box and label in `taken`, and does not straddle the edge of a container in `frames`:
 * beside the line, then clear of both ends. With none free the label goes above everything.
 */
export function placeLinkLabel(path: Point[], width: number, ends: [Rect, Rect], taken: Rect[], frames: Rect[] = []): Rect {
  const w = width + 8;
  const h = 18;
  const clearance = Math.max(ends[0].h, ends[1].h) / 2 + 14;
  const segments = path.slice(1).map((end, i) => [path[i]!, end] as const);
  const length = ([[x1, y1], [x2, y2]]: (typeof segments)[number]) => Math.hypot(x2 - x1, y2 - y1);
  const last = segments[segments.length - 1]!;
  const [[px, py], [ex, ey]] = last;
  const back = 5 / (length(last) || 1);
  const head: Rect = { x: ex - (ex - px) * back, y: ey - (ey - py) * back, w: 14, h: 14 };
  const blocked = (spot: Rect) =>
    overlaps(head, spot) ||
    segments.some(([a, b]) => segmentHits(a, b, spot, 2)) ||
    taken.some((o) => overlaps(o, spot)) ||
    frames.some(
      (f) => overlaps(f, spot) && (Math.abs(spot.x - f.x) > (f.w - spot.w) / 2 || Math.abs(spot.y - f.y) > (f.h - spot.h) / 2),
    );
  for (const segment of [...segments].sort((a, b) => length(b) - length(a))) {
    const [[x1, y1], [x2, y2]] = segment;
    const dx = x2 - x1;
    const dy = y2 - y1;
    const long = length(segment) || 1;
    // Square off the line, far enough to clear it at any slope.
    const [nx, ny] = [-dy / long, dx / long];
    const off = (Math.abs(nx) * w + Math.abs(ny) * h) / 2 + 8;
    const square: Point[] = [
      [nx * off, ny * off],
      [-nx * off, -ny * off],
    ];
    const offsets: Point[] =
      Math.abs(dy) > Math.abs(dx)
        ? [[w / 2 + 10, 0], [-w / 2 - 10, 0], [w / 2 + 18, 0], [-w / 2 - 18, 0], ...square]
        : [[0, -12], [0, 14], [w / 2 + 10, 0], [-w / 2 - 10, 0], ...square, [0, -clearance], [0, clearance]];
    for (const t of [0.5, 0.35, 0.65, 0.2, 0.8]) {
      for (const [ox, oy] of offsets) {
        const spot = { x: x1 + dx * t + ox, y: y1 + dy * t + oy, w, h };
        if (!blocked(spot)) return spot;
      }
    }
  }
  const spot = { x: (path[0]![0] + path[path.length - 1]![0]) / 2, y: Math.min(...path.map((p) => p[1])) - h, w, h };
  while (blocked(spot)) spot.y -= h;
  return spot;
}
