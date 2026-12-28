// @ts-expect-error no @types/node in runtime package; vitest runs on Node
import { readFileSync, readdirSync } from 'node:fs';
// @ts-expect-error no @types/node in runtime package; vitest runs on Node
import { join, resolve } from 'node:path';
import { describe, expect, it, vi } from 'vitest';
import {
  AudioMasterClock,
  ControlSurface,
  CreativeCellRuntime,
  FieldShaderRenderer,
  FrameTimeWatchdog,
  IslandLayout,
  LivingSheetCamera,
  MAX_TURN_TOKENS,
  OUTPUT_DEVICE_LATENCY_MS,
  SheetAuthoringEngine,
  TimelineForkController,
  applyPseudoHapticGain,
  byteOffsetToSecs,
  compileTidalPattern,
  computeSpringSettle,
  controlConfidenceFactor,
  detectBlankRgba,
  euclideanPattern,
  mapSonifyValue,
  packUniformBlock,
  screenToWorld,
  worldToScreen,
  type AudioContextLike,
  type UniformBlockLayout,
  type VisualPulseDescriptor,
  type WebGpuNavigatorLike,
} from '../src/living-sheet/index.js';

function createFakeAudioContext(sampleRate = 48000) {
  let currentTime = 1.0;
  const startedOscs: Array<{
    type: OscillatorType;
    startAt: number;
    stopAt: number;
    freqSets: Array<{ val: number; at: number }>;
    freqExpRamps: Array<{ val: number; at: number }>;
    freqLinRamps: Array<{ val: number; at: number }>;
  }> = [];
  const startedBuffers: Array<{
    startAt: number;
    stopAt: number;
    durationSec: number;
    filterType: BiquadFilterType | null;
    filterFreq: number | null;
  }> = [];

  const makeParam = (
    sets: Array<{ val: number; at: number }>,
    expRamps: Array<{ val: number; at: number }>,
    linRamps: Array<{ val: number; at: number }>,
  ) => ({
    value: 440,
    setValueAtTime(val: number, at: number) {
      this.value = val;
      sets.push({ val, at });
    },
    exponentialRampToValueAtTime(val: number, at: number) {
      this.value = val;
      expRamps.push({ val, at });
    },
    linearRampToValueAtTime(val: number, at: number) {
      this.value = val;
      linRamps.push({ val, at });
    },
  });

  let lastFilter: { type: BiquadFilterType; freq: number } | null = null;

  const ctx: AudioContextLike & { advanceSec: (dt: number) => void } = {
    get currentTime() {
      return currentTime;
    },
    sampleRate,
    state: 'running',
    destination: { connect() {} },
    advanceSec(dt: number) {
      currentTime += dt;
    },
    createOscillator() {
      const rec = {
        type: 'sine' as OscillatorType,
        startAt: -1,
        stopAt: -1,
        freqSets: [] as Array<{ val: number; at: number }>,
        freqExpRamps: [] as Array<{ val: number; at: number }>,
        freqLinRamps: [] as Array<{ val: number; at: number }>,
      };
      return {
        get type() {
          return rec.type;
        },
        set type(v: OscillatorType) {
          rec.type = v;
        },
        frequency: makeParam(rec.freqSets, rec.freqExpRamps, rec.freqLinRamps),
        connect() {},
        start(when = currentTime) {
          rec.startAt = when;
          startedOscs.push(rec);
        },
        stop(when = currentTime) {
          rec.stopAt = when;
        },
      };
    },
    createGain() {
      return {
        gain: makeParam([], [], []),
        connect() {},
      };
    },
    createBiquadFilter() {
      const f = {
        type: 'lowpass' as BiquadFilterType,
        freq: 1000,
      };
      lastFilter = f;
      const freqSets: Array<{ val: number; at: number }> = [];
      return {
        get type() {
          return f.type;
        },
        set type(v: BiquadFilterType) {
          f.type = v;
        },
        frequency: {
          value: 1000,
          setValueAtTime(val: number, at: number) {
            f.freq = val;
            freqSets.push({ val, at });
          },
          linearRampToValueAtTime(val: number) {
            f.freq = val;
          },
          exponentialRampToValueAtTime(val: number) {
            f.freq = val;
          },
        },
        Q: makeParam([], [], []),
        connect() {},
      };
    },
    createBuffer(_ch: number, length: number, sr: number) {
      const data = new Float32Array(length);
      return {
        length,
        sampleRate: sr,
        getChannelData: () => data,
      };
    },
    createBufferSource() {
      const node = {
        buffer: null as { length: number; sampleRate: number } | null,
        connect() {},
        start(when = currentTime) {
          const dur = node.buffer ? node.buffer.length / node.buffer.sampleRate : 0;
          startedBuffers.push({
            startAt: when,
            stopAt: when + dur,
            durationSec: dur,
            filterType: lastFilter?.type ?? null,
            filterFreq: lastFilter?.freq ?? null,
          });
        },
        stop(when = currentTime) {
          const last = startedBuffers[startedBuffers.length - 1];
          if (last) last.stopAt = when;
        },
      };
      return node;
    },
  };

  return { ctx, startedOscs, startedBuffers };
}

describe('1. LivingSheetCamera, IslandLayout & Timeline vs Fork DAG', () => {
  it('round-trips world<->screen transforms and preserves focal point during zoom/pinch', () => {
    const vp = { width: 1000, height: 600 };
    const cam = new LivingSheetCamera({ initial: { x: 120, y: -45, scale: 1.5 }, reducedMotion: true });

    const worldPt = { x: 340, y: 88 };
    const screenPt = cam.worldToScreen(worldPt, vp);
    const roundTrip = cam.screenToWorld(screenPt, vp);
    expect(roundTrip.x).toBeCloseTo(worldPt.x, 6);
    expect(roundTrip.y).toBeCloseTo(worldPt.y, 6);

    // Pure helpers agree with instance methods.
    expect(worldToScreen(worldPt, cam.transform, vp)).toEqual(screenPt);
    expect(screenToWorld(screenPt, cam.transform, vp).x).toBeCloseTo(worldPt.x, 6);

    // Trackpad pinch-zoom (`ctrlKey: true`) keeps the world point under pointer pinned!
    const focal = { x: 720, y: 180 };
    const beforeFocalWorld = cam.screenToWorld(focal, vp);
    cam.handleWheel({ deltaX: 0, deltaY: -40, ctrlKey: true, clientX: focal.x, clientY: focal.y }, vp);
    const afterFocalWorld = cam.screenToWorld(focal, vp);
    expect(cam.transform.scale).toBeGreaterThan(1.5);
    expect(afterFocalWorld.x).toBeCloseTo(beforeFocalWorld.x, 4);
    expect(afterFocalWorld.y).toBeCloseTo(beforeFocalWorld.y, 4);
  });

  it('fits bounds cleanly and respects prefers-reduced-motion vs damped transitions', () => {
    const vp = { width: 800, height: 600 };
    const bbox = { minX: -200, minY: -100, maxX: 600, maxY: 300 };

    // Reduced motion OFF -> animates smoothly via stepTransition.
    const smoothCam = new LivingSheetCamera({ reducedMotion: false, dampingMs: 100 });
    smoothCam.fitBounds(bbox, 40, vp, true);
    expect(smoothCam.isTransitioning).toBe(true);
    expect(smoothCam.transform.x).toBe(0);
    smoothCam.stepTransition(100);
    expect(smoothCam.transform.x).toBeGreaterThan(50);
    expect(smoothCam.transform.x).toBeLessThan(200);
    for (let i = 0; i < 30; i++) smoothCam.stepTransition(100);
    expect(smoothCam.transform.x).toBeCloseTo(200, 1);
    expect(smoothCam.transform.y).toBeCloseTo(100, 1);

    // Reduced motion ON -> snaps immediately in 0 frames!
    const instantCam = new LivingSheetCamera({ reducedMotion: true });
    instantCam.fitBounds(bbox, 40, vp, true);
    expect(instantCam.isTransitioning).toBe(false);
    expect(instantCam.transform.x).toBeCloseTo(200, 4);
    expect(instantCam.transform.y).toBeCloseTo(100, 4);
    expect(instantCam.transform.scale).toBeCloseTo(0.9, 4);
  });

  it('handles all keyboard bindings and ignores editable inputs except Escape / Cmd+Shift+F', () => {
    const vp = { width: 1000, height: 600 };
    const cam = new LivingSheetCamera({ reducedMotion: true });
    const events: string[] = [];
    const cbs = {
      onPlayPause: () => void events.push('play'),
      onBeatStep: (d: -1 | 1) => void events.push(`beat:${d}`),
      onExitFocus: () => void events.push('escape'),
      onToggleExpand: () => void events.push('expand'),
      onFit: () => ({ minX: -100, minY: -100, maxX: 100, maxY: 100 }),
    };

    cam.handleKeyDown({ key: 'ArrowRight' }, vp, cbs);
    expect(cam.transform.x).toBeGreaterThan(0);
    const scaleBefore = cam.transform.scale;
    cam.handleKeyDown({ key: '+' }, vp, cbs);
    expect(cam.transform.scale).toBeGreaterThan(scaleBefore);
    cam.handleKeyDown({ key: '-' }, vp, cbs);
    expect(cam.transform.scale).toBeCloseTo(scaleBefore, 3);
    cam.handleKeyDown({ key: '0' }, vp, cbs);
    expect(cam.transform.x).toBeCloseTo(0, 3);
    cam.handleKeyDown({ key: ' ' }, vp, cbs);
    cam.handleKeyDown({ key: '[' }, vp, cbs);
    cam.handleKeyDown({ key: ']' }, vp, cbs);
    cam.handleKeyDown({ key: 'Escape' }, vp, cbs);
    cam.handleKeyDown({ key: 'F', metaKey: true, shiftKey: true }, vp, cbs);

    expect(events).toEqual(['play', 'beat:-1', 'beat:1', 'escape', 'expand']);

    // ArrowRight inside an <input> must NOT pan the camera!
    const input = document.createElement('input');
    const xBeforeInput = cam.transform.x;
    expect(cam.handleKeyDown({ key: 'ArrowRight', target: input }, vp, cbs)).toBe(false);
    expect(cam.transform.x).toBe(xBeforeInput);
  });

  it('keeps IslandLayout coordinates permanently stable across additions and archives', () => {
    const layout = new IslandLayout(1200);
    const c1 = layout.placeOrGet('sheet-calculus', 'Calculus');
    const c2 = layout.placeOrGet('sheet-optics', 'Optics');
    const c3 = layout.placeOrGet('sheet-circuits', 'Circuits');

    expect(c1).toEqual({ x: 0, y: 0, scale: 1 });
    expect(Math.hypot(c2.x - c1.x, c2.y - c1.y)).toBeGreaterThan(1000);
    expect(Math.hypot(c3.x - c2.x, c3.y - c2.y)).toBeGreaterThan(1000);

    // Archiving sheet-optics NEVER shifts sheet-calculus or sheet-circuits!
    layout.archiveIsland('sheet-optics');
    layout.placeOrGet('sheet-music', 'Music');
    expect(layout.placeOrGet('sheet-calculus')).toEqual(c1);
    expect(layout.placeOrGet('sheet-circuits')).toEqual(c3);

    // JSON round-trip preserves exact coordinates.
    const restored = IslandLayout.fromJSON(layout.toJSON());
    expect(restored.get('sheet-circuits')?.coord).toEqual(c3);
  });

  it('strictly separates narration timeline (timelineMs) from fork DAG (branchId, parentRev)', () => {
    const ctrl = new TimelineForkController({ durationMs: 10000, maxBeat: 5, initialBranch: 'main', initialRev: 'rev:4' });
    ctrl.scrubTimeline(4200);
    expect(ctrl.timeline.timelineMs).toBe(4200);
    expect(ctrl.dag.branchId).toBe('main');
    expect(ctrl.dag.headRev).toBe('rev:4');
    expect(ctrl.dag.parentRev).toBeNull();

    // Forking a branch updates branchId + parentRev WITHOUT corrupting timelineMs!
    const forked = ctrl.forkBranch('learner-remix', 'rev:4');
    expect(forked.branchId).toBe('learner-remix');
    expect(forked.parentRev).toBe('rev:4');
    expect(ctrl.timeline.timelineMs).toBe(4200);

    // Scrubbing timelineMs on the fork NEVER alters branchId or parentRev!
    ctrl.scrubTimeline(1500);
    expect(ctrl.timeline.timelineMs).toBe(1500);
    expect(ctrl.dag.branchId).toBe('learner-remix');
    expect(ctrl.dag.parentRev).toBe('rev:4');

    // Switching back to main preserves timelineMs independently.
    ctrl.switchBranch('main');
    expect(ctrl.dag.branchId).toBe('main');
    expect(ctrl.timeline.timelineMs).toBe(1500);
  });
});

describe('2. FieldShaderRenderer (WebGPU -> WebGL2 naga std140 -> 2D Contour + Watchdogs)', () => {
  const std140Block: UniformBlockLayout = {
    name: 'Globals',
    binding: 0,
    byteSize: 32,
    fields: [
      { name: 'u_time', offset: 0, size: 4, type: 'f32' },
      { name: 'freq', offset: 4, size: 4, type: 'f32' },
      { name: 'u_resolution', offset: 16, size: 8, type: 'vec2' },
    ],
  };

  it('packs naga std140 UBO byte offsets accurately', () => {
    const buf = packUniformBlock(std140Block, {
      u_time: 2.5,
      freq: 3.25,
      u_resolution: [320, 160],
    });
    expect(buf.byteLength).toBe(32);
    const dv = new DataView(buf);
    expect(dv.getFloat32(0, true)).toBeCloseTo(2.5, 5);
    expect(dv.getFloat32(4, true)).toBeCloseTo(3.25, 5);
    expect(dv.getFloat32(16, true)).toBeCloseTo(320, 5);
    expect(dv.getFloat32(20, true)).toBeCloseTo(160, 5);
  });

  it('initializes WebGPU when SecureContext + adapter exist, then downgrades cleanly on blank frames', async () => {
    const canvas = document.createElement('canvas');
    canvas.width = 64;
    canvas.height = 64;
    const writes: ArrayBuffer[] = [];
    const fakeGpu: WebGpuNavigatorLike = {
      requestAdapter: async () => ({
        requestDevice: async () => ({
          createShaderModule: () => ({}),
          createBuffer: () => ({ destroy() {} }),
          queue: {
            writeBuffer: (_b, _off, data) => {
              writes.push(data instanceof ArrayBuffer ? data : (data.buffer as ArrayBuffer));
            },
            submit: () => {},
          },
        }),
      }),
    };

    const fallbacks: Array<{ from: string; to: string; reason: string }> = [];
    const renderer = new FieldShaderRenderer(
      canvas,
      {
        id: 'wave-field',
        expr: 'sin(x * freq + t) * cos(y)',
        params: { freq: 2 },
        uniformBlocks: [std140Block],
      },
      {
        isSecureContext: true,
        gpu: fakeGpu,
        blankFrameThreshold: 2,
        onFallback: (info) => void fallbacks.push(info),
      },
    );

    expect(await renderer.init()).toBe('webgpu');
    renderer.bindHandle('h-freq', 'freq');
    expect(renderer.onHandleChange('h-freq', 4.5)).toBe(true);

    // Feed 2 consecutive all-black readbacks -> blank-frame watchdog downgrades WebGPU -> Canvas2D!
    const allBlack = new Uint8ClampedArray(64 * 64 * 4);
    for (let i = 3; i < allBlack.length; i += 4) allBlack[i] = 255;

    renderer.renderFrame(1.0, allBlack);
    expect(renderer.backend).toBe('webgpu');
    expect(writes.length).toBe(1);
    expect(new DataView(writes[0]).getFloat32(4, true)).toBeCloseTo(4.5, 4);

    renderer.renderFrame(1.1, allBlack);
    expect(renderer.backend).toBe('canvas2d');
    expect(fallbacks).toHaveLength(1);
    expect(fallbacks[0]).toMatchObject({ from: 'webgpu', to: 'canvas2d', reason: 'blank_frame:all_black' });

    // Subsequent frame renders deterministic non-blank 2D scalar-field contours!
    const rep = renderer.renderFrame(1.2);
    expect(rep.backend).toBe('canvas2d');
    expect(rep.blankCheck.blank).toBe(false);
    expect(rep.rgba?.length).toBe(64 * 64 * 4);
    renderer.destroy();
  });

  it('falls back to WebGL2 with naga std140 UBO when WebGPU is unavailable', async () => {
    const canvas = document.createElement('canvas');
    canvas.width = 48;
    canvas.height = 48;
    const uboBindings: number[] = [];
    const fakeGl = {
      VERTEX_SHADER: 0x8b31,
      FRAGMENT_SHADER: 0x8b30,
      COMPILE_STATUS: 0x8b81,
      LINK_STATUS: 0x8b82,
      UNIFORM_BUFFER: 0x8a11,
      DYNAMIC_DRAW: 0x88e8,
      TRIANGLES: 0x0004,
      createShader: () => ({}),
      shaderSource: () => {},
      compileShader: () => {},
      getShaderParameter: () => true,
      createProgram: () => ({}),
      attachShader: () => {},
      linkProgram: () => {},
      getProgramParameter: () => true,
      createBuffer: () => ({}),
      getUniformBlockIndex: () => 0,
      uniformBlockBinding: (_p: unknown, _idx: number, binding: number) => void uboBindings.push(binding),
      bindBufferBase: () => {},
      bindBuffer: () => {},
      bufferData: () => {},
      viewport: () => {},
      useProgram: () => {},
      drawArrays: () => {},
      deleteBuffer: () => {},
      deleteProgram: () => {},
    };
    vi.spyOn(canvas, 'getContext').mockImplementation((id: string) =>
      id === 'webgl2' ? (fakeGl as unknown as WebGL2RenderingContext) : null,
    );

    const renderer = new FieldShaderRenderer(
      canvas,
      { id: 'gl-field', expr: 'sin(x) + cos(y)', uniformBlocks: [std140Block] },
      { isSecureContext: false, gpu: null },
    );

    expect(await renderer.init()).toBe('webgl2');
    expect(uboBindings).toEqual([0]);
    renderer.renderFrame(0.5);
    expect(renderer.lastUniformBytes).not.toBeNull();
    renderer.destroy();
  });

  it('routes pure-expr fields directly to non-black Canvas2D contours even when WebGPU is present', async () => {
    const canvas = document.createElement('canvas');
    canvas.width = 96;
    canvas.height = 64;
    const fakeGpu: WebGpuNavigatorLike = {
      requestAdapter: async () => ({
        requestDevice: async () => ({
          createShaderModule: () => ({}),
          createBuffer: () => ({ destroy() {} }),
          queue: { writeBuffer: () => {}, submit: () => {} },
        }),
      }),
    };

    const renderer = new FieldShaderRenderer(
      canvas,
      { id: 'wave.field', expr: 'sin(k*x - w*t) + sin(k*y - w*t)', params: { k: 6, w: 2 } },
      { isSecureContext: true, gpu: fakeGpu },
    );

    expect(await renderer.init()).toBe('canvas2d');
    const frame = renderer.renderFrame(0.75);
    expect(frame.backend).toBe('canvas2d');
    expect(frame.blankCheck.blank).toBe(false);
    expect(frame.rgba?.length).toBe(96 * 64 * 4);
    renderer.destroy();
  });

  it('upscales downscaled Canvas2D frames across the full destination canvas via drawImage', async () => {
    const canvas = document.createElement('canvas');
    canvas.width = 80;
    canvas.height = 60;
    const drawImageCalls: Array<[number, number, number, number]> = [];
    const putImageDataCalls: Array<[number, number]> = [];
    const fakeCtx = {
      imageSmoothingEnabled: false,
      createImageData: (w: number, h: number) => ({ width: w, height: h, data: new Uint8ClampedArray(w * h * 4) }),
      putImageData: (_img: ImageData, x: number, y: number) => void putImageDataCalls.push([x, y]),
      drawImage: (_src: unknown, x: number, y: number, w: number, h: number) =>
        void drawImageCalls.push([x, y, w, h]),
    };
    vi.spyOn(canvas, 'getContext').mockImplementation((id: string) =>
      id === '2d' ? (fakeCtx as unknown as CanvasRenderingContext2D) : null,
    );

    const origCreate = document.createElement.bind(document);
    vi.spyOn(document, 'createElement').mockImplementation(((tag: string) => {
      const el = origCreate(tag);
      if (tag === 'canvas') {
        vi.spyOn(el as HTMLCanvasElement, 'getContext').mockImplementation((id: string) =>
          id === '2d' ? (fakeCtx as unknown as CanvasRenderingContext2D) : null,
        );
      }
      return el;
    }) as typeof document.createElement);

    let nowVal = 0;
    const renderer = new FieldShaderRenderer(
      canvas,
      { id: 'wave.scaled', expr: 'sin(x) + cos(y)' },
      {
        isSecureContext: false,
        gpu: null,
        frameBudgetMs: 10,
        nowMs: () => {
          nowVal += 25;
          return nowVal;
        },
      },
    );
    expect(await renderer.init()).toBe('canvas2d');
    // Trigger 3 slow frames to step resolutionScale down to 0.75, then render a 4th frame.
    renderer.renderFrame(0.1);
    renderer.renderFrame(0.2);
    renderer.renderFrame(0.3);
    expect(renderer.resolutionScale).toBe(0.75);
    renderer.renderFrame(0.4);
    expect(drawImageCalls.some(([x, y, w, h]) => x === 0 && y === 0 && w === 80 && h === 60)).toBe(true);
    renderer.destroy();
    vi.restoreAllMocks();
  });

  it('detectBlankRgba catches empty, transparent, black, uniform flat, and accepts contoured RGBA', () => {
    expect(detectBlankRgba(new Uint8ClampedArray(0), 0, 0).reason).toBe('empty');
    expect(detectBlankRgba(new Uint8ClampedArray(64 * 4), 8, 8).reason).toBe('all_transparent');

    const black = new Uint8ClampedArray(64 * 4);
    for (let i = 3; i < black.length; i += 4) black[i] = 255;
    expect(detectBlankRgba(black, 8, 8)).toMatchObject({ blank: true, reason: 'all_black' });

    const flatGray = new Uint8ClampedArray(64 * 4);
    for (let i = 0; i < flatGray.length; i += 4) {
      flatGray[i] = 100;
      flatGray[i + 1] = 100;
      flatGray[i + 2] = 100;
      flatGray[i + 3] = 255;
    }
    expect(detectBlankRgba(flatGray, 8, 8)).toMatchObject({ blank: true, reason: 'uniform_flat' });

    const varied = new Uint8ClampedArray(64 * 4);
    for (let i = 0; i < 64; i++) {
      varied[i * 4] = (i * 19) % 255;
      varied[i * 4 + 1] = (i * 37) % 255;
      varied[i * 4 + 2] = 120;
      varied[i * 4 + 3] = 255;
    }
    expect(detectBlankRgba(varied, 8, 8)).toMatchObject({ blank: false, reason: 'ok' });
  });

  it('FrameTimeWatchdog steps down resolution and eventually triggers fallback on sustained slow frames', () => {
    const wd = new FrameTimeWatchdog(20);
    expect(wd.resolutionScale).toBe(1.0);
    // 3 slow frames -> step down to 0.75
    wd.record(35);
    wd.record(35);
    expect(wd.record(35).resolutionScale).toBe(0.75);
    // 3 more -> 0.5
    wd.record(35);
    wd.record(35);
    expect(wd.record(35).resolutionScale).toBe(0.5);
    // 3 more -> 0.25
    wd.record(35);
    wd.record(35);
    expect(wd.record(35).resolutionScale).toBe(0.25);
    // 3 more at minimum resolution -> request backend fallback!
    wd.record(35);
    wd.record(35);
    expect(wd.record(35).shouldFallback).toBe(true);
  });
});

describe('3. AudioMasterClock (Lookahead, Tidal, Glides, Dynamic Word Anchors, Latency, Muted Twin)', () => {
  it('schedules notes strictly via lookahead atMs (ZERO simultaneous-note bug!)', () => {
    const { ctx, startedOscs } = createFakeAudioContext(48000);
    const clock = new AudioMasterClock({ audioContext: ctx, lookaheadMs: 100 });

    clock.scheduleNote({ id: 'n1', atMs: 0, durMs: 120, hz: 261.63 });
    clock.scheduleNote({ id: 'n2', atMs: 250, durMs: 120, hz: 329.63 });
    clock.scheduleNote({ id: 'n3', atMs: 600, durMs: 120, hz: 392.0 });

    // At t=0ms with lookahead 100ms, ONLY n1 should be scheduled!
    clock.tick(0);
    expect(startedOscs).toHaveLength(1);
    expect(startedOscs[0].startAt).toBeCloseTo(1.0, 4);

    // At t=200ms, n2 (at 250ms -> +0.05s from ctx.currentTime) enters the lookahead window!
    ctx.advanceSec(0.2);
    clock.tick(200);
    expect(startedOscs).toHaveLength(2);
    expect(startedOscs[1].startAt).toBeCloseTo(1.25, 4);
    expect(startedOscs[1].startAt).toBeGreaterThan(startedOscs[0].startAt + 0.2);

    // At t=550ms, n3 (at 600ms) schedules strictly at 1.60s!
    ctx.advanceSec(0.35);
    clock.tick(550);
    expect(startedOscs).toHaveLength(3);
    expect(startedOscs[2].startAt).toBeCloseTo(1.6, 4);
    clock.destroy();
  });

  it('compiles Tidal mini-notation including Euclidean rhythms and schedules glides + sonify', () => {
    expect(euclideanPattern(3, 8)).toEqual([true, false, false, true, false, false, true, false]);
    const tidal = compileTidalPattern('c4 [e4 g4] ~ a4', { cycleMs: 1000, cycles: 1 });
    expect(tidal.map((e) => Math.round(e.atMs))).toEqual([0, 250, 375, 750]);

    const { ctx, startedOscs } = createFakeAudioContext(48000);
    const clock = new AudioMasterClock({ audioContext: ctx, lookaheadMs: 150 });
    clock.scheduleGlide({ id: 'g-rise', atMs: 0, durMs: 300, direction: 'rise' });
    clock.scheduleGlide({ id: 'g-fall', atMs: 400, durMs: 300, direction: 'fall' });

    clock.tick(0);
    expect(startedOscs[0].freqSets[0].val).toBeCloseTo(220, 1);
    expect(startedOscs[0].freqExpRamps[0].val).toBeCloseTo(660, 1);

    ctx.advanceSec(0.35);
    clock.tick(350);
    expect(startedOscs[1].freqSets[0].val).toBeCloseTo(660, 1);
    expect(startedOscs[1].freqExpRamps[0].val).toBeCloseTo(220, 1);

    // Continuous sonify maps perceptually onto pitch + filter cutoff.
    const low = mapSonifyValue(0, { min: 0, max: 10, minHz: 200, maxHz: 800 });
    const mid = mapSonifyValue(5, { min: 0, max: 10, minHz: 200, maxHz: 800 });
    const high = mapSonifyValue(10, { min: 0, max: 10, minHz: 200, maxHz: 800 });
    expect(low.hz).toBeCloseTo(200, 3);
    expect(mid.hz).toBeCloseTo(400, 3); // exact octave midpoint!
    expect(high.hz).toBeCloseTo(800, 3);
    expect(high.filterHz).toBeGreaterThan(low.filterHz);
    clock.destroy();
  });

  it('computes dynamic-Hz word anchors (22050/48000/16000 Hz) and output device latency compensation', () => {
    expect(byteOffsetToSecs(22050 * 4, 4, 22050)).toBeCloseTo(1.0, 6);
    expect(byteOffsetToSecs(48000 * 4 * 0.5, 4, 48000)).toBeCloseTo(0.5, 6);
    expect(byteOffsetToSecs(16000 * 4 * 2, 4, 16000)).toBeCloseTo(2.0, 6);

    const { ctx } = createFakeAudioContext(48000);
    const clock = new AudioMasterClock({ audioContext: ctx, outputDevice: 'BluetoothA2dp' });
    expect(clock.outputLatencyMs).toBe(OUTPUT_DEVICE_LATENCY_MS.BluetoothA2dp);
    expect(clock.compensatedVisualTimeMs(500)).toBe(700);

    clock.setOutputDevice('AirPlay');
    expect(clock.outputLatencyMs).toBe(2000);

    const fired: string[] = [];
    clock.onWordAnchor((a) => void fired.push(a.word));
    clock.setOutputDevice('BuiltIn', 20);
    clock.registerWordAnchors(
      [
        { word: 'Hello', byteOffset: 0 },
        { word: 'world', byteOffset: 48000 * 4 * 0.5 }, // 500ms at 48kHz
      ],
      { sampleRate: 48000, bytesPerFrame: 4 },
    );

    clock.tick(10); // Before 0 + 20ms latency
    expect(fired).toEqual([]);
    clock.tick(25); // After 0 + 20ms latency
    expect(fired).toEqual(['Hello']);
    clock.tick(510); // Before 500 + 20ms latency
    expect(fired).toEqual(['Hello']);
    clock.tick(525); // After 500 + 20ms latency
    expect(fired).toEqual(['Hello', 'world']);
    clock.destroy();
  });

  it('plays 2-4ms bandpass click fallback + pseudo-haptics AND guarantees 100% muted visual equivalence', () => {
    const { ctx, startedOscs, startedBuffers } = createFakeAudioContext(48000);
    const clock = new AudioMasterClock({ audioContext: ctx, muted: false });

    const res = clock.triggerHaptic('detent');
    expect(res.channel).toBe('audio');
    expect(res.clickDurationMs).toBeGreaterThanOrEqual(2);
    expect(res.clickDurationMs).toBeLessThanOrEqual(4);
    expect(startedBuffers).toHaveLength(1);
    expect(startedBuffers[0].filterType).toBe('bandpass');
    expect(startedBuffers[0].durationSec * 1000).toBeGreaterThanOrEqual(2);
    expect(startedBuffers[0].durationSec * 1000).toBeLessThanOrEqual(4);

    // Pseudo-haptics + spring settle (reducedMotion collapses to 1 snap frame).
    expect(applyPseudoHapticGain(10, 'heavy')).toBeCloseTo(4.5, 4);
    expect(computeSpringSettle(0, 100, { reducedMotion: false }).length).toBeGreaterThan(3);
    expect(computeSpringSettle(0, 100, { reducedMotion: true })).toEqual([{ tMs: 0, value: 100, velocity: 0 }]);

    // Muted visual equivalence: ZERO audio nodes created, EVERY cue emits a VisualPulseDescriptor!
    const mutedPulses: VisualPulseDescriptor[] = [];
    const mutedClock = new AudioMasterClock({
      audioContext: ctx,
      muted: true,
      onVisualPulse: (p) => void mutedPulses.push(p),
    });
    const oscBefore = startedOscs.length;
    const bufBefore = startedBuffers.length;

    mutedClock.scheduleNote({ id: 'm1', atMs: 0, durMs: 100, hz: 440, label: 'A4' });
    mutedClock.scheduleGlide({ id: 'm2', atMs: 10, durMs: 120, direction: 'rise' });
    mutedClock.tick(0);
    mutedClock.sonify(0.75);
    const hapticMuted = mutedClock.triggerHaptic('snap');

    expect(startedOscs.length).toBe(oscBefore);
    expect(startedBuffers.length).toBe(bufBefore);
    expect(hapticMuted.channel).toBe('visual');
    expect(mutedPulses.map((p) => p.kind)).toEqual(['note', 'glide', 'sonify', 'haptic']);
    expect(mutedPulses.every((p) => p.muted === true)).toBe(true);

    clock.destroy();
    mutedClock.destroy();
  });
});

describe('4. ControlSurface (Distinct Primitives + Mouse/Keyboard Bet-Gate + Lockouts + Gap Bracket)', () => {
  it('supports all 6 distinct primitives preserving label and feel', () => {
    const surface = new ControlSurface();
    surface.registerControl({ kind: 'handle', id: 'h1', param: 'mass', label: 'Mass', min: 1, max: 10, value: 4, feel: 'heavy' });
    surface.registerControl({ kind: 'slider', id: 's1', param: 'freq', label: 'Frequency', min: 1, max: 20, value: 5, unit: 'Hz', ticks: [1, 10, 20], feel: 'detent', detent: 10 });
    surface.registerControl({ kind: 'toggle', id: 'cups', param: 'cups', label: 'Three Cups', states: ['up', 'down'], count: 3, value: ['up', 'up', 'up'], feel: 'snap' });
    surface.registerControl({ kind: 'vector', id: 'vel', param: 'velocity', label: 'Velocity', minX: -5, maxX: 5, minY: -5, maxY: 5, value: { x: 1, y: 2 }, feel: 'sticky' });
    surface.registerControl({ kind: 'token', id: 'piece', param: 'slot', label: 'Knight', slots: ['A1', 'B3', 'C2'], value: 'A1', feel: 'snap' });
    surface.registerControl({
      kind: 'rule',
      id: 'parity',
      label: 'All cups flipped',
      ruleKind: 'win',
      evaluate: (vals) => {
        const cups = vals.cups as string[] | undefined;
        const allDown = Array.isArray(cups) && cups.every((c) => c === 'down');
        return { satisfied: allDown, impossible: false, reason: allDown ? 'Solved!' : 'Keep flipping' };
      },
    });

    const host = document.createElement('div');
    for (const id of ['h1', 's1', 'cups', 'vel', 'piece', 'parity']) {
      host.append(surface.mountControl(id));
    }

    expect(host.querySelector('[data-control-id="h1"]')?.getAttribute('data-feel')).toBe('heavy');
    expect(host.querySelector('[data-control-id="s1"] [data-role="ticks"]')?.children.length).toBe(3);

    // Flip 3 cups independently via DOM buttons -> rule transitions to satisfied!
    const cupBtns = host.querySelectorAll<HTMLButtonElement>('[data-control-id="cups"] button.ls-toggle-item');
    expect(cupBtns).toHaveLength(3);
    cupBtns[0].click();
    cupBtns[1].click();
    expect((surface.getValue('parity') as { satisfied: boolean }).satisfied).toBe(false);
    cupBtns[2].click();
    expect((surface.getValue('parity') as { satisfied: boolean }).satisfied).toBe(true);
    expect(host.querySelector('[data-control-id="parity"]')?.getAttribute('data-rule-state')).toBe('satisfied');

    // Token moves between discrete slots.
    const slotB3 = host.querySelector<HTMLButtonElement>('[data-control-id="piece"] button[data-slot="B3"]');
    slotB3?.click();
    expect(surface.getValue('piece')).toBe('B3');

    // Vector supports 2D keyboard nudging without collapsing into 1D float!
    const vecSvg = host.querySelector<SVGSVGElement>('[data-control-id="vel"] svg.ls-vector-grid')!;
    vecSvg.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
    vecSvg.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true }));
    const vVal = surface.getValue('vel') as { x: number; y: number };
    expect(vVal.x).toBeGreaterThan(1);
    expect(vVal.y).toBeGreaterThan(2);
  });

  it('fixes mouse AND keyboard bet-gate (ArrowRight never early-commits; commits on Enter/blur/button with non-pointer parity)', () => {
    const surface = new ControlSurface();
    surface.applyOp({
      op: 'control',
      step: 1,
      spec: {
        kind: 'handle',
        id: 'peak',
        param: 'peak',
        label: 'Peak position',
        min: 0,
        max: 10,
        step: 1,
        value: 2,
        feel: 'detent',
        detent: 7,
      },
    });
    surface.applyOp({
      op: 'bet_gate',
      step: 1,
      betId: 'bet-1',
      targetControlId: 'peak',
      prompt: 'Where does the peak land?',
      hiddenTruth: 7,
    });
    // Post-gate ops MUST be quarantined (not in `_applied`, never leaked on scrub!)
    surface.applyOp({ op: 'set', step: 2, controlId: 'peak', value: 7 });
    surface.applyOp({ op: 'note_text', step: 2, id: 'reveal-note', text: 'Secret truth is 7!' });

    // Pre-reveal lockouts:
    // 1. `feel: 'detent'` is blocked pre-reveal so learner cannot feel hidden answer!
    expect(surface.getEffectiveFeel('peak')).toBeUndefined();
    // 2. Post-gate ops stay queued and NEVER leak across scrubbing!
    expect(surface.queuedPostGateCount).toBe(2);
    const scrubPreReveal = surface.replayAtStep(99);
    expect(scrubPreReveal.notes['reveal-note']).toBeUndefined();
    expect(scrubPreReveal.controls.peak).toBe(2);

    const card = surface.mountControl('peak');
    const input = card.querySelector<HTMLInputElement>('input[type="range"]')!;
    const events: Array<{ commit: boolean; modality: string; kinematics: unknown; value: unknown }> = [];
    surface.onChange((ev) =>
      events.push({ commit: ev.commit, modality: ev.modality, kinematics: ev.kinematics, value: ev.value }),
    );

    // Keyboard ArrowRight x3 + browser-synthesized `change` event MUST NOT commit early!
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
    input.dispatchEvent(new Event('change', { bubbles: true }));
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));

    expect(surface.hasUnresolvedGate()).toBe(true);
    expect(surface.getValue('peak')).toBe(5);
    expect(events.every((e) => e.commit === false)).toBe(true);
    expect(events.every((e) => e.kinematics === undefined)).toBe(true);

    // Pressing Enter commits strictly ONCE with modality='keyboard' and kinematics=undefined!
    const redrawBeforeSnap = surface.getRedrawCount('peak');
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));

    expect(surface.hasUnresolvedGate()).toBe(false);
    const commitEv = events.find((e) => e.commit === true);
    expect(commitEv).toBeDefined();
    expect(commitEv?.modality).toBe('keyboard');
    expect(commitEv?.kinematics).toBeUndefined();
    expect(controlConfidenceFactor(commitEv?.kinematics as undefined)).toBe(1.0);

    // Post-gate `set` snapped value to truth (7) AND NEVER dropped handle DOM redraw!
    expect(surface.getValue('peak')).toBe(7);
    expect(input.value).toBe('7');
    expect(card.querySelector('[data-role="readout"]')?.textContent).toBe('7');
    expect(surface.getRedrawCount('peak')).toBeGreaterThan(redrawBeforeSnap);

    // Post-reveal re-enables `feel: 'detent'`!
    expect(surface.getEffectiveFeel('peak')).toBe('detent');

    // Post-reveal draws ghost bet (5) + truth (7) + connecting gap bracket (Δ 2)!
    const ghost = card.querySelector('[data-role="bet-ghost"]');
    const truth = card.querySelector('[data-role="bet-truth"]');
    const gap = card.querySelector('[data-role="bet-gap"]');
    expect(ghost?.getAttribute('data-bet-value')).toBe('5');
    expect(truth?.getAttribute('data-truth-value')).toBe('7');
    expect(gap?.getAttribute('data-gap')).toBe('2');
  });

  it('pointer drag updates live on input (commit=false) and commits once on release with pointer kinematics', () => {
    const surface = new ControlSurface();
    surface.applyOp({
      op: 'control',
      spec: { kind: 'slider', id: 'angle', param: 'angle', label: 'Angle', min: 0, max: 90, step: 1, value: 30 },
    });
    surface.applyOp({
      op: 'bet_gate',
      betId: 'b-angle',
      targetControlId: 'angle',
      prompt: 'Predict launch angle',
      hiddenTruth: 45,
    });

    const card = surface.mountControl('angle');
    const input = card.querySelector<HTMLInputElement>('input[type="range"]')!;
    const commits: Array<{ modality: string; hasKinematics: boolean; val: unknown }> = [];
    surface.onChange((ev) => {
      if (ev.commit) commits.push({ modality: ev.modality, hasKinematics: ev.kinematics !== undefined, val: ev.value });
    });

    input.dispatchEvent(new Event('pointerdown', { bubbles: true }));
    input.value = '40';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    input.value = '50';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    // Still dragging -> ZERO commits yet!
    expect(commits).toHaveLength(0);
    expect(surface.hasUnresolvedGate()).toBe(true);

    // Release -> commits ONCE with pointer kinematics!
    input.dispatchEvent(new Event('pointerup', { bubbles: true }));
    expect(commits).toHaveLength(1);
    expect(commits[0]).toEqual({ modality: 'pointer', hasKinematics: true, val: 50 });
    expect(surface.hasUnresolvedGate()).toBe(false);
  });

  it('commits on keyboard blur ONLY when dirty, and supports explicit Commit button', () => {
    const surface = new ControlSurface();
    surface.applyOp({
      op: 'control',
      spec: { kind: 'handle', id: 'h-blur', param: 'h', label: 'Height', min: 0, max: 10, step: 1, value: 4 },
    });
    surface.applyOp({
      op: 'bet_gate',
      betId: 'b-blur',
      targetControlId: 'h-blur',
      prompt: 'Guess height',
      hiddenTruth: 6,
    });
    const card = surface.mountControl('h-blur');
    const input = card.querySelector<HTMLInputElement>('input[type="range"]')!;

    // Blur without touching arrows MUST NOT commit!
    input.dispatchEvent(new FocusEvent('blur', { bubbles: true }));
    expect(surface.hasUnresolvedGate()).toBe(true);

    // ArrowRight makes dirty, then blur commits with keyboard modality & kinematics=undefined!
    const events: Array<{ commit: boolean; modality: string; kinematics: unknown }> = [];
    surface.onChange((e) => events.push({ commit: e.commit, modality: e.modality, kinematics: e.kinematics }));
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
    expect(surface.hasUnresolvedGate()).toBe(true);
    input.dispatchEvent(new FocusEvent('blur', { bubbles: true }));
    expect(surface.hasUnresolvedGate()).toBe(false);
    const committed = events.find((e) => e.commit);
    expect(committed).toEqual({ commit: true, modality: 'keyboard', kinematics: undefined });

    // Explicit Commit button path
    const s2 = new ControlSurface();
    s2.applyOp({
      op: 'control',
      spec: { kind: 'handle', id: 'h-btn', param: 'p', label: 'Pitch', min: 0, max: 10, step: 1, value: 2 },
    });
    s2.applyOp({
      op: 'bet_gate',
      betId: 'b-btn',
      targetControlId: 'h-btn',
      prompt: 'Guess pitch',
      hiddenTruth: 9,
    });
    const card2 = s2.mountControl('h-btn');
    const btn = card2.querySelector<HTMLButtonElement>('[data-role="commit-bet"]')!;
    expect(btn.hasAttribute('hidden')).toBe(false);
    btn.click();
    expect(s2.hasUnresolvedGate()).toBe(false);
    expect(btn.hasAttribute('hidden')).toBe(true);
  });
});

describe('5. CreativeCellRuntime (Verlet, ASCII Rule Grid, Fixed-dt Rewind, Budget Guard)', () => {
  it('runs Verlet stick/spring/gravity simulation with bit-for-bit deterministic fixed-dt rewind/scrub', () => {
    const cell = new CreativeCellRuntime({
      id: 'pendulum',
      seed: 42,
      fixedDtMs: 16,
      handles: { gravity: 1 },
      verlet: {
        width: 400,
        height: 300,
        gravity: { x: 0, y: 500 },
        particles: [
          { id: 'anchor', x: 200, y: 40, oldX: 200, oldY: 40, pinned: true },
          { id: 'bob', x: 280, y: 40, oldX: 280, oldY: 40 },
          { id: 'tail', x: 330, y: 40, oldX: 330, oldY: 40 },
        ],
        sticks: [{ a: 'anchor', b: 'bob', length: 80 }],
        springs: [{ a: 'bob', b: 'tail', restLength: 50, k: 40 }],
      },
    });

    let tick10Snap: unknown;
    for (let i = 1; i <= 25; i++) {
      const res = cell.stepOnce();
      if (i === 10) tick10Snap = res.stateSnapshot;
    }

    // Bob should have swung downward under gravity while staying ~80px from pinned anchor.
    const finalWorld = cell.lastResult.stateSnapshot.verlet as {
      particles: Array<{ id: string; x: number; y: number }>;
    };
    const anchor = finalWorld.particles.find((p) => p.id === 'anchor')!;
    const bob = finalWorld.particles.find((p) => p.id === 'bob')!;
    expect(bob.y).toBeGreaterThan(45);
    expect(Math.hypot(bob.x - anchor.x, bob.y - anchor.y)).toBeCloseTo(80, 0);

    // Scrubbing back to tick 10 reproduces the EXACT bit-for-bit snapshot!
    const rewound = cell.scrubToTick(10);
    expect(rewound.tick).toBe(10);
    expect(rewound.stateSnapshot).toEqual(tick10Snap);
  });

  it('executes PuzzleScript-style ASCII rule grid and supports deterministic rewind', () => {
    const cell = new CreativeCellRuntime({
      id: 'sokoban',
      asciiGrid: {
        rows: ['#####', '#PB.O#', '#####'],
        rules: [
          { match: ['P', 'B', '.'], replace: ['.', 'P', 'B'] },
          { match: ['P', '.'], replace: ['.', 'P'] },
        ],
      },
    });

    cell.stepOnce({ action: 'right' });
    expect((cell.lastResult.stateSnapshot.grid as { won: boolean }).won).toBe(false);
    cell.stepOnce({ action: 'right' });
    const wonGrid = cell.lastResult.stateSnapshot.grid as { won: boolean; cells: string[]; moves: number };
    expect(wonGrid.won).toBe(true);
    expect(wonGrid.moves).toBe(2);
    expect(wonGrid.cells.includes('*')).toBe(true);

    // Rewind to tick 1 un-wins cleanly.
    cell.scrubToTick(1);
    expect((cell.lastResult.stateSnapshot.grid as { won: boolean }).won).toBe(false);
  });

  it('exposes ONLY frozen safe capabilities and enforces maxStepMs budget guard', () => {
    let fakeClock = 0;
    let sawKeys: string[] = [];
    const cell = new CreativeCellRuntime({
      id: 'budget-test',
      maxStepMs: 5,
      nowMs: () => fakeClock,
      stepFn: (caps) => {
        sawKeys = Object.keys(caps).sort();
        // Simulate an expensive step taking 12ms (> 5ms budget).
        fakeClock += 12;
        caps.state.set('r', caps.rng());
      },
    });

    const res = cell.advance(64);
    expect(sawKeys).toEqual(['draw', 'handle', 'rng', 'sound', 'state']);
    expect(res.budgetExceeded).toBe(true);
    // Halted after 1 over-budget substep instead of running all 4!
    expect(res.tick).toBe(1);
  });
});

describe('6. SheetAuthoringEngine (Ink, Drag Distillation, Non-Pointer Parity, Explore, RemixFork)', () => {
  it('simplifies 60Hz ink strokes and drag traces with ZERO 60Hz spam and <= 60 tok/turn batch', () => {
    const engine = new SheetAuthoringEngine();
    const emittedEvents: string[] = [];
    engine.onEvent((ev) => void emittedEvents.push(ev.type));

    // Draw 100 collinear-ish ink points -> emits ZERO events until endInkStroke!
    engine.beginInkStroke({ x: 0, y: 0, pressure: 0.4, tMs: 0 });
    for (let i = 1; i <= 100; i++) {
      engine.appendInkPoint(i * 2, i * 0.5, 0.4 + i * 0.004, i * 16);
    }
    expect(emittedEvents).toHaveLength(0);
    const stroke = engine.endInkStroke(1.5)!;
    expect(emittedEvents).toEqual(['LearnerInk']);
    expect(stroke.points.length).toBeLessThan(10);

    // Record 60 drag samples -> ZERO events until flushDrag!
    for (let i = 0; i < 60; i++) {
      engine.recordDragSample({
        controlId: 'freq',
        param: 'freq',
        value: i < 30 ? i : 60 - i,
        min: 0,
        max: 30,
        tMs: i * 16,
        modality: 'pointer',
      });
    }
    expect(emittedEvents).toEqual(['LearnerInk']);
    const dragAtom = engine.flushDrag('freq')!;
    expect(emittedEvents).toEqual(['LearnerInk', 'LearnerDrag']);
    expect(dragAtom.compact).toContain('slider id=freq');
    expect(dragAtom.internalOnly).toBe(true);

    // Keyboard BetResolve enforces non-pointer parity (`kinematics: undefined`, confidence = 1.0)!
    const betAtom = engine.recordBetResolve({
      betId: 'b1',
      controlId: 'peak',
      learnerValue: 3,
      truthValue: 5,
      modality: 'keyboard',
    });
    expect(betAtom.kinematics).toBeUndefined();
    expect(betAtom.confidenceFactor).toBe(1.0);
    expect(betAtom.compact).not.toContain('dwell=');
    expect(betAtom.compact).toContain('prediction id=peak val=3 truth=5 gap=2');

    // Post-reveal dragging on `peak` emits spontaneous `explore` atom!
    engine.recordDragSample({ controlId: 'peak', param: 'peak', value: 4, min: 0, max: 10, tMs: 100, modality: 'pointer' });
    engine.recordDragSample({ controlId: 'peak', param: 'peak', value: 8, min: 0, max: 10, tMs: 200, modality: 'pointer' });
    const exploreAtom = engine.flushDrag('peak')!;
    expect(exploreAtom.kind).toBe('explore');

    // LieTap + RemixFork
    engine.recordLieTap({ lieId: 'lie-1', targetId: 'node-b', tappedId: 'node-a', modality: 'pointer' });
    engine.recordLieTap({ lieId: 'lie-1', targetId: 'node-b', tappedId: 'node-b', modality: 'pointer' });
    engine.recordRemixFork({ branchId: 'remix-1', parentRev: 'rev:5', patch: { gravity: 0.5 } });

    const batch = engine.flushTurnBatch(MAX_TURN_TOKENS);
    expect(batch.internalOnly).toBe(true);
    expect(batch.tokenCount).toBeLessThanOrEqual(MAX_TURN_TOKENS);
    // Highest priority atom (`bet`) comes first!
    expect(batch.atoms[0].kind).toBe('bet');
  });
});

describe('7. Security & DOM Hygiene Static Guard', () => {
  it('contains ZERO innerHTML, outerHTML, eval, or new Function in runtime/src/living-sheet/**', () => {
    const cwd = (globalThis as unknown as { process: { cwd: () => string } }).process.cwd();
    const dir = resolve(cwd, 'src/living-sheet');
    const files = (readdirSync(dir) as string[]).filter((f: string) => f.endsWith('.ts'));
    expect(files.length).toBeGreaterThanOrEqual(7);
    const forbidden = [/\.innerHTML\b/, /\.outerHTML\b/, /\beval\s*\(/, /\bnew\s+Function\b/];
    for (const file of files) {
      const raw = readFileSync(join(dir, file), 'utf8') as string;
      const codeOnly = raw.replace(/\/\*[\s\S]*?\*\//g, '').replace(/\/\/.*$/gm, '');
      for (const re of forbidden) {
        expect(re.test(codeOnly), `${file} matched forbidden pattern ${re}`).toBe(false);
      }
    }
  });
});
