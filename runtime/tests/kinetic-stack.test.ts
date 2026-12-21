// @ts-expect-error no @types/node in runtime package; vitest runs on Node
import { readFileSync } from 'node:fs';
// @ts-expect-error no @types/node in runtime package; vitest runs on Node
import { resolve } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  AudioMasterClock,
  GOLDEN_ANGLE_DEG,
  MAX_DRIFT_SECS,
  MAX_KINETIC_INSTANCES,
  SAFE_BLEND_MODES,
  applyDepthShade,
  applyEasing,
  applyReactToTransform,
  clampAudioVisualDrift,
  computeRepeatInstances,
  computeSliceLayout,
  evaluateBarsFrame,
  evaluateMotionAt,
  mountKinetic,
  mountStack,
  normalizeKineticSpec,
  normalizeStackSpec,
  parseKineticNoteHz,
  projectStackPoint,
  type AnalyserNodeLike,
  type AudioContextLike,
  type AudioNodeLike,
} from '../src/living-sheet/index.js';
import { DidactumStage, type StageContextEmit } from '../src/stage.js';

function createRecordingCanvasContext() {
  const ops: Array<{ op: string; args: unknown[] }> = [];
  const ctx = {
    fillStyle: '' as string | CanvasGradient | CanvasPattern,
    strokeStyle: '' as string | CanvasGradient | CanvasPattern,
    lineWidth: 1,
    lineCap: 'butt' as CanvasLineCap,
    globalAlpha: 1,
    globalCompositeOperation: 'source-over' as GlobalCompositeOperation,
    shadowBlur: 0,
    shadowColor: '',
    filter: 'none',
    font: '',
    textAlign: 'start' as CanvasTextAlign,
    textBaseline: 'alphabetic' as CanvasTextBaseline,
    save: () => ops.push({ op: 'save', args: [] }),
    restore: () => ops.push({ op: 'restore', args: [] }),
    translate: (x: number, y: number) => ops.push({ op: 'translate', args: [x, y] }),
    rotate: (r: number) => ops.push({ op: 'rotate', args: [r] }),
    scale: (x: number, y: number) => ops.push({ op: 'scale', args: [x, y] }),
    setTransform: (...args: unknown[]) => ops.push({ op: 'setTransform', args }),
    fillRect: (x: number, y: number, w: number, h: number) =>
      ops.push({ op: 'fillRect', args: [x, y, w, h, ctx.fillStyle] }),
    clearRect: (x: number, y: number, w: number, h: number) =>
      ops.push({ op: 'clearRect', args: [x, y, w, h] }),
    beginPath: () => ops.push({ op: 'beginPath', args: [] }),
    closePath: () => ops.push({ op: 'closePath', args: [] }),
    moveTo: (x: number, y: number) => ops.push({ op: 'moveTo', args: [x, y] }),
    lineTo: (x: number, y: number) => ops.push({ op: 'lineTo', args: [x, y] }),
    bezierCurveTo: (...args: unknown[]) => ops.push({ op: 'bezierCurveTo', args }),
    arc: (...args: unknown[]) => ops.push({ op: 'arc', args }),
    ellipse: (...args: unknown[]) => ops.push({ op: 'ellipse', args }),
    rect: (...args: unknown[]) => ops.push({ op: 'rect', args }),
    fill: (...args: unknown[]) => ops.push({ op: 'fill', args: [ctx.fillStyle, ...args] }),
    stroke: () => ops.push({ op: 'stroke', args: [ctx.strokeStyle, ctx.lineWidth] }),
    fillText: (text: string, x: number, y: number) => ops.push({ op: 'fillText', args: [text, x, y] }),
    createLinearGradient: () => ({ addColorStop() {} }),
    createPattern: () => ({}),
    createImageData: (w: number, h: number) => ({ data: new Uint8ClampedArray(w * h * 4), width: w, height: h }),
    putImageData: () => ops.push({ op: 'putImageData', args: [] }),
  };
  return { ctx: ctx as unknown as CanvasRenderingContext2D, ops };
}

function createRoutingAudioContext(sampleRate = 48000) {
  let currentTime = 0;
  const connections: Array<{ from: string; to: string }> = [];
  const freqBins = new Uint8Array(64);
  const timeBins = new Uint8Array(64).fill(128);

  const destination: AudioNodeLike & { tag: string } = { tag: 'destination', connect() {} };
  const analyser: AnalyserNodeLike & { tag: string } = {
    tag: 'analyser',
    fftSize: 128,
    smoothingTimeConstant: 0.78,
    frequencyBinCount: 64,
    connect(dest: AudioNodeLike) {
      connections.push({ from: 'analyser', to: (dest as { tag?: string }).tag ?? 'node' });
    },
    disconnect() {},
    getByteFrequencyData(arr: Uint8Array) {
      arr.set(freqBins.subarray(0, arr.length));
    },
    getByteTimeDomainData(arr: Uint8Array) {
      arr.set(timeBins.subarray(0, arr.length));
    },
  };

  let gainSeq = 0;
  const ctx: AudioContextLike & { advanceSec: (s: number) => void } = {
    get currentTime() {
      return currentTime;
    },
    sampleRate,
    state: 'running',
    destination,
    advanceSec(s: number) {
      currentTime += s;
    },
    createAnalyser: () => analyser,
    createOscillator() {
      const param = () => ({ value: 0, setValueAtTime() {}, linearRampToValueAtTime() {}, exponentialRampToValueAtTime() {} });
      return {
        type: 'sine' as OscillatorType,
        frequency: param(),
        connect() {},
        start() {},
        stop() {},
      };
    },
    createGain() {
      const id = `gain#${++gainSeq}`;
      const param = () => ({ value: 0, setValueAtTime() {}, linearRampToValueAtTime() {}, exponentialRampToValueAtTime() {} });
      return {
        gain: param(),
        connect(dest: AudioNodeLike) {
          connections.push({ from: id, to: (dest as { tag?: string }).tag ?? 'node' });
        },
      };
    },
    createBiquadFilter() {
      const param = () => ({ value: 0, setValueAtTime() {}, linearRampToValueAtTime() {}, exponentialRampToValueAtTime() {} });
      return { type: 'lowpass' as BiquadFilterType, frequency: param(), Q: param(), connect() {} };
    },
    createBuffer(_ch: number, len: number, sr: number) {
      const buf = new Float32Array(len);
      return { length: len, sampleRate: sr, getChannelData: () => buf };
    },
    createBufferSource() {
      return { buffer: null, connect() {}, start() {}, stop() {} };
    },
  };

  return { ctx, connections, freqBins, timeBins };
}

describe('1. kinetic.ts — combinators, analytic motion, reacts & reduced-motion', () => {
  beforeEach(() => {
    document.body.innerHTML = '';
  });

  afterEach(() => {
    vi.restoreAllMocks();
    document.body.innerHTML = '';
  });

  it('computes exact golden-angle spiral coordinates, ring facingOut, HSL ramp, scaleStep, and instance cap', () => {
    const spiral = computeRepeatInstances({
      id: 'phyllotaxis',
      source: 'seed',
      count: 10,
      layout: 'spiral',
      spacing: 12,
      facingOut: true,
      hueFrom: 40,
      hueTo: 220,
      scaleStep: 0.1,
    });
    expect(spiral).toHaveLength(10);
    expect(spiral[0]!.x).toBeCloseTo(0, 6);
    expect(spiral[0]!.y).toBeCloseTo(0, 6);
    expect(spiral[0]!.colorOverride).toBe('hsl(40.0, 78%, 60%)');
    expect(spiral[9]!.colorOverride).toBe('hsl(220.0, 78%, 60%)');

    const i = 5;
    const expectedTheta = (i * GOLDEN_ANGLE_DEG * Math.PI) / 180;
    const expectedR = 12 * Math.sqrt(i);
    expect(spiral[i]!.x).toBeCloseTo(expectedR * Math.cos(expectedTheta), 5);
    expect(spiral[i]!.y).toBeCloseTo(expectedR * Math.sin(expectedTheta), 5);
    expect(spiral[i]!.rotationRad).toBeCloseTo(expectedTheta, 5);
    expect(spiral[i]!.scale).toBeCloseTo(1.5, 5);

    const ring = computeRepeatInstances({
      id: 'petals',
      source: 'p',
      count: 4,
      layout: 'ring',
      radius: 50,
      facingOut: true,
    });
    expect(ring[1]!.x).toBeCloseTo(0, 5);
    expect(ring[1]!.y).toBeCloseTo(50, 5);
    expect(ring[1]!.rotationRad).toBeCloseTo(Math.PI / 2, 5);

    const capped = computeRepeatInstances({
      id: 'huge',
      source: 'dot',
      count: 9999,
      layout: 'grid',
      spacing: 4,
    });
    expect(capped).toHaveLength(MAX_KINETIC_INSTANCES);
  });

  it('evaluates pure analytic motions deterministically with stagger and easings', () => {
    const spin = evaluateMotionAt({ target: 'a', kind: 'spin', every: 4, ease: 'linear' }, 1.0);
    expect(spin.rotationRad).toBeCloseTo(Math.PI / 2, 5);

    // Pure function of t: jumping forward then back yields identical output.
    const tA = evaluateMotionAt({ target: 'a', kind: 'orbit', every: 2, radius: 50, ease: 'linear' }, 0.5);
    evaluateMotionAt({ target: 'a', kind: 'orbit', every: 2, radius: 50, ease: 'linear' }, 99.75);
    const tB = evaluateMotionAt({ target: 'a', kind: 'orbit', every: 2, radius: 50, ease: 'linear' }, 0.5);
    expect(tA).toEqual(tB);
    expect(tA.dx).toBeCloseTo(0, 5);
    expect(tA.dy).toBeCloseTo(50, 5);

    // oneByOne distributes phase evenly across instances.
    const m0 = evaluateMotionAt({ target: 'r', kind: 'pulse', every: 4, to: 1.5, oneByOne: true }, 1.0, 0, 4);
    const m1 = evaluateMotionAt({ target: 'r', kind: 'pulse', every: 4, to: 1.5, oneByOne: true }, 2.0, 1, 4);
    expect(m0.scaleX).toBeCloseTo(m1.scaleX, 5);

    expect(applyEasing('linear', 0.35)).toBeCloseTo(0.35, 6);
    expect(applyEasing('in_out', 0.5)).toBeCloseTo(0.5, 6);
    expect(applyEasing('bounce', 1)).toBeCloseTo(1, 6);

    const pulseDelta = applyReactToTransform({ target: 'a', on: 'slider:open', do: 'pulse', amount: 0.8 }, 0.5);
    expect(pulseDelta.scaleX).toBeCloseTo(1.4, 5);
  });

  it('interpolates algorithmic bar steps smoothly and sanitizes untrusted blend modes', () => {
    const bars = evaluateBarsFrame(
      {
        id: 'sort',
        values: [4, 1],
        steps: [
          [4, 1],
          [1, 4],
        ],
        stepDurationSec: 1.0,
      },
      0.5,
    );
    expect(bars.values[0]).toBeCloseTo(2.5, 4);
    expect(bars.values[1]).toBeCloseTo(2.5, 4);
    expect(bars.active.has(0)).toBe(true);
    expect(bars.active.has(1)).toBe(true);

    const normalized = normalizeKineticSpec({
      shapes: [{ id: 's', kind: 'circle', blend: 'xor' }],
      nodes: [{ id: 'n', kind: 'rect', w: 20, h: 20 }],
      motions: [{ target: 's', kind: 'spin', every: 4, trail: 5, trailGap: 0.03 }],
      reacts: [
        { target: 's', on: 'slider', slider: 'Twist', doKind: 'spin', amount: 90 },
        { target: 's', on: 'audio', band: 'low', doKind: 'pulse', sound: 'kick' },
        { target: 's', on: 'key', key: 'Space', doKind: 'flash' },
      ],
    });
    expect(normalized.shapes[0]!.blend).toBe('source-over');
    expect(SAFE_BLEND_MODES.has('screen')).toBe(true);
    expect(normalized.shapes).toHaveLength(2);
    expect(normalized.motions[0]!.gap).toBeCloseTo(0.03, 5);
    expect(normalized.reacts.map((r) => [r.on, r.do])).toEqual([
      ['slider:twist', 'spin'],
      ['audio:low', 'pulse'],
      ['key:space', 'flash'],
    ]);
  });

  it('mounts compact slider pills only when sliders exist, fires click/slider callbacks, and honors reduced-motion', () => {
    const { ctx, ops } = createRecordingCanvasContext();
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(ctx);
    const rafSpy = vi.spyOn(window, 'requestAnimationFrame').mockImplementation(() => 1);

    const host = document.createElement('div');
    document.body.append(host);
    const events: unknown[] = [];

    // Zero sliders -> controls hidden when motion runs normally.
    const noSliderCtrl = mountKinetic(
      host,
      {
        view: [480, 270],
        bg: '#080a14',
        grain: true,
        shapes: [{ id: 'orb', kind: 'circle', r: 24, gradFrom: '#38bdf8', gradTo: '#0ea5e9', glow: 12 }],
        motions: [{ target: 'orb', kind: 'spin', every: 2, trail: 4, gap: 0.05 }],
        reacts: [{ target: 'orb', on: 'click', do: 'pulse', amount: 0.4 }],
      },
      { reducedMotion: false, onInteract: (ev) => events.push(ev) },
    );
    expect(host.querySelectorAll('.stage-kinetic-pill')).toHaveLength(0);
    expect((host.querySelector('.stage-kinetic-controls') as HTMLElement).hidden).toBe(true);
    noSliderCtrl.renderFrame(0.6);
    expect(ops.some((o) => o.op === 'arc')).toBe(true);

    // Click triggers interact event.
    host.querySelector('canvas')!.dispatchEvent(new MouseEvent('pointerdown', { clientX: 0, clientY: 0 }));
    expect(events.length).toBeGreaterThanOrEqual(1);
    noSliderCtrl.destroy();

    // Reduced motion + slider -> does NOT auto-start RAF loop, shows slider pill + Play/Step.
    rafSpy.mockClear();
    const rmCtrl = mountKinetic(
      host,
      {
        sliders: [{ id: 'twist', label: 'Twist', min: 0, max: 90, value: 30 }],
        shapes: [{ id: 'p', kind: 'petal', r: 20, fill: '#f59e0b' }],
        reacts: [{ target: 'p', on: 'slider:twist', do: 'spin', amount: 90 }],
      },
      { reducedMotion: true, onInteract: (ev) => events.push(ev) },
    );
    expect(rafSpy).not.toHaveBeenCalled();
    expect(host.querySelectorAll('.stage-kinetic-pill')).toHaveLength(1);
    const input = host.querySelector('input[type="range"]') as HTMLInputElement;
    input.value = '60';
    input.dispatchEvent(new Event('input'));
    expect(events.some((e) => (e as { kind?: string; value?: number }).kind === 'slider' && (e as { value?: number }).value === 60)).toBe(true);

    const buttons = [...host.querySelectorAll('.stage-kinetic-btn')].map((b) => b.textContent);
    expect(buttons).toEqual(['Play', 'Step']);
    host.querySelectorAll('.stage-kinetic-btn')[1]!.dispatchEvent(new MouseEvent('click'));
    rmCtrl.destroy();
  });
});

describe('2. stack.ts — 2.5D Z-slice depth shading, 360° orbit & explode offset', () => {
  afterEach(() => {
    vi.restoreAllMocks();
    document.body.innerHTML = '';
  });

  it('orders slices bottom-to-top, computes exact explode spacing, and darkens lower slices', () => {
    const spec = normalizeStackSpec({
      view: [420, 320],
      step: 6,
      tilt: 0.1, // clamped to 0.2
      depthShade: true,
      slices: [
        { label: 'Top', z: 3, color: '#60a5fa', shapes: [{ kind: 'circle', r: 30 }] },
        { label: 'Bottom', z: 1, color: '#60a5fa', shapes: [{ kind: 'circle', r: 50 }] },
        { label: 'Mid', z: 2, color: '#60a5fa', shapes: [{ kind: 'ring', r: 40, inner: 20 }] },
      ],
    });
    expect(spec.tilt).toBe(0.2);

    const compact = computeSliceLayout(spec, 0);
    expect(compact.map((s) => s.label)).toEqual(['Bottom', 'Mid', 'Top']);
    expect(compact[0]!.offsetY - compact[1]!.offsetY).toBeCloseTo(6, 5);
    expect(compact[0]!.shade).toBeLessThan(compact[1]!.shade);
    expect(compact[1]!.shade).toBeLessThan(compact[2]!.shade);
    expect(applyDepthShade('#ffffff', 0.5)).toBe('rgb(128, 128, 128)');

    const exploded = computeSliceLayout(spec, 1);
    expect(exploded[0]!.offsetY - exploded[1]!.offsetY).toBeCloseTo(6 * (1 + 3.5), 5);

    const rot90 = projectStackPoint(10, 0, Math.PI / 2, 0.5);
    expect(rot90.x).toBeCloseTo(0, 5);
    expect(rot90.y).toBeCloseTo(5, 5);
  });

  it('supports horizontal drag orbit, explode scrubber, and disables auto-spin under reduced-motion', () => {
    const { ctx } = createRecordingCanvasContext();
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(ctx);
    const rafSpy = vi.spyOn(window, 'requestAnimationFrame').mockImplementation(() => 1);

    const host = document.createElement('div');
    document.body.append(host);
    const interactions: unknown[] = [];

    const ctrl = mountStack(
      host,
      {
        angle: 30,
        spin: 20,
        slices: [
          { label: 'Base', z: 0, color: '#38bdf8', shapes: [{ kind: 'circle', r: 40 }] },
          { label: 'Cap', z: 1, color: '#93c5fd', shapes: [{ kind: 'circle', r: 24 }] },
        ],
      },
      { reducedMotion: true, onInteract: (ev) => interactions.push(ev) },
    );
    expect(rafSpy).not.toHaveBeenCalled();

    const canvas = host.querySelector('canvas')!;
    canvas.dispatchEvent(new MouseEvent('pointerdown', { clientX: 100, clientY: 100 }));
    canvas.dispatchEvent(new MouseEvent('pointermove', { clientX: 220, clientY: 100 }));
    canvas.dispatchEvent(new MouseEvent('pointerup', { clientX: 220, clientY: 100 }));
    expect(interactions.some((ev) => (ev as { kind?: string; angle?: number }).kind === 'orbit' && (ev as { angle?: number }).angle === 120)).toBe(true);

    const slider = host.querySelector('.stage-stack-slider') as HTMLInputElement;
    slider.value = '0.8';
    slider.dispatchEvent(new Event('input'));
    expect(interactions.some((ev) => (ev as { kind?: string; explode?: number }).kind === 'explode' && (ev as { explode?: number }).explode === 0.8)).toBe(true);

    ctrl.renderFrame(180, 0.5);
    ctrl.destroy();
  });
});

describe('3. audio_clock.ts — 80ms drift-lock, analyser isolation, waveform bins & synth notes', () => {
  it('clamps drift strictly at MAX_DRIFT_SECS (0.08s)', () => {
    expect(MAX_DRIFT_SECS).toBe(0.08);
    const within = clampAudioVisualDrift(1.04, 1.0);
    expect(within.reanchored).toBe(false);
    expect(within.timeSec).toBeCloseTo(1.04, 5);

    const drifted = clampAudioVisualDrift(1.15, 1.0);
    expect(drifted.reanchored).toBe(true);
    expect(drifted.timeSec).toBeCloseTo(1.0, 5);
  });

  it('isolates kinetic effect SFX from the FFT analyser and parses note frequencies cleanly', () => {
    expect(parseKineticNoteHz('a4')).toBeCloseTo(440, 3);
    expect(parseKineticNoteHz('c4')).toBeCloseTo(261.626, 2);
    expect(parseKineticNoteHz('f#3')).toBeCloseTo(185.0, 1);
    expect(parseKineticNoteHz('kick')).toBeNull();
    expect(parseKineticNoteHz('bell')).toBeNull();

    const { ctx, connections, freqBins, timeBins } = createRoutingAudioContext();
    const clock = new AudioMasterClock({ audioContext: ctx });

    // Music cue routes through analyser -> destination.
    clock.scheduleNote({ id: 'n1', atMs: 0, durMs: 200, hz: 440, voice: 'sine' });
    clock.tick(0);
    expect(connections.some((c) => c.from === 'analyser' && c.to === 'destination')).toBe(true);
    expect(connections.some((c) => c.from.startsWith('gain#') && c.to === 'analyser')).toBe(true);

    // Kinetic effect sound with bypassAnalyser=true connects straight to destination (zero analyser loop).
    const beforeLen = connections.length;
    expect(clock.playKineticSound('kick', true)).toBe(true);
    expect(clock.playKineticSound('bell', true)).toBe(true);
    expect(clock.playKineticSound('snare', true)).toBe(true);
    expect(clock.playKineticSound('hat', true)).toBe(true);
    expect(clock.playKineticSound('clap', true)).toBe(true);
    expect(clock.playKineticSound('c5', true)).toBe(true);
    const added = connections.slice(beforeLen);
    expect(added.length).toBeGreaterThan(0);
    expect(added.every((c) => c.to === 'destination')).toBe(true);

    // Live frequency/time-domain analyser bins populate bands & waveform envelope.
    freqBins.fill(0);
    freqBins.fill(220, 0, 7);
    freqBins.fill(100, 7, 28);
    freqBins.fill(60, 28, 64);
    timeBins.fill(200);
    const bands = clock.getAudioBands();
    expect(bands.low).toBeGreaterThan(0.7);
    expect(bands.mid).toBeGreaterThan(0.3);
    expect(bands.high).toBeGreaterThan(0.2);
    expect(bands.beat).toBe(true);
    expect(bands.peak).toBeGreaterThan(0.8);

    const bins = clock.getWaveformBins(16);
    expect(bins).toHaveLength(16);
    expect(bins[15]).toBeGreaterThan(0.4);

    clock.setMuted(true);
    expect([...clock.getWaveformBins(8)].every((v) => v === 0)).toBe(true);
    clock.destroy();
  });
});

describe('4. stage.ts integration & security hygiene', () => {
  afterEach(() => {
    vi.restoreAllMocks();
    document.body.innerHTML = '';
  });

  it('mounts full-bleed kinetic & stack embeds, hides silent waveform strip, and reports learner explore context', () => {
    const { ctx } = createRecordingCanvasContext();
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(ctx);

    const emitted: StageContextEmit[] = [];
    const stage = new DidactumStage({ onContext: (c) => emitted.push(c) });
    document.body.append(stage);

    stage.applyDelta({
      stageId: 'k1',
      seq: 1,
      ir: 1,
      frame: '',
      ops: [
        {
          op: 'embed',
          id: 'spiral',
          tag: 'didactum-kinetic',
          json: {
            view: [480, 270],
            sliders: [{ id: 'open', label: 'Open', min: 0, max: 100, value: 40 }],
            shapes: [{ id: 'dot', kind: 'circle', r: 10, fill: '#38bdf8' }],
          },
        },
      ],
    });

    expect(stage.classList.contains('ds-full-bleed')).toBe(true);
    expect((stage.querySelector('.ds-canvas') as HTMLElement).hidden).toBe(true);
    expect((stage.querySelector('.ds-wave-strip') as HTMLElement).hidden).toBe(true);
    expect(stage.querySelector('.stage-kinetic-host')).not.toBeNull();

    const slider = stage.querySelector('.stage-kinetic-pill input') as HTMLInputElement;
    slider.value = '75';
    slider.dispatchEvent(new Event('input'));
    expect(emitted.some((e) => e.stage.includes('explore spiral') && e.params?.open === 75)).toBe(true);

    // Adding an audio note unhides the hairline waveform strip.
    stage.applyDelta({
      stageId: 'k1',
      seq: 2,
      ir: 1,
      frame: '',
      ops: [{ op: 'note', id: 'tone1', atMs: 0, durMs: 250, hz: 440, voice: 'sine' }],
    });
    expect((stage.querySelector('.ds-wave-strip') as HTMLElement).hidden).toBe(false);

    // Switching to stack + dropping cleanly removes mounted host.
    stage.applyDelta({
      stageId: 'k1',
      seq: 3,
      ir: 1,
      frame: '',
      ops: [
        { op: 'drop', id: 'spiral' },
        { op: 'embed', id: 'layers', tag: 'didactum-stack', json: { slices: [{ label: 'S1', z: 0, color: '#38bdf8', shapes: [] }] } },
      ],
    });
    expect(stage.querySelector('.stage-kinetic-host')).toBeNull();
    expect(stage.querySelector('.stage-stack-host')).not.toBeNull();
    stage.destroy();
  });

  it('contains zero eval, new Function, innerHTML, outerHTML, or external URLs in kinetic.ts and stack.ts', () => {
    const cwd = (globalThis as unknown as { process: { cwd: () => string } }).process.cwd();
    for (const rel of ['src/living-sheet/kinetic.ts', 'src/living-sheet/stack.ts']) {
      const raw = readFileSync(resolve(cwd, rel), 'utf8') as string;
      const codeOnly = raw.replace(/\/\*[\s\S]*?\*\//g, '').replace(/\/\/.*$/gm, '');
      expect(/\beval\s*\(/.test(codeOnly), `${rel} uses eval`).toBe(false);
      expect(/\bnew\s+Function\b/.test(codeOnly), `${rel} uses new Function`).toBe(false);
      expect(/\.innerHTML\b/.test(codeOnly), `${rel} uses innerHTML`).toBe(false);
      expect(/\.outerHTML\b/.test(codeOnly), `${rel} uses outerHTML`).toBe(false);
      expect(/https?:\/\//i.test(codeOnly), `${rel} references external URL`).toBe(false);
    }
  });
});
