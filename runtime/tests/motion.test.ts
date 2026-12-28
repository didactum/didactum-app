import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { knotAt, mountMotion, readFilm, type MotionInteractEvent } from '../src/motion.js';
import { DidactumMotionElement, DidactumStage } from '../src/stage.js';

/** Shaped as `crates/render/src/motion/bake.rs` writes it. */
const FILM = {
  version: 1,
  view: [480, 270],
  secs: 4,
  loop: false,
  steps: [
    { t: 0, rest: 1.999, label: 'Let go' },
    { t: 2, rest: 3.999, label: 'Land' },
  ],
  parts: [
    {
      id: 'ball',
      kind: 'circle',
      hold: { x: 90, r: 14, weight: 3 },
      run: { y: [0, 50, 2, 210], opacity: [0, 1, 3, 1, 3, 0.4] },
      fill: [[0, 'accent', 'bad', 0], [2, 'accent', 'bad', 1]],
      stroke: [[0, 'none', 'none', 0]],
    },
    { id: 'law', kind: 'text', text: 'Speed grows', hold: { x: 300, y: 90, size: 20 }, fill: [[0, 'fg', 'fg', 0]], stroke: [] },
    { id: 'push', kind: 'arrow', hold: { x: 10, y: 20, ex: 110, ey: 20, weight: 4 }, fill: [], stroke: [[0, '#ff0000', '#ff0000', 0]] },
  ],
};

let reduced = false;
let onMedia: (() => void) | null = null;
let frames: ((ms: number) => void)[] = [];
let clock = 0;

/** Runs `secs` of animation frames at 50 a second. */
function run(secs: number): void {
  for (let i = 0; i < Math.round(secs * 50); i += 1) {
    clock += 20;
    for (const frame of frames.splice(0)) frame(clock);
  }
}

beforeEach(() => {
  reduced = false;
  frames = [];
  clock = 1000;
  vi.stubGlobal('requestAnimationFrame', (f: (ms: number) => void) => frames.push(f));
  vi.stubGlobal('cancelAnimationFrame', () => frames.splice(0));
  window.matchMedia = ((query: string) => ({
    get matches() {
      return query.includes('reduce') && reduced;
    },
    addEventListener: (_: string, f: () => void) => (onMedia = f),
    removeEventListener: () => (onMedia = null),
  })) as unknown as typeof window.matchMedia;
});

afterEach(() => {
  vi.unstubAllGlobals();
  document.body.replaceChildren();
});

function mount(film: unknown = FILM) {
  const host = document.createElement('div');
  document.body.append(host);
  const told: MotionInteractEvent[] = [];
  const player = mountMotion(host, film, { onInteract: (e) => told.push(e) });
  const one = <T extends Element>(q: string): T => host.querySelector<T>(q)!;
  return {
    host,
    player,
    told,
    y: () => Number(/translate\(\S+ (\S+)\)/.exec(one('svg.stage-motion-figure g').getAttribute('transform')!)![1]),
    play: one<HTMLButtonElement>('.stage-motion-play'),
    scrub: one<HTMLInputElement>('.stage-motion-scrub'),
    dots: [...host.querySelectorAll<HTMLButtonElement>('.stage-motion-step')],
    one,
  };
}

describe('motion player', () => {
  it('reads knots as straight lines, and two values at one moment as a cut', () => {
    const knots = [0, 1, 3, 1, 3, 0.4];
    expect([-1, 0, 2.999, 3, 9].map((t) => knotAt(knots, t))).toEqual([1, 1, 1, 0.4, 0.4]);
    expect(knotAt([1, 0, 2, 10], 1.25)).toBe(2.5);
  });

  it('plays once from the start, rests on the last frame, and plays again', () => {
    const { y, play, player, one } = mount();
    expect(y()).toBe(50);
    expect(play.getAttribute('aria-label')).toBe('Pause');
    run(1.02);
    expect(y()).toBeCloseTo(130, 0);
    expect(one('.stage-motion-caption').textContent).toBe('Let go');
    run(5);
    expect([y(), player.isPaused(), play.getAttribute('aria-label')]).toEqual([210, true, 'Play']);
    expect(frames).toHaveLength(0);
    play.click();
    run(0.1);
    expect(y()).toBeLessThan(70);
  });

  it('scrubs to a moment and stays, and a step plays from its start', () => {
    const { y, scrub, dots, player, told } = mount();
    scrub.value = '1.5';
    scrub.dispatchEvent(new Event('input'));
    scrub.dispatchEvent(new Event('change'));
    expect([y(), player.isPaused(), scrub.getAttribute('aria-valuetext')]).toEqual([170, true, 'Let go']);
    run(1);
    expect(y()).toBe(170);
    dots[1].click();
    expect([y(), player.isPaused(), dots[1].getAttribute('aria-current')]).toEqual([210, false, 'step']);
    expect(told.map((e) => [e.target, e.value])).toEqual([['Let go', 1.5], ['Land', 2]]);
  });

  it('paints with the theme, so a change of theme needs no redraw', () => {
    const { host, player } = mount();
    const [circle, text] = [host.querySelector('circle')!, host.querySelector('text')!];
    expect(text.style.getPropertyValue('fill')).toBe('var(--dk-fg)');
    const set = vi.spyOn(circle.style, 'setProperty');
    player.seek(1);
    expect(set).toHaveBeenCalledWith('fill', 'color-mix(in srgb, var(--dk-bad) 50%, var(--dk-accent))');
    expect(host.querySelectorAll('g')[2].children).toHaveLength(2);
  });

  it('shows each step as a still with reduced motion, and never asks for a frame', () => {
    reduced = true;
    const { y, play, scrub, dots, player } = mount();
    expect([y(), scrub.max, scrub.step, play.getAttribute('aria-label')]).toEqual([209.92, '1', '1', 'Continue']);
    play.click();
    expect([dots[1].getAttribute('aria-current'), scrub.value]).toEqual(['step', '1']);
    scrub.value = '0';
    scrub.dispatchEvent(new Event('input'));
    expect(dots[0].getAttribute('aria-current')).toBe('step');
    dots[1].click();
    player.setPaused(false);
    expect([frames.length, player.isPaused()]).toEqual([0, true]);

    reduced = false;
    onMedia!();
    expect(scrub.max).toBe('4');
    play.click();
    expect(frames).toHaveLength(1);
  });

  it('stops at once when reduced motion is switched on mid-play', () => {
    const { player } = mount();
    run(0.5);
    reduced = true;
    onMedia!();
    expect([frames.length, player.isPaused()]).toEqual([0, true]);
  });

  it('keeps going as a film grows, unless the learner took over', () => {
    const { player, y, scrub } = mount({ ...FILM, secs: 0.2, steps: [] });
    run(1);
    expect(player.isPaused()).toBe(true);
    player.update(FILM);
    expect(player.isPaused()).toBe(false);
    run(1);
    expect(y()).toBeGreaterThan(100);
    scrub.value = '4';
    scrub.dispatchEvent(new Event('input'));
    player.update({ ...FILM, secs: 6 });
    expect(player.isPaused()).toBe(true);
    player.destroy();
    expect(document.querySelector('.stage-motion-dock')).toBeNull();
  });

  it('draws nothing it was not sent as a film', () => {
    const film = readFilm({
      secs: 'x',
      parts: [
        { kind: 'image' },
        { kind: 'path', d: 'M0 0" onload="x' },
        null,
        { kind: 'circle', hold: { x: 'NaN' }, run: { y: [1] }, fill: [[0, 'url(#x)', 'red;}', 0]] },
      ],
    });
    expect(film.parts).toHaveLength(1);
    expect(film.parts[0]).toMatchObject({ hold: {}, run: {}, fill: [[0, 'transparent', 'transparent', 0]] });
    expect(() => mount(null)).not.toThrow();
  });
});

describe('motion on the Stage and in a lesson', () => {
  it('mounts from a delta, fills the Stage, pauses with it and says where the learner went', () => {
    const stage = new DidactumStage();
    const said: string[] = [];
    (stage as unknown as { _onContext: (c: { stage: string }) => void })._onContext = (c) => said.push(c.stage);
    document.body.append(stage);
    const send = (seq: number, json: unknown) =>
      stage.applyDelta({ stage: 's', seq, ir: 1, frame: 'motion', ops: [{ op: 'embed', id: 'motion.motion', tag: 'didactum-motion', json }] } as never);
    send(1, FILM);
    expect(stage.querySelectorAll('.stage-motion-host .stage-motion-dock')).toHaveLength(1);
    expect(stage.classList.contains('ds-full-bleed')).toBe(true);
    send(2, { ...FILM, secs: 9 });
    expect(stage.querySelectorAll('.stage-motion-host')).toHaveLength(1);
    expect(stage.querySelector<HTMLInputElement>('.stage-motion-scrub')!.max).toBe('9');
    stage.querySelectorAll<HTMLButtonElement>('.stage-motion-step')[1].click();
    expect(said).toContain('[STAGE] explore motion.motion step=Land at 2s');
    stage.destroy();
  });

  it('hydrates `<didactum-motion>` from its JSON', async () => {
    const el = document.createElement('didactum-motion') as DidactumMotionElement;
    el.innerHTML = `<script type="application/json">${JSON.stringify(FILM)}</script>`;
    document.body.append(el);
    await Promise.resolve();
    expect(el.querySelector('.stage-motion-figure')!.getAttribute('aria-label')).toBe('Let go. Land. Speed grows');
  });
});
