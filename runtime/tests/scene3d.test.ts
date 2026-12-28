// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { CUT_OPEN, UNIFORM, mountScene3D, poseMatrix, type MeshScene3D, type Scene3DController } from '../src/scene3d.js';

/** A box as 24 corners, as the compiler sends it. */
function box(id: string, half: number, extra: object = {}) {
  const positions: number[] = [];
  const normals: number[] = [];
  const indices: number[] = [];
  for (let axis = 0; axis < 3; axis++) {
    for (const side of [1, -1]) {
      const at = positions.length / 3;
      for (const [u, v] of [[-1, -1], [1, -1], [1, 1], [-1, 1]] as const) {
        const p = [0, 0, 0];
        p[axis] = side * half;
        p[(axis + 1) % 3] = u * half * side;
        p[(axis + 2) % 3] = v * half;
        positions.push(...p);
        normals.push(...[0, 1, 2].map((k) => (k === axis ? side : 0)));
      }
      indices.push(at, at + 1, at + 2, at, at + 2, at + 3);
    }
  }
  return { id, label: id, color: '#808080', positions, normals, indices, explode_dir: [0, 0, 0] as [number, number, number], ...extra };
}

const scene = (): MeshScene3D => ({
  version: 1,
  vertex_glsl: 'v',
  fragment_glsl: 'f',
  parts: [
    box('case', 1, { cutaway_group: true, explode_dir: [0, 3, 0] }),
    box('core', 0.5, { color: '#ff0000', kinematic: { period: 4, frames: [[0, 0, 0, 0, 0, 0, 1], [0, 0, 0, 0, 1, 0, 0], [0, 0, 0, 0, 0, 0, -1]] } }),
  ],
  callouts: [
    { part_id: 'core', label: 'Core', note: 'Spins', anchor: [0, 0, 0.5], camera_eye: [0, 0, 4], camera_target: [0, 0, 0], cutaway: 0.75 },
  ],
  slice_plane: { normal: [0, 0, 1], offset: 0, open: 0 },
  camera: { eye: [3, 2, 5], target: [0, 0, 0], fov: 32 },
});

/** Records every uniform block sent, in the order drawn. */
function fakeWebGL() {
  const sent: Float32Array[] = [];
  const gl = new Proxy({} as Record<string, unknown>, {
    get(_, key: string) {
      if (key === 'bufferSubData') return (_t: unknown, _o: unknown, data: Float32Array) => sent.push(data.slice());
      if (key === 'getProgramParameter') return () => 2;
      if (key === 'getExtension') return () => null;
      if (/^[A-Z_0-9]+$/.test(key)) return key;
      return () => ({});
    },
  });
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(((kind: string) => (kind === 'webgl2' ? gl : null)) as never);
  return sent;
}

let ctrl: Scene3DController | null = null;
let host: HTMLElement;
let frames: FrameRequestCallback[] = [];
let now = 0;

/** Runs animation frames 16 ms apart until none is asked for, or `max` have run. */
function run(max = 600): number {
  let n = 0;
  while (frames.length && n < max) {
    now += 16;
    n++;
    frames.splice(0).forEach((f) => f(now));
  }
  return n;
}

function mount(reducedMotion = false, spec = scene(), onInteract?: (ev: unknown) => void) {
  ctrl = mountScene3D(host, spec, { reducedMotion, onInteract });
  return ctrl;
}

const view = () => host.querySelector<HTMLElement>('.scene3d-view')!;
const pointer = (type: string, id: number, x: number, y: number) => {
  const ev = new MouseEvent(type, { clientX: x, clientY: y, bubbles: true });
  Object.defineProperty(ev, 'pointerId', { value: id });
  view().dispatchEvent(ev);
};

beforeEach(() => {
  frames = [];
  now = 0;
  vi.spyOn(performance, 'now').mockImplementation(() => now);
  vi.stubGlobal('requestAnimationFrame', (f: FrameRequestCallback) => frames.push(f));
  vi.stubGlobal('cancelAnimationFrame', () => undefined);
  host = document.createElement('div');
  document.body.replaceChildren(host);
});

afterEach(() => {
  ctrl?.destroy();
  ctrl = null;
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe('3D viewport', () => {
  it('orbits by drag, zooms by pinch and wheel, and comes home on R or a double click', () => {
    fakeWebGL();
    const c = mount();
    const home = c.state();
    pointer('pointerdown', 1, 100, 100);
    pointer('pointermove', 1, 160, 80);
    pointer('pointerup', 1, 160, 80);
    run();
    expect(c.state().yaw).toBeLessThan(home.yaw - 0.3);
    expect(c.state().pitch).toBeLessThan(home.pitch - 0.1);

    pointer('pointerdown', 1, 100, 100);
    pointer('pointerdown', 2, 200, 100);
    pointer('pointermove', 2, 300, 100);
    pointer('pointerup', 1, 100, 100);
    pointer('pointerup', 2, 300, 100);
    run();
    expect(c.state().distance).toBeCloseTo(home.distance / 2, 2);

    for (const go of [
      () => view().dispatchEvent(new KeyboardEvent('keydown', { key: 'R' })),
      () => view().dispatchEvent(new MouseEvent('dblclick')),
    ]) {
      view().dispatchEvent(new WheelEvent('wheel', { deltaY: 100, ctrlKey: true, cancelable: true }));
      run();
      expect(c.state().distance).not.toBeCloseTo(home.distance, 1);
      go();
      expect(run()).toBeGreaterThan(5);
      expect(c.state()).toEqual(home);
    }
    expect(frames, 'at rest nothing is drawn').toHaveLength(0);
  });

  it('sweeps the clip plane through the case only, then fades it', () => {
    const sent = fakeWebGL();
    mount(true);
    const input = host.querySelector<HTMLInputElement>('input[type=range]')!;
    const cutTo = (v: number) => {
      sent.length = 0;
      input.value = String(v);
      input.dispatchEvent(new Event('input'));
      const byAlpha = [...sent].sort((a, b) => a[UNIFORM.color + 3]! - b[UNIFORM.color + 3]!);
      const cut = sent.filter((d) => d[UNIFORM.flags] === 1);
      return { cut, faintest: byAlpha[0]![UNIFORM.color + 3]!, count: sent.length };
    };
    const shut = cutTo(0);
    expect(shut.count).toBe(2);
    expect(shut.cut).toHaveLength(0);

    const half = cutTo(CUT_OPEN / 2);
    expect(half.cut, 'the core stays whole').toHaveLength(1);
    const offset = half.cut[0]![UNIFORM.clipPlane + 3]!;
    expect(offset).toBeGreaterThan(0.4);
    expect(offset).toBeLessThan(0.6);
    expect(half.faintest).toBe(1);

    const open = cutTo(1);
    expect(open.cut[0]![UNIFORM.clipPlane + 3]).toBeCloseTo(0, 5);
    expect(open.faintest).toBeLessThan(0.2);
  });

  it('flies to a part from its chip, opening the cut, and back when pressed again', () => {
    fakeWebGL();
    const seen: unknown[] = [];
    const c = mount(false, scene(), (ev) => seen.push(ev));
    const chip = host.querySelector<HTMLButtonElement>('[data-part=core]')!;
    chip.click();
    run(3);
    const midway = c.state();
    expect(midway.distance, 'eased, not jumped').toBeGreaterThan(4.1);
    run();
    expect(c.state()).toMatchObject({ focus: 'core', cut: 0.75, target: [0, 0, 0] });
    expect(c.state().yaw).toBeCloseTo(0, 5);
    expect(c.state().distance).toBeCloseTo(4, 5);
    expect(chip.getAttribute('aria-pressed')).toBe('true');
    expect(host.querySelector('.scene3d-note')!.textContent).toContain('Spins');
    expect(seen).toEqual([{ kind: 'click', id: 'core', target: 'Core' }]);
    chip.click();
    run();
    expect(c.state().focus).toBeNull();
    expect(c.state().distance).toBeGreaterThan(5);
  });

  it('hides the marker while its anchor is behind the camera', () => {
    fakeWebGL();
    const spec = scene();
    spec.callouts![0]!.anchor = [0.4, 0, 1];
    const c = mount(true, spec);
    c.focusPart('core');
    const marker = host.querySelector<HTMLElement>('.scene3d-marker')!;
    expect(marker.hidden).toBe(false);
    for (let i = 0; i < 20; i++) view().dispatchEvent(new KeyboardEvent('keydown', { key: '+' }));
    expect(c.state().distance).toBeLessThan(1);
    expect(marker.hidden).toBe(true);
  });

  it('snaps at once and never runs on its own when motion is reduced', () => {
    fakeWebGL();
    const c = mount(true);
    host.querySelector<HTMLButtonElement>('[data-part=core]')!.click();
    expect(c.state()).toEqual(c.state(true));
    const [apart, step] = [...host.querySelectorAll<HTMLButtonElement>('.scene3d-motion button')];
    apart!.click();
    expect(c.state().explode).toBe(1);
    step!.click();
    expect(c.state().phase).toBeCloseTo(0.125, 5);
    expect(c.isSpinning()).toBe(false);
    expect(frames).toHaveLength(0);
  });

  it('plays motion only when asked, along the baked frames', () => {
    fakeWebGL();
    const c = mount();
    expect(frames).toHaveLength(0);
    c.setSpinning(true);
    run(61);
    expect(c.state().phase).toBeGreaterThan(0.2);
    c.setSpinning(false);
    const at = c.state().phase;
    run(10);
    expect(c.state().phase).toBe(at);
    // Half way to a half turn about Y is a quarter turn: +X goes to -Z.
    const m = poseMatrix(scene().parts[1]!.kinematic, 0.25, [0, 2, 0]);
    expect([m[0], m[1], m[2], m[13]].map((v) => Math.round(v! * 1e5) / 1e5 + 0)).toEqual([0, 0, -1, 2]);
  });

  it('draws the same flat picture every time where there is no WebGL2', () => {
    const calls: string[] = [];
    const ctx = new Proxy({} as Record<string, unknown>, {
      get: (_, key: string) => (...args: unknown[]) => calls.push(`${key}(${args.join()})`),
      set: (_, key: string, value) => (calls.push(`${key}=${String(value)}`), true),
    });
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(((kind: string) => (kind === '2d' ? ctx : null)) as never);
    mount(true);
    const first = calls.splice(0).join('\n');
    expect(first).toContain('fill()');
    expect(first).not.toContain('NaN');
    ctrl!.destroy();
    mount(true);
    expect(calls.join('\n')).toBe(first);
    // The nearest face, drawn last, is the case's until the cut uncovers the core.
    const nearest = () => calls.splice(0).filter((c) => c.startsWith('fillStyle=')).at(-1)!;
    expect(nearest()).toMatch(/rgb\((\d+),\1,\1\)/);
    ctrl!.setCut(CUT_OPEN);
    expect(nearest()).toMatch(/rgb\(\d+,0,0\)/);
  });

  it('shows what it can of a broken scene and survives an empty one', () => {
    fakeWebGL();
    const spec = scene();
    spec.parts[0]!.indices = [0, 1, 999];
    const c = mount(true, spec);
    expect(host.querySelectorAll('[data-part]')).toHaveLength(1);
    c.update({} as MeshScene3D);
    expect(host.querySelector<HTMLElement>('.scene3d-dock')!.hidden).toBe(true);
  });
});
