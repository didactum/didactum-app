/**
 * The player for `<didactum-motion>` and `@motion`. A film arrives fully worked out
 * (`crates/render/src/motion/bake.rs`): every curve, spring, path and joint is already straight
 * lines between numbers, so all that happens here is reading them at a moment and drawing.
 *
 * With reduced motion nothing moves by itself: the film is its steps, each a still picture.
 */

import { SVG_NS } from './svgSafe.js';

/** `[secs, value, secs, value, ...]`; two values at one moment are a cut. */
type Knots = number[];
/** `[secs, from, to, mix]`: `to` over `from` by `mix`. */
type PaintKnot = [number, string, string, number];

interface Part {
  kind: string;
  text: string;
  anchor: string;
  d: string;
  corner: number;
  hold: Record<string, number>;
  run: Record<string, Knots>;
  fill: PaintKnot[];
  stroke: PaintKnot[];
}

interface Film {
  view: [number, number];
  secs: number;
  loop: boolean;
  steps: { t: number; rest: number; label: string }[];
  parts: Part[];
}

export interface MotionLabels {
  play: string;
  pause: string;
  next: string;
  step: string;
}

export interface MotionInteractEvent {
  kind: 'motion';
  id: string;
  /** Where the learner went, in seconds. */
  value: number;
  target: string;
}

export interface MotionOptions {
  labels?: Partial<MotionLabels>;
  onInteract?: (event: MotionInteractEvent) => void;
}

export interface MotionController {
  update: (spec: unknown) => void;
  destroy: () => void;
  setPaused: (paused: boolean) => void;
  isPaused: () => boolean;
  /** Draws the film at a moment and stays there. */
  seek: (secs: number) => void;
  refresh: () => void;
}

const KINDS = new Set(['circle', 'rect', 'text', 'line', 'arrow', 'path', 'limb']);
const TOKENS = new Set(['fg', 'muted', 'accent', 'on-accent', 'surface', 'bg', 'line', 'good', 'bad']);
const PATH_RE = /^[MLQCZ0-9 .\-]*$/;
const HEX_RE = /^#[0-9a-f]{6}$/;
const MAX_PARTS = 400;
const REDUCED = '(prefers-reduced-motion: reduce)';
const LABELS: MotionLabels = { play: 'Play', pause: 'Pause', next: 'Continue', step: 'Step' };
const ICONS = { play: 'M4 2.5v11l9-5.5z', pause: 'M4 3h3v10H4zM9 3h3v10H9z', next: 'M3 3v10l6-5zM10 3h2.5v10H10z' };

type Json = Record<string, unknown>;
const isNumber = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const isObject = (v: unknown): v is Json => typeof v === 'object' && v !== null && !Array.isArray(v);
const list = (v: unknown): unknown[] => (Array.isArray(v) ? v : []);
const word = (v: unknown): string => (typeof v === 'string' ? v : '');

function css(name: string): string {
  if (TOKENS.has(name)) return `var(--dk-${name})`;
  return HEX_RE.test(name) ? name : 'transparent';
}

function readPaint(raw: unknown): PaintKnot[] {
  return list(raw)
    .filter((k): k is PaintKnot => Array.isArray(k) && isNumber(k[0]) && isNumber(k[3]))
    .map((k) => [k[0], css(word(k[1])), css(word(k[2])), k[3]]);
}

/** Anything that is not a film this player can draw is left out, never thrown on. */
export function readFilm(raw: unknown): Film {
  const film = isObject(raw) ? raw : {};
  const view = list(film.view);
  const secs = isNumber(film.secs) ? Math.min(Math.max(film.secs, 0.1), 60) : 1;
  const steps = list(film.steps)
    .filter(isObject)
    .filter((s) => isNumber(s.t) && isNumber(s.rest))
    .map((s) => ({ t: s.t as number, rest: s.rest as number, label: word(s.label) }));
  const parts = list(film.parts)
    .slice(0, MAX_PARTS)
    .filter(isObject)
    .filter((p) => KINDS.has(word(p.kind)) && PATH_RE.test(word(p.d)))
    .map((p): Part => {
      const hold = Object.entries(isObject(p.hold) ? p.hold : {}).filter(([, v]) => isNumber(v));
      const run = Object.entries(isObject(p.run) ? p.run : {}).filter(
        ([, k]) => Array.isArray(k) && k.length >= 2 && k.length % 2 === 0 && k.every(isNumber),
      );
      return {
        kind: word(p.kind),
        text: word(p.text),
        anchor: word(p.anchor) || 'middle',
        d: word(p.d),
        corner: isNumber(p.corner) ? p.corner : 0,
        hold: Object.fromEntries(hold) as Record<string, number>,
        run: Object.fromEntries(run) as Record<string, Knots>,
        fill: readPaint(p.fill),
        stroke: readPaint(p.stroke),
      };
    });
  return {
    view: isNumber(view[0]) && isNumber(view[1]) && view[0] > 0 && view[1] > 0 ? [view[0], view[1]] : [480, 270],
    secs,
    loop: film.loop === true,
    steps: steps.length > 0 ? steps : [{ t: 0, rest: secs, label: '' }],
    parts,
  };
}

/** The last of `count` moments that is not after `t`, or -1. */
function lastAt(count: number, time: (i: number) => number, t: number): number {
  let lo = 0;
  let hi = count;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (time(mid) <= t) lo = mid + 1;
    else hi = mid;
  }
  return lo - 1;
}

export function knotAt(knots: Knots, t: number): number {
  const count = knots.length / 2;
  const i = lastAt(count, (k) => knots[k * 2], t);
  if (i < 0) return knots[1];
  if (i === count - 1) return knots[i * 2 + 1];
  const [t0, v0, t1, v1] = knots.slice(i * 2, i * 2 + 4);
  return v0 + ((v1 - v0) * (t - t0)) / (t1 - t0);
}

function paintAt(knots: PaintKnot[], t: number): string {
  if (knots.length === 0) return 'transparent';
  const i = Math.max(0, lastAt(knots.length, (k) => knots[k][0], t));
  const [t0, from, to, m0] = knots[i];
  const next = knots[i + 1];
  if (from === to) return from;
  const blends = next && next[1] === from && next[2] === to && next[0] > t0;
  const mix = blends ? m0 + ((next[3] - m0) * (Math.max(t, t0) - t0)) / (next[0] - t0) : m0;
  return `color-mix(in srgb, ${to} ${Math.round(mix * 1000) / 10}%, ${from})`;
}

const round = (v: number): number => Math.round(v * 100) / 100;

function svg<K extends keyof SVGElementTagNameMap>(tag: K, attrs: Record<string, string> = {}): SVGElementTagNameMap[K] {
  const el = document.createElementNS(SVG_NS, tag);
  for (const [name, value] of Object.entries(attrs)) el.setAttribute(name, value);
  return el;
}

function html<K extends keyof HTMLElementTagNameMap>(tag: K, attrs: Record<string, string> = {}): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  for (const [name, value] of Object.entries(attrs)) el.setAttribute(name, value);
  return el;
}

/** One drawn part: its elements, and only the attributes that changed since the last frame. */
class Drawn {
  readonly root = svg('g');
  private readonly body: SVGElement;
  private readonly head: SVGElement | null = null;
  private readonly was = new Map<string, string>();

  constructor(private readonly part: Part) {
    const { kind } = part;
    if (kind === 'circle' || kind === 'rect' || kind === 'text') this.body = svg(kind);
    else this.body = svg('path', { 'stroke-linecap': 'round', 'stroke-linejoin': 'round' });
    if (kind === 'text') {
      this.body.textContent = part.text;
      this.body.setAttribute('text-anchor', part.anchor);
      this.body.setAttribute('dominant-baseline', 'central');
    } else if (kind === 'path') {
      this.body.setAttribute('d', part.d);
      this.body.setAttribute('pathLength', '1');
    } else if (kind === 'rect' && part.corner > 0) {
      this.body.setAttribute('rx', String(part.corner));
    }
    this.root.append(this.body);
    if (kind === 'arrow') {
      this.head = svg('path');
      this.root.append(this.head);
    }
  }

  private set(el: SVGElement, name: string, value: string | number): void {
    const text = typeof value === 'number' ? String(round(value)) : value;
    const key = `${el === this.head ? 'head' : el === this.root ? 'root' : ''}${name}`;
    if (this.was.get(key) === text) return;
    this.was.set(key, text);
    // Colours are styles, not attributes: only CSS resolves `var()`.
    if (name === 'fill' || name === 'stroke') el.style.setProperty(name, text);
    else el.setAttribute(name, text);
  }

  draw(t: number): void {
    const { part, body, root } = this;
    const get = (name: string, rest: number): number => (part.run[name] ? knotAt(part.run[name], t) : (part.hold[name] ?? rest));
    const [x, y, drawn, weight] = [get('x', 0), get('y', 0), get('draw', 1), get('weight', 3)];
    const [fill, stroke] = [paintAt(part.fill, t), paintAt(part.stroke, t)];
    this.set(root, 'opacity', drawn <= 0.001 ? 0 : get('opacity', 1));
    this.set(body, 'fill', part.kind === 'line' || part.kind === 'arrow' || part.kind === 'limb' ? 'none' : fill);
    this.set(body, 'stroke', stroke);
    this.set(body, 'stroke-width', stroke === 'transparent' ? 0 : weight);

    if (part.kind === 'limb') {
      const at = (a: string, b: string): string => `${round(get(a, x))} ${round(get(b, y))}`;
      this.set(body, 'd', `M${round(x)} ${round(y)}L${at('jx', 'jy')}L${at('tx', 'ty')}`);
      return;
    }
    if (part.kind === 'line' || part.kind === 'arrow') {
      const [dx, dy] = [(get('ex', x) - x) * drawn, (get('ey', y) - y) * drawn];
      const length = Math.hypot(dx, dy);
      const tip = this.head ? Math.min(6 + weight * 2.5, length) : 0;
      const keep = length > 0 ? (length - tip * 0.8) / length : 0;
      this.set(body, 'd', `M${round(x)} ${round(y)}L${round(x + dx * keep)} ${round(y + dy * keep)}`);
      if (this.head) {
        const [ux, uy] = length > 0 ? [(dx / length) * tip, (dy / length) * tip] : [0, 0];
        const corner = (side: number): string => `${round(x + dx - ux - uy * 0.5 * side)} ${round(y + dy - uy + ux * 0.5 * side)}`;
        this.set(this.head, 'd', `M${round(x + dx)} ${round(y + dy)}L${corner(1)}L${corner(-1)}Z`);
        this.set(this.head, 'fill', stroke);
      }
      return;
    }
    this.set(root, 'transform', `translate(${round(x)} ${round(y)}) rotate(${round(get('rotate', 0))}) scale(${Math.round(get('scale', 1) * 1000) / 1000})`);
    if (part.kind === 'circle') {
      this.set(body, 'r', get('r', 0));
    } else if (part.kind === 'rect') {
      const [w, h] = [get('w', 0), get('h', 0)];
      this.set(body, 'width', w);
      this.set(body, 'height', h);
      this.set(body, 'x', -w / 2);
      this.set(body, 'y', -h / 2);
    } else if (part.kind === 'text') {
      this.set(body, 'font-size', get('size', 16));
    } else if (part.run.draw || part.hold.draw !== undefined) {
      this.set(body, 'stroke-dasharray', '1 1');
      this.set(body, 'stroke-dashoffset', String(Math.round((1 - drawn) * 1000) / 1000));
    }
  }
}

export function mountMotion(host: HTMLElement, spec: unknown, opts: MotionOptions = {}): MotionController {
  const labels = { ...LABELS, ...opts.labels };
  const media = typeof window !== 'undefined' && typeof window.matchMedia === 'function' ? window.matchMedia(REDUCED) : null;
  let film = readFilm(spec);
  let drawn: Drawn[] = [];
  let now = 0;
  let playing = false;
  let still = media?.matches ?? false;
  /** The learner has taken over; nothing starts by itself again. */
  let touched = false;
  let onScreen = true;
  let frame: number | null = null;
  let lastMs = 0;
  let destroyed = false;

  const figure = svg('svg', { class: 'stage-motion-figure', role: 'img', preserveAspectRatio: 'xMidYMid meet' });
  const dock = html('div', { class: 'stage-motion-dock', role: 'group' });
  const button = html('button', { type: 'button', class: 'stage-motion-play' });
  const icon = svg('path', { fill: 'currentColor' });
  const iconBox = svg('svg', { viewBox: '0 0 16 16', width: '16', height: '16', 'aria-hidden': 'true' });
  iconBox.append(icon);
  button.append(iconBox);
  const dots = html('div', { class: 'stage-motion-steps' });
  const scrub = html('input', { type: 'range', class: 'stage-motion-scrub', min: '0', 'aria-label': labels.step });
  const caption = html('span', { class: 'stage-motion-caption', 'aria-hidden': 'true' });
  dock.append(button, dots, scrub, caption);
  host.append(figure, dock);

  /** The step on show: a still sits a hair before the next step starts, so it counts as its own. */
  const current = (): number => Math.max(0, lastAt(film.steps.length, (i) => film.steps[i].t, now));
  const nameOf = (i: number): string => film.steps[i].label || `${labels.step} ${i + 1}`;

  const draw = (): void => {
    for (const part of drawn) part.draw(now);
    const step = current();
    [...dots.children].forEach((dot, i) => {
      if (i === step) dot.setAttribute('aria-current', 'step');
      else dot.removeAttribute('aria-current');
    });
    scrub.value = String(still ? step : round(now));
    scrub.setAttribute('aria-valuetext', nameOf(step));
    caption.textContent = film.steps[step].label;
  };

  const syncButton = (): void => {
    const what = still ? 'next' : playing ? 'pause' : 'play';
    icon.setAttribute('d', ICONS[what]);
    button.setAttribute('aria-label', labels[what]);
  };

  const stopFrames = (): void => {
    if (frame !== null) cancelAnimationFrame(frame);
    frame = null;
  };

  const tick = (ms: number): void => {
    frame = null;
    if (!playing || !onScreen) return;
    // A tab that slept does not skip ahead.
    now += lastMs > 0 ? Math.min((ms - lastMs) / 1000, 0.1) : 0;
    lastMs = ms;
    if (now >= film.secs) {
      if (film.loop) {
        now %= film.secs;
      } else {
        now = film.secs;
        playing = false;
        syncButton();
      }
    }
    draw();
    run();
  };

  const run = (): void => {
    if (playing && onScreen && !still && frame === null && !destroyed) frame = requestAnimationFrame(tick);
  };

  const setPlaying = (next: boolean): void => {
    const start = next && !still;
    if (start === playing) return;
    if (start && now >= film.secs) now = 0;
    playing = start;
    lastMs = 0;
    if (!playing) stopFrames();
    syncButton();
    run();
  };

  const seek = (secs: number): void => {
    setPlaying(false);
    now = Math.min(Math.max(secs, 0), film.secs);
    if (still) now = film.steps[current()].rest;
    draw();
  };

  const tell = (): void => {
    opts.onInteract?.({ kind: 'motion', id: 'motion', value: round(now), target: nameOf(current()) });
  };

  const goTo = (step: number): void => {
    touched = true;
    seek(film.steps[step].t);
    if (!still) setPlaying(true);
    tell();
  };

  const build = (): void => {
    figure.setAttribute('viewBox', `0 0 ${film.view[0]} ${film.view[1]}`);
    const said = [...film.steps.map((s) => s.label), ...film.parts.map((p) => p.text)].filter(Boolean);
    figure.setAttribute('aria-label', [...new Set(said)].join('. '));
    drawn = film.parts.map((part) => new Drawn(part));
    figure.replaceChildren(...drawn.map((d) => d.root));
    const steps = film.steps.length;
    dots.replaceChildren(
      ...(steps > 1 ? film.steps : []).map((_, i) => {
        const dot = html('button', { type: 'button', class: 'stage-motion-step', 'aria-label': nameOf(i), title: nameOf(i) });
        dot.addEventListener('click', () => goTo(i));
        return dot;
      }),
    );
    scrub.max = String(still ? steps - 1 : film.secs);
    scrub.step = still ? '1' : '0.01';
    // One still picture has nowhere to go.
    dock.toggleAttribute('hidden', still && steps < 2);
    host.toggleAttribute('data-still', still);
    if (still) now = film.steps[current()].rest;
    now = Math.min(now, film.secs);
    syncButton();
    draw();
  };

  button.addEventListener('click', () => {
    touched = true;
    if (still) goTo((current() + 1) % film.steps.length);
    else setPlaying(!playing);
  });
  scrub.addEventListener('input', () => {
    touched = true;
    const to = Number(scrub.value);
    seek(still ? film.steps[Math.min(to, film.steps.length - 1)].t : to);
  });
  scrub.addEventListener('change', tell);

  const onMedia = (): void => {
    setPlaying(false);
    still = media?.matches ?? false;
    build();
  };
  media?.addEventListener?.('change', onMedia);

  let watcher: IntersectionObserver | null = null;
  if (typeof IntersectionObserver === 'function') {
    onScreen = false;
    watcher = new IntersectionObserver(
      (entries) => {
        onScreen = entries[entries.length - 1].isIntersecting;
        lastMs = 0;
        if (onScreen) run();
        else stopFrames();
      },
      { threshold: 0.4 },
    );
    watcher.observe(host);
  }

  build();
  setPlaying(true);

  return {
    update(next) {
      if (destroyed) return;
      const ended = now >= film.secs;
      film = readFilm(next);
      build();
      // A film still being written keeps going as it grows.
      if (!touched && ended && now < film.secs) setPlaying(true);
    },
    destroy() {
      if (destroyed) return;
      destroyed = true;
      playing = false;
      stopFrames();
      watcher?.disconnect();
      media?.removeEventListener?.('change', onMedia);
      figure.remove();
      dock.remove();
    },
    setPaused: (paused) => setPlaying(!paused),
    isPaused: () => !playing,
    seek,
    refresh: draw,
  };
}
