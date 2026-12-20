/**
 * Living Sheet Sample-Accurate Master Clock, Tidal Scheduler, Word-Anchored Sync,
 * Output Device Latency Compensation, 2-4ms Bandpass Click Fallback, Pseudo-Haptics,
 * and 100% Muted Visual Equivalence.
 *
 * Strictly zero `eval`, zero `new Function`, zero `innerHTML`.
 */

export type OutputDeviceClass = 'BuiltIn' | 'Hdmi' | 'Usb' | 'BluetoothA2dp' | 'AirPlay';

export type AudioVoiceKind = 'sine' | 'triangle' | 'pluck' | 'bell' | 'glide' | 'click';

export type SemanticFeel = 'heavy' | 'sticky' | 'snap' | 'detent';

export type ModalityHapticChannel = 'native' | 'audio' | 'visual';

export interface TtsAudioFormat {
  /** Dynamic observed sample rate (e.g. 22050, 48000, 16000 Hz — never hardcoded). */
  sampleRate: number;
  /** Bytes per audio frame (e.g. 4 for mono f32). */
  bytesPerFrame: number;
  channels?: number;
}

export interface RawWordMarker {
  id?: string;
  word: string;
  /** Byte offset in captured PCM buffer (`AVSpeechSynthesisMarker.byteSampleOffset`). */
  byteOffset: number;
  kind?: 'word' | 'sentence' | 'bookmark';
  bookmarkName?: string;
}

export interface WordAnchor {
  id: string;
  wordIndex: number;
  word: string;
  rawByteOffset: number;
  startSec: number;
  startMs: number;
  kind: 'word' | 'sentence' | 'bookmark';
}

export interface ScheduledAudioCue {
  id: string;
  kind: 'note' | 'glide' | 'click';
  /** Strict onset time on the master clock timeline (ms). */
  atMs: number;
  durMs: number;
  hz: number;
  endHz?: number;
  curve?: 'exponential' | 'linear';
  voice: AudioVoiceKind;
  velocity: number;
  feel?: SemanticFeel;
  label?: string;
}

export interface SonifyOptions {
  min?: number;
  max?: number;
  minHz?: number;
  maxHz?: number;
  timbre?: 'sine' | 'triangle' | 'warm' | 'bright';
  filterHzRange?: [number, number];
  id?: string;
}

export interface SonifyMapping {
  normalized: number;
  hz: number;
  filterHz: number;
  timbre: 'sine' | 'triangle' | 'warm' | 'bright';
}

export interface VisualPulseDescriptor {
  id: string;
  kind: 'note' | 'glide' | 'sonify' | 'haptic' | 'word';
  atMs: number;
  durMs: number;
  intensity: number;
  /** Normalized pitch in [0, 1] for visual height/color mapping when muted. */
  normalizedPitch: number;
  direction?: 'rise' | 'fall' | 'steady';
  feel?: SemanticFeel;
  label?: string;
  muted: boolean;
}

export interface SpringFrame {
  tMs: number;
  value: number;
  velocity: number;
}

export interface HapticTriggerResult {
  feel: SemanticFeel;
  channel: ModalityHapticChannel;
  clickDurationMs: number;
  visualPulse: VisualPulseDescriptor;
}

/* ---- Minimal WebAudio structural interfaces for strict typing & testability ---- */

export interface AudioParamLike {
  value: number;
  setValueAtTime: (value: number, startTime: number) => unknown;
  linearRampToValueAtTime: (value: number, endTime: number) => unknown;
  exponentialRampToValueAtTime: (value: number, endTime: number) => unknown;
  cancelScheduledValues?: (startTime: number) => unknown;
}

export interface AudioNodeLike {
  connect: (dest: AudioNodeLike) => unknown;
  disconnect?: () => void;
}

export interface OscillatorNodeLike extends AudioNodeLike {
  type: OscillatorType;
  frequency: AudioParamLike;
  start: (when?: number) => void;
  stop: (when?: number) => void;
}

export interface GainNodeLike extends AudioNodeLike {
  gain: AudioParamLike;
}

export interface BiquadFilterNodeLike extends AudioNodeLike {
  type: BiquadFilterType;
  frequency: AudioParamLike;
  Q: AudioParamLike;
}

export interface BufferSourceNodeLike extends AudioNodeLike {
  buffer: AudioBuffer | { length: number; sampleRate: number } | null;
  start: (when?: number) => void;
  stop: (when?: number) => void;
}

export interface AudioContextLike {
  readonly currentTime: number;
  readonly sampleRate: number;
  readonly state: AudioContextState;
  readonly destination: AudioNodeLike;
  resume?: () => Promise<void>;
  close?: () => Promise<void>;
  createOscillator: () => OscillatorNodeLike;
  createGain: () => GainNodeLike;
  createBiquadFilter: () => BiquadFilterNodeLike;
  createBuffer: (channels: number, length: number, sampleRate: number) => {
    length: number;
    sampleRate: number;
    getChannelData: (channel: number) => Float32Array;
  };
  createBufferSource: () => BufferSourceNodeLike;
}

export interface AudioClockOptions {
  /** Injectable single AudioContext or factory (keeps one master clock). */
  audioContext?: AudioContextLike | (() => AudioContextLike | null);
  muted?: boolean;
  outputDevice?: OutputDeviceClass;
  /** Optional live CoreAudio latency override in ms. */
  overrideLatencyMs?: number;
  /** Lookahead window in ms. Default 120ms. */
  lookaheadMs?: number;
  /** Scheduler poll interval in ms. Default 25ms. */
  schedulerIntervalMs?: number;
  onVisualPulse?: (pulse: VisualPulseDescriptor) => void;
  onWordAnchor?: (anchor: WordAnchor) => void;
}

/** Nominal CoreAudio output device latencies matching `crates/dsp/src/clock.rs`. */
export const OUTPUT_DEVICE_LATENCY_MS: Readonly<Record<OutputDeviceClass, number>> = {
  BuiltIn: 16.73,
  Hdmi: 19.17,
  Usb: 15.0,
  BluetoothA2dp: 200.0,
  AirPlay: 2000.0,
};

function clamp(v: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, v));
}

/**
 * Exact byte-offset to seconds conversion (`byteOffset / (bytesPerFrame * sampleRate)`).
 * Supports dynamic 22050 / 48000 / 16000 Hz or any observed runtime PCM format.
 */
export function byteOffsetToSecs(
  byteOffset: number,
  bytesPerFrame: number,
  sampleRate: number,
): number {
  if (
    !Number.isFinite(byteOffset) ||
    !Number.isFinite(bytesPerFrame) ||
    !Number.isFinite(sampleRate) ||
    byteOffset <= 0 ||
    bytesPerFrame <= 0 ||
    sampleRate <= 0
  ) {
    return 0;
  }
  return byteOffset / (bytesPerFrame * sampleRate);
}

export function byteOffsetToMs(
  byteOffset: number,
  bytesPerFrame: number,
  sampleRate: number,
): number {
  return byteOffsetToSecs(byteOffset, bytesPerFrame, sampleRate) * 1000;
}

export function normalizePitch(hz: number, minHz = 110, maxHz = 1760): number {
  const safeHz = clamp(Number.isFinite(hz) ? hz : 440, minHz, maxHz);
  const lo = Math.log2(minHz);
  const hi = Math.log2(maxHz);
  return clamp((Math.log2(safeHz) - lo) / Math.max(1e-6, hi - lo), 0, 1);
}

/**
 * Maps a continuous scalar value into perceptual pitch (Hz) + filter timbre.
 */
export function mapSonifyValue(val: number, opts: SonifyOptions = {}): SonifyMapping {
  const min = opts.min ?? 0;
  const max = opts.max ?? 1;
  const minHz = Math.max(40, opts.minHz ?? 180);
  const maxHz = Math.max(minHz + 10, opts.maxHz ?? 960);
  const timbre = opts.timbre ?? 'warm';
  const [fMin, fMax] = opts.filterHzRange ?? [320, 4200];
  const span = max - min || 1;
  const normalized = clamp((val - min) / span, 0, 1);
  // Perceptual log-frequency mapping (equal steps = equal musical intervals).
  const hz = minHz * Math.pow(maxHz / minHz, normalized);
  const filterHz = fMin * Math.pow(fMax / Math.max(1, fMin), normalized);
  return { normalized, hz, filterHz, timbre };
}

/**
 * Pseudo-haptic pointer gain shaping for MacBook Neo and trackpad/mouse without force motor.
 */
export function applyPseudoHapticGain(
  delta: number,
  feel: SemanticFeel,
  nearDetent = false,
): number {
  if (!Number.isFinite(delta)) return 0;
  switch (feel) {
    case 'heavy':
      return delta * 0.45;
    case 'sticky':
      return delta * (nearDetent ? 0.25 : 0.65);
    case 'detent':
      return delta * (nearDetent ? 0.35 : 0.92);
    case 'snap':
      return nearDetent ? delta * 1.15 : delta;
    default:
      return delta;
  }
}

/**
 * Computes a deterministic spring-settle trajectory (honor `reducedMotion` -> 1 frame snap).
 */
export function computeSpringSettle(
  from: number,
  to: number,
  opts?: { stiffness?: number; damping?: number; dtMs?: number; maxSteps?: number; reducedMotion?: boolean },
): SpringFrame[] {
  if (opts?.reducedMotion || Math.abs(to - from) < 1e-6) {
    return [{ tMs: 0, value: to, velocity: 0 }];
  }
  const stiffness = Math.max(20, opts?.stiffness ?? 260);
  const damping = Math.max(4, opts?.damping ?? 24);
  const dtMs = clamp(opts?.dtMs ?? 16, 4, 33);
  const dtSec = dtMs / 1000;
  const maxSteps = Math.max(1, Math.min(120, opts?.maxSteps ?? 45));

  const frames: SpringFrame[] = [];
  let pos = from;
  let vel = 0;

  for (let i = 0; i < maxSteps; i++) {
    const force = (to - pos) * stiffness - vel * damping;
    vel += force * dtSec;
    pos += vel * dtSec;
    frames.push({ tMs: (i + 1) * dtMs, value: pos, velocity: vel });
    if (Math.abs(to - pos) < 1e-3 && Math.abs(vel) < 1e-2) {
      frames[frames.length - 1] = { tMs: (i + 1) * dtMs, value: to, velocity: 0 };
      break;
    }
  }
  if (frames.length > 0 && frames[frames.length - 1].value !== to) {
    frames.push({ tMs: (frames.length + 1) * dtMs, value: to, velocity: 0 });
  }
  return frames;
}

/* ---- Clean-room Tidal Mini-Notation Compiler ---- */

const NOTE_SEMITONES: Readonly<Record<string, number>> = {
  c: 0,
  d: 2,
  e: 4,
  f: 5,
  g: 7,
  a: 9,
  b: 11,
};

export function parsePitchAtom(token: string): { hz: number; voice?: AudioVoiceKind } | null {
  const trimmed = token.trim().toLowerCase();
  if (!trimmed || trimmed === '~') return null;

  let voice: AudioVoiceKind | undefined;
  let pitchStr = trimmed;
  const colonIdx = trimmed.indexOf(':');
  if (colonIdx > 0) {
    const v = trimmed.slice(0, colonIdx) as AudioVoiceKind;
    if (v === 'sine' || v === 'triangle' || v === 'pluck' || v === 'bell' || v === 'glide' || v === 'click') {
      voice = v;
      pitchStr = trimmed.slice(colonIdx + 1);
    }
  }

  const hzMatch = /^(\d+(?:\.\d+)?)hz$/i.exec(pitchStr);
  if (hzMatch) {
    const hz = Number(hzMatch[1]);
    return Number.isFinite(hz) && hz > 0 ? { hz, voice } : null;
  }

  const noteMatch = /^([a-g])([#b]?)(-?\d)$/.exec(pitchStr);
  if (noteMatch) {
    const base = NOTE_SEMITONES[noteMatch[1]];
    const acc = noteMatch[2] === '#' ? 1 : noteMatch[2] === 'b' ? -1 : 0;
    const octave = Number(noteMatch[3]);
    const midi = (octave + 1) * 12 + base + acc;
    const hz = 440 * Math.pow(2, (midi - 69) / 12);
    return { hz, voice };
  }

  const rawNum = Number(pitchStr);
  if (Number.isFinite(rawNum) && rawNum > 15) {
    return { hz: rawNum, voice };
  }
  return null;
}

/** Bjorklund algorithm for Euclidean rhythms `(pulses, steps, rotation)`. */
export function euclideanPattern(pulses: number, steps: number, rotation = 0): boolean[] {
  const n = Math.max(1, Math.floor(steps));
  const k = clamp(Math.floor(pulses), 0, n);
  if (k === 0) return new Array<boolean>(n).fill(false);
  if (k === n) return new Array<boolean>(n).fill(true);

  let pattern: number[][] = [];
  let remainder: number[][] = [];
  for (let i = 0; i < k; i++) pattern.push([1]);
  for (let i = 0; i < n - k; i++) remainder.push([0]);

  while (remainder.length > 1) {
    const count = Math.min(pattern.length, remainder.length);
    const nextPattern: number[][] = [];
    for (let i = 0; i < count; i++) {
      nextPattern.push([...pattern[i], ...remainder[i]]);
    }
    const nextRemainder =
      pattern.length > count ? pattern.slice(count) : remainder.slice(count);
    pattern = nextPattern;
    remainder = nextRemainder;
  }

  const flat = [...pattern, ...remainder].flat().map((v) => v === 1);
  const rot = ((rotation % n) + n) % n;
  return rot === 0 ? flat : [...flat.slice(rot), ...flat.slice(0, rot)];
}

function splitTopLevel(input: string, sep: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < input.length; i++) {
    const ch = input[i];
    if (ch === '[' || ch === '<' || ch === '(') depth += 1;
    else if (ch === ']' || ch === '>' || ch === ')') depth = Math.max(0, depth - 1);
    else if (depth === 0 && ch === sep) {
      parts.push(input.slice(start, i));
      start = i + 1;
    }
  }
  parts.push(input.slice(start));
  return parts;
}

function tokenizeSequence(input: string): string[] {
  const tokens: string[] = [];
  let i = 0;
  const s = input.trim();
  while (i < s.length) {
    while (i < s.length && /\s/.test(s[i])) i++;
    if (i >= s.length) break;
    const start = i;
    let depth = 0;
    while (i < s.length) {
      const ch = s[i];
      if (ch === '[' || ch === '<' || ch === '(') depth += 1;
      else if (ch === ']' || ch === '>' || ch === ')') depth = Math.max(0, depth - 1);
      else if (depth === 0 && /\s/.test(ch)) break;
      i++;
    }
    tokens.push(s.slice(start, i));
  }
  return tokens;
}

/**
 * Compiles Tidal mini-notation (`c4 [e4 g4] ~ a4*2`, `<c4 e4>`, `c4(3,8)`, comma stacks)
 * into strictly time-ordered `ScheduledAudioCue[]` across `cycles`.
 */
export function compileTidalPattern(
  pattern: string,
  opts?: {
    cycleMs?: number;
    cycles?: number;
    startAtMs?: number;
    defaultVoice?: AudioVoiceKind;
    velocity?: number;
    idPrefix?: string;
  },
): ScheduledAudioCue[] {
  const cycleMs = Math.max(50, opts?.cycleMs ?? 1000);
  const cycles = Math.max(1, Math.floor(opts?.cycles ?? 1));
  const startAtMs = opts?.startAtMs ?? 0;
  const defaultVoice: AudioVoiceKind = opts?.defaultVoice ?? 'pluck';
  const velocity = clamp(opts?.velocity ?? 0.75, 0.05, 1);
  const idPrefix = opts?.idPrefix ?? 'tidal';
  const events: ScheduledAudioCue[] = [];
  let seqId = 0;

  const evalNode = (raw: string, winStart: number, winDur: number, cycleIdx: number): void => {
    const trimmed = raw.trim();
    if (!trimmed || trimmed === '~' || winDur <= 0) return;

    // Comma stacking (polyphony)
    const layers = splitTopLevel(trimmed, ',');
    if (layers.length > 1) {
      for (const layer of layers) {
        evalNode(layer, winStart, winDur, cycleIdx);
      }
      return;
    }

    const tokens = tokenizeSequence(trimmed);
    if (tokens.length > 1) {
      const slotDur = winDur / tokens.length;
      for (let idx = 0; idx < tokens.length; idx++) {
        evalNode(tokens[idx], winStart + idx * slotDur, slotDur, cycleIdx);
      }
      return;
    }

    let atom = tokens[0];
    if (!atom || atom === '~') return;

    // Handle trailing speed modifier `*n` or `/n`
    const modMatch = /^(.*?)([*/])(\d+(?:\.\d+)?)$/.exec(atom);
    if (modMatch && modMatch[1].length > 0) {
      const inner = modMatch[1];
      const op = modMatch[2];
      const factor = Number(modMatch[3]);
      if (Number.isFinite(factor) && factor > 0) {
        if (op === '*') {
          const reps = Math.max(1, Math.round(factor));
          const subDur = winDur / reps;
          for (let r = 0; r < reps; r++) {
            evalNode(inner, winStart + r * subDur, subDur, cycleIdx);
          }
          return;
        } else {
          // Slow down: play only on cycles divisible by factor
          const div = Math.max(1, Math.round(factor));
          if (cycleIdx % div === 0) {
            evalNode(inner, winStart, winDur, Math.floor(cycleIdx / div));
          }
          return;
        }
      }
    }

    // Handle Euclidean rhythm `atom(k,n)` or `atom(k,n,r)`
    const euclidMatch = /^(.*)\((\d+),(\d+)(?:,(-?\d+))?\)$/.exec(atom);
    if (euclidMatch && euclidMatch[1].length > 0) {
      const inner = euclidMatch[1];
      const k = Number(euclidMatch[2]);
      const n = Number(euclidMatch[3]);
      const rot = euclidMatch[4] ? Number(euclidMatch[4]) : 0;
      const mask = euclideanPattern(k, n, rot);
      const stepDur = winDur / mask.length;
      for (let i = 0; i < mask.length; i++) {
        if (mask[i]) {
          evalNode(inner, winStart + i * stepDur, stepDur, cycleIdx);
        }
      }
      return;
    }

    // Grouped sequence `[...]`
    if (atom.startsWith('[') && atom.endsWith(']')) {
      evalNode(atom.slice(1, -1), winStart, winDur, cycleIdx);
      return;
    }

    // Cycle alternation `<...>`
    if (atom.startsWith('<') && atom.endsWith('>')) {
      const alts = tokenizeSequence(atom.slice(1, -1));
      if (alts.length > 0) {
        evalNode(alts[cycleIdx % alts.length], winStart, winDur, cycleIdx);
      }
      return;
    }

    const parsed = parsePitchAtom(atom);
    if (!parsed) return;
    seqId += 1;
    events.push({
      id: `${idPrefix}-${seqId}`,
      kind: 'note',
      atMs: winStart,
      durMs: Math.max(30, winDur * 0.85),
      hz: parsed.hz,
      voice: parsed.voice ?? defaultVoice,
      velocity,
      label: atom,
    });
  };

  for (let c = 0; c < cycles; c++) {
    evalNode(pattern, startAtMs + c * cycleMs, cycleMs, c);
  }
  events.sort((a, b) => a.atMs - b.atMs);
  return events;
}

/**
 * Single-AudioContext Master Clock with strict `atMs` lookahead scheduling,
 * continuous glides & sonification, dynamic-Hz word anchors, output device latency
 * compensation, 2-4 ms bandpass click fallback, and 100% muted visual equivalence.
 */
export class AudioMasterClock {
  private _ctx: AudioContextLike | null = null;
  private readonly _ctxFactory: (() => AudioContextLike | null) | null;
  private _muted: boolean;
  private _outputDevice: OutputDeviceClass;
  private _overrideLatencyMs: number | null;
  private readonly _lookaheadMs: number;
  private readonly _schedulerIntervalMs: number;

  private _playing = false;
  private _startCtxTimeSec = 0;
  private _pausedOffsetMs = 0;
  private _timerId: ReturnType<typeof setInterval> | null = null;

  private readonly _queue: ScheduledAudioCue[] = [];
  private readonly _dispatchedIds = new Set<string>();
  private readonly _wordAnchors: WordAnchor[] = [];
  private readonly _firedAnchorIds = new Set<string>();
  private readonly _visualListeners = new Set<(p: VisualPulseDescriptor) => void>();
  private readonly _anchorListeners = new Set<(a: WordAnchor) => void>();

  // Continuous sonification voice nodes
  private _sonifyOsc: OscillatorNodeLike | null = null;
  private _sonifyFilter: BiquadFilterNodeLike | null = null;
  private _sonifyGain: GainNodeLike | null = null;
  private _sonifyActive = false;

  // Recorded AudioContext schedule log (useful for sample-accurate diagnostics & testing)
  private readonly _scheduledLog: Array<{
    id: string;
    kind: ScheduledAudioCue['kind'];
    atMs: number;
    audioStartTimeSec: number;
    audioStopTimeSec: number;
    hz: number;
    endHz?: number;
  }> = [];

  constructor(opts: AudioClockOptions = {}) {
    if (typeof opts.audioContext === 'function') {
      this._ctxFactory = opts.audioContext;
    } else if (opts.audioContext) {
      this._ctx = opts.audioContext;
      this._ctxFactory = null;
    } else {
      this._ctxFactory = () => {
        if (typeof window === 'undefined') return null;
        const Ctor =
          (window as unknown as { AudioContext?: new () => AudioContextLike; webkitAudioContext?: new () => AudioContextLike })
            .AudioContext ??
          (window as unknown as { webkitAudioContext?: new () => AudioContextLike }).webkitAudioContext;
        if (!Ctor) return null;
        try {
          return new Ctor();
        } catch {
          return null;
        }
      };
    }

    this._muted = Boolean(opts.muted);
    this._outputDevice = opts.outputDevice ?? 'BuiltIn';
    this._overrideLatencyMs =
      opts.overrideLatencyMs !== undefined && Number.isFinite(opts.overrideLatencyMs)
        ? Math.max(0, opts.overrideLatencyMs)
        : null;
    this._lookaheadMs = Math.max(20, opts.lookaheadMs ?? 120);
    this._schedulerIntervalMs = Math.max(10, opts.schedulerIntervalMs ?? 25);

    if (opts.onVisualPulse) this._visualListeners.add(opts.onVisualPulse);
    if (opts.onWordAnchor) this._anchorListeners.add(opts.onWordAnchor);
  }

  get muted(): boolean {
    return this._muted;
  }

  setMuted(muted: boolean): void {
    this._muted = Boolean(muted);
    if (this._muted) {
      this.stopSonify();
    }
  }

  get outputDevice(): OutputDeviceClass {
    return this._outputDevice;
  }

  setOutputDevice(device: OutputDeviceClass, overrideLatencyMs?: number | null): void {
    this._outputDevice = device;
    if (overrideLatencyMs !== undefined) {
      this._overrideLatencyMs =
        overrideLatencyMs !== null && Number.isFinite(overrideLatencyMs)
          ? Math.max(0, overrideLatencyMs)
          : null;
    }
  }

  /** Effective output audio latency compensation in milliseconds. */
  get outputLatencyMs(): number {
    return this._overrideLatencyMs ?? OUTPUT_DEVICE_LATENCY_MS[this._outputDevice];
  }

  /**
   * Visual/haptic lead compensation: when audio travels over AirPlay (~2000 ms) or
   * Bluetooth A2DP (~200 ms), visual cues wait for acoustic arrival by `outputLatencyMs`.
   */
  compensatedVisualTimeMs(audioTimelineMs: number): number {
    return audioTimelineMs + this.outputLatencyMs;
  }

  get playing(): boolean {
    return this._playing;
  }

  get scheduledLog(): ReadonlyArray<{
    id: string;
    kind: ScheduledAudioCue['kind'];
    atMs: number;
    audioStartTimeSec: number;
    audioStopTimeSec: number;
    hz: number;
    endHz?: number;
  }> {
    return this._scheduledLog;
  }

  get wordAnchors(): readonly WordAnchor[] {
    return this._wordAnchors;
  }

  /** Current master clock position in milliseconds. */
  nowMs(): number {
    if (!this._playing) return this._pausedOffsetMs;
    const ctx = this._ensureContext();
    if (!ctx) return this._pausedOffsetMs;
    const elapsedMs = Math.max(0, (ctx.currentTime - this._startCtxTimeSec) * 1000);
    return this._pausedOffsetMs + elapsedMs;
  }

  onVisualPulse(fn: (pulse: VisualPulseDescriptor) => void): () => void {
    this._visualListeners.add(fn);
    return () => {
      this._visualListeners.delete(fn);
    };
  }

  onWordAnchor(fn: (anchor: WordAnchor) => void): () => void {
    this._anchorListeners.add(fn);
    return () => {
      this._anchorListeners.delete(fn);
    };
  }

  /**
   * Schedules a single note at strict `atMs` (NEVER plays immediately if `atMs` is in the future!).
   */
  scheduleNote(cue: {
    id: string;
    atMs: number;
    durMs: number;
    hz: number;
    voice?: AudioVoiceKind;
    velocity?: number;
    label?: string;
  }): ScheduledAudioCue {
    const normalized: ScheduledAudioCue = {
      id: cue.id,
      kind: 'note',
      atMs: Math.max(0, cue.atMs),
      durMs: Math.max(10, cue.durMs),
      hz: clamp(cue.hz, 20, 16000),
      voice: cue.voice ?? 'sine',
      velocity: clamp(cue.velocity ?? 0.7, 0.05, 1),
      label: cue.label,
    };
    this._insertCue(normalized);
    return normalized;
  }

  /**
   * Schedules a continuous pitch glide (`rise` 220->660 Hz or `fall` 660->220 Hz, or custom range).
   */
  scheduleGlide(opts: {
    id: string;
    atMs: number;
    durMs: number;
    direction?: 'rise' | 'fall';
    startHz?: number;
    endHz?: number;
    curve?: 'exponential' | 'linear';
    velocity?: number;
    label?: string;
  }): ScheduledAudioCue {
    const dir = opts.direction ?? (opts.endHz !== undefined && opts.startHz !== undefined && opts.endHz < opts.startHz ? 'fall' : 'rise');
    const startHz = clamp(opts.startHz ?? (dir === 'rise' ? 220 : 660), 20, 16000);
    const endHz = clamp(opts.endHz ?? (dir === 'rise' ? 660 : 220), 20, 16000);
    const cue: ScheduledAudioCue = {
      id: opts.id,
      kind: 'glide',
      atMs: Math.max(0, opts.atMs),
      durMs: Math.max(20, opts.durMs),
      hz: startHz,
      endHz,
      curve: opts.curve ?? 'exponential',
      voice: 'glide',
      velocity: clamp(opts.velocity ?? 0.65, 0.05, 1),
      label: opts.label ?? `glide:${dir}`,
    };
    this._insertCue(cue);
    return cue;
  }

  /**
   * Compiles and schedules a Tidal mini-notation pattern strictly on the master clock.
   */
  scheduleTidal(
    pattern: string,
    opts?: {
      cycleMs?: number;
      cycles?: number;
      startAtMs?: number;
      defaultVoice?: AudioVoiceKind;
      velocity?: number;
      idPrefix?: string;
    },
  ): ScheduledAudioCue[] {
    const cues = compileTidalPattern(pattern, opts);
    for (const c of cues) {
      this._insertCue(c);
    }
    return cues;
  }

  /**
   * Registers word-anchored markers computed strictly via `byteOffset / (bytesPerFrame * sampleRate)`
   * supporting dynamic 22050 / 48000 / 16000 Hz PCM formats.
   */
  registerWordAnchors(
    markers: readonly RawWordMarker[],
    format: TtsAudioFormat,
  ): WordAnchor[] {
    this._wordAnchors.length = 0;
    this._firedAnchorIds.clear();

    let prevSec = -1e-6;
    for (let i = 0; i < markers.length; i++) {
      const m = markers[i];
      let startSec = byteOffsetToSecs(m.byteOffset, format.bytesPerFrame, format.sampleRate);
      // Enforce strict monotonicity for collapsed bunsetsu offsets (e.g. ja-JP).
      if (startSec <= prevSec) {
        startSec = prevSec + 0.001;
      }
      prevSec = startSec;
      const anchor: WordAnchor = {
        id: m.id ?? m.bookmarkName ?? `w${i}`,
        wordIndex: i,
        word: m.word,
        rawByteOffset: m.byteOffset,
        startSec,
        startMs: startSec * 1000,
        kind: m.kind ?? 'word',
      };
      this._wordAnchors.push(anchor);
    }
    return [...this._wordAnchors];
  }

  /**
   * Continuous pitch/timbre sonification of a live scalar parameter (e.g., slider/handle drag).
   * Always emits a visual pulse descriptor for 100% muted visual equivalence.
   */
  sonify(val: number, opts: SonifyOptions = {}): SonifyMapping {
    const mapped = mapSonifyValue(val, opts);
    const now = this.nowMs();
    const pulse: VisualPulseDescriptor = {
      id: opts.id ?? 'sonify',
      kind: 'sonify',
      atMs: now,
      durMs: 80,
      intensity: 0.35 + mapped.normalized * 0.65,
      normalizedPitch: mapped.normalized,
      direction: 'steady',
      label: `${Math.round(mapped.hz)}Hz`,
      muted: this._muted,
    };
    this._emitVisualPulse(pulse);

    if (this._muted) return mapped;

    const ctx = this._ensureContext();
    if (!ctx) return mapped;

    if (!this._sonifyActive) {
      const osc = ctx.createOscillator();
      const filter = ctx.createBiquadFilter();
      const gain = ctx.createGain();
      osc.type = mapped.timbre === 'bright' ? 'sawtooth' : mapped.timbre === 'triangle' ? 'triangle' : 'sine';
      filter.type = 'lowpass';
      filter.frequency.setValueAtTime(mapped.filterHz, ctx.currentTime);
      osc.frequency.setValueAtTime(mapped.hz, ctx.currentTime);
      gain.gain.setValueAtTime(0.0001, ctx.currentTime);
      gain.gain.linearRampToValueAtTime(0.14, ctx.currentTime + 0.02);
      osc.connect(filter);
      filter.connect(gain);
      gain.connect(ctx.destination);
      osc.start(ctx.currentTime);
      this._sonifyOsc = osc;
      this._sonifyFilter = filter;
      this._sonifyGain = gain;
      this._sonifyActive = true;
    } else if (this._sonifyOsc && this._sonifyFilter) {
      const t = ctx.currentTime;
      this._sonifyOsc.frequency.setValueAtTime(this._sonifyOsc.frequency.value || mapped.hz, t);
      this._sonifyOsc.frequency.exponentialRampToValueAtTime(Math.max(20, mapped.hz), t + 0.03);
      this._sonifyFilter.frequency.setValueAtTime(mapped.filterHz, t);
    }

    return mapped;
  }

  stopSonify(): void {
    if (!this._sonifyActive) return;
    const ctx = this._ctx;
    try {
      if (this._sonifyGain && ctx) {
        this._sonifyGain.gain.setValueAtTime(0.0001, ctx.currentTime);
      }
      this._sonifyOsc?.stop(ctx ? ctx.currentTime + 0.01 : 0);
    } catch {
      // Ignore already stopped oscillator.
    }
    this._sonifyOsc = null;
    this._sonifyFilter = null;
    this._sonifyGain = null;
    this._sonifyActive = false;
  }

  /**
   * Triggers semantic haptic feedback:
   * - Native macOS bridge when available
   * - Otherwise 2-4 ms bandpass-filtered click fallback (when unmuted)
   * - Always emits visual pulse descriptor (100% muted visual equivalence!).
   */
  triggerHaptic(
    feel: SemanticFeel,
    opts?: { id?: string; clickDurationMs?: number; label?: string },
  ): HapticTriggerResult {
    const clickDurationMs = clamp(
      opts?.clickDurationMs ?? (feel === 'heavy' ? 4 : feel === 'sticky' ? 3.5 : feel === 'detent' ? 3 : 2.2),
      2,
      4,
    );
    const freqMap: Readonly<Record<SemanticFeel, number>> = {
      heavy: 420,
      sticky: 760,
      detent: 1320,
      snap: 1850,
    };
    const visualPulse: VisualPulseDescriptor = {
      id: opts?.id ?? `haptic-${feel}`,
      kind: 'haptic',
      atMs: this.nowMs(),
      durMs: Math.round(clickDurationMs * 30),
      intensity: feel === 'heavy' ? 0.95 : feel === 'snap' ? 0.85 : 0.65,
      normalizedPitch: normalizePitch(freqMap[feel]),
      feel,
      label: opts?.label ?? feel,
      muted: this._muted,
    };
    this._emitVisualPulse(visualPulse);

    const nativeBridge =
      typeof window !== 'undefined'
        ? (window as unknown as { __didactumHaptic?: (kind: string) => boolean }).__didactumHaptic
        : undefined;
    if (typeof nativeBridge === 'function') {
      try {
        if (nativeBridge(feel)) {
          return { feel, channel: 'native', clickDurationMs, visualPulse };
        }
      } catch {
        // Fall through to bandpass click.
      }
    }

    if (this._muted) {
      return { feel, channel: 'visual', clickDurationMs, visualPulse };
    }

    const ctx = this._ensureContext();
    if (!ctx) {
      return { feel, channel: 'visual', clickDurationMs, visualPulse };
    }

    this._playBandpassClick(ctx, ctx.currentTime, clickDurationMs, freqMap[feel], feel === 'heavy' ? 0.25 : 0.18);
    return { feel, channel: 'audio', clickDurationMs, visualPulse };
  }

  /** Starts master clock playback and lookahead scheduling. */
  start(atMs?: number): void {
    if (atMs !== undefined && Number.isFinite(atMs)) {
      this._pausedOffsetMs = Math.max(0, atMs);
    }
    const ctx = this._ensureContext();
    ctx?.resume?.();
    this._startCtxTimeSec = ctx ? ctx.currentTime : 0;
    this._playing = true;
    this.tick();
    if (this._timerId === null) {
      this._timerId = setInterval(() => this.tick(), this._schedulerIntervalMs);
    }
  }

  pause(): void {
    if (!this._playing) return;
    this._pausedOffsetMs = this.nowMs();
    this._playing = false;
    this.stopSonify();
    if (this._timerId !== null) {
      clearInterval(this._timerId);
      this._timerId = null;
    }
  }

  seek(ms: number): void {
    const target = Math.max(0, Number.isFinite(ms) ? ms : 0);
    this._pausedOffsetMs = target;
    const ctx = this._ctx;
    if (ctx) {
      this._startCtxTimeSec = ctx.currentTime;
    }
    // Reset dispatched markers for cues at or after the seek point.
    for (const cue of this._queue) {
      if (cue.atMs >= target) {
        this._dispatchedIds.delete(cue.id);
      }
    }
    for (const anchor of this._wordAnchors) {
      if (anchor.startMs >= target) {
        this._firedAnchorIds.delete(anchor.id);
      }
    }
  }

  clearQueue(): void {
    this._queue.length = 0;
    this._dispatchedIds.clear();
  }

  /**
   * Runs one deterministic lookahead pass at `explicitNowMs` (or live `this.nowMs()`).
   * Schedules ONLY cues falling within `[now, now + lookaheadMs]` at exact `ctx.currentTime + offset`.
   */
  tick(explicitNowMs?: number): ScheduledAudioCue[] {
    const now = explicitNowMs !== undefined ? explicitNowMs : this.nowMs();
    const horizon = now + this._lookaheadMs;
    const dispatched: ScheduledAudioCue[] = [];
    const ctx = this._muted ? null : this._ensureContext();
    const baseCtxSec = ctx ? ctx.currentTime : 0;

    for (const cue of this._queue) {
      if (this._dispatchedIds.has(cue.id)) continue;
      if (cue.atMs > horizon) break;
      if (cue.atMs + cue.durMs < now - this._lookaheadMs) {
        // Past cue before current playhead: mark skipped.
        this._dispatchedIds.add(cue.id);
        continue;
      }

      this._dispatchedIds.add(cue.id);
      dispatched.push(cue);

      const deltaSec = Math.max(0, (cue.atMs - now) / 1000);
      const startSec = baseCtxSec + deltaSec;
      const stopSec = startSec + cue.durMs / 1000;

      // Always emit visual pulse descriptor (100% muted visual equivalence).
      const direction: VisualPulseDescriptor['direction'] =
        cue.kind === 'glide' && cue.endHz !== undefined
          ? cue.endHz >= cue.hz
            ? 'rise'
            : 'fall'
          : 'steady';
      this._emitVisualPulse({
        id: cue.id,
        kind: cue.kind === 'click' ? 'haptic' : cue.kind,
        atMs: this.compensatedVisualTimeMs(cue.atMs),
        durMs: cue.durMs,
        intensity: cue.velocity,
        normalizedPitch: normalizePitch(cue.hz),
        direction,
        feel: cue.feel,
        label: cue.label,
        muted: this._muted,
      });

      if (ctx && !this._muted) {
        this._renderAudioCue(ctx, cue, startSec, stopSec);
        this._scheduledLog.push({
          id: cue.id,
          kind: cue.kind,
          atMs: cue.atMs,
          audioStartTimeSec: startSec,
          audioStopTimeSec: stopSec,
          hz: cue.hz,
          endHz: cue.endHz,
        });
      }
    }

    // Fire latency-compensated word anchors as clock reaches acoustic arrival time.
    const visualNow = now - this.outputLatencyMs;
    for (const anchor of this._wordAnchors) {
      if (this._firedAnchorIds.has(anchor.id)) continue;
      if (anchor.startMs <= Math.max(now, visualNow) && anchor.startMs <= now) {
        // Account for output latency: fire when playhead reaches `anchor.startMs + outputLatencyMs`
        // (or immediately if latency is 0).
        if (now >= anchor.startMs + this.outputLatencyMs) {
          this._firedAnchorIds.add(anchor.id);
          for (const fn of this._anchorListeners) fn(anchor);
          this._emitVisualPulse({
            id: `word:${anchor.id}`,
            kind: 'word',
            atMs: anchor.startMs + this.outputLatencyMs,
            durMs: 120,
            intensity: 0.7,
            normalizedPitch: 0.5,
            label: anchor.word,
            muted: this._muted,
          });
        }
      }
    }

    return dispatched;
  }

  destroy(): void {
    this.pause();
    this.clearQueue();
    this._visualListeners.clear();
    this._anchorListeners.clear();
    this._ctx?.close?.();
  }

  private _ensureContext(): AudioContextLike | null {
    if (!this._ctx && this._ctxFactory) {
      this._ctx = this._ctxFactory();
    }
    return this._ctx;
  }

  private _insertCue(cue: ScheduledAudioCue): void {
    const idx = this._queue.findIndex((c) => c.atMs > cue.atMs);
    if (idx === -1) this._queue.push(cue);
    else this._queue.splice(idx, 0, cue);
  }

  private _renderAudioCue(
    ctx: AudioContextLike,
    cue: ScheduledAudioCue,
    startSec: number,
    stopSec: number,
  ): void {
    if (cue.kind === 'click') {
      const clickDur = clamp(cue.durMs, 2, 4);
      this._playBandpassClick(ctx, startSec, clickDur, cue.hz, cue.velocity * 0.25);
      return;
    }

    const osc = ctx.createOscillator();
    const gain = ctx.createGain();
    osc.type = cue.voice === 'pluck' || cue.voice === 'triangle' ? 'triangle' : 'sine';
    osc.frequency.setValueAtTime(Math.max(20, cue.hz), startSec);

    if (cue.kind === 'glide' && cue.endHz !== undefined) {
      const targetHz = Math.max(20, cue.endHz);
      if (cue.curve === 'linear') {
        osc.frequency.linearRampToValueAtTime(targetHz, stopSec);
      } else {
        osc.frequency.exponentialRampToValueAtTime(targetHz, stopSec);
      }
    }

    const peak = clamp(cue.velocity * 0.22, 0.01, 0.28);
    const attackSec = Math.min(0.015, (stopSec - startSec) * 0.25);
    gain.gain.setValueAtTime(0.0001, startSec);
    gain.gain.linearRampToValueAtTime(peak, startSec + attackSec);
    gain.gain.exponentialRampToValueAtTime(0.0001, Math.max(startSec + attackSec + 0.005, stopSec));

    osc.connect(gain);
    gain.connect(ctx.destination);
    osc.start(startSec);
    osc.stop(stopSec + 0.01);
  }

  private _playBandpassClick(
    ctx: AudioContextLike,
    startSec: number,
    durationMs: number,
    centerHz: number,
    peakGain: number,
  ): void {
    const clampedMs = clamp(durationMs, 2, 4);
    const durSec = clampedMs / 1000;
    const sampleRate = Math.max(8000, ctx.sampleRate || 48000);
    const frameCount = Math.max(16, Math.round(sampleRate * durSec));
    const buffer = ctx.createBuffer(1, frameCount, sampleRate);
    const data = buffer.getChannelData(0);
    // Deterministic damped impulse-burst (zero Math.random non-determinism).
    for (let i = 0; i < frameCount; i++) {
      const env = Math.exp((-5.0 * i) / frameCount);
      const wave = Math.sin((2 * Math.PI * i * 7) / frameCount);
      data[i] = env * wave;
    }

    const src = ctx.createBufferSource();
    src.buffer = buffer;

    const filter = ctx.createBiquadFilter();
    filter.type = 'bandpass';
    filter.frequency.setValueAtTime(clamp(centerHz, 200, 4000), startSec);
    filter.Q.setValueAtTime(3.2, startSec);

    const gain = ctx.createGain();
    gain.gain.setValueAtTime(clamp(peakGain, 0.02, 0.35), startSec);
    gain.gain.exponentialRampToValueAtTime(0.0001, startSec + durSec);

    src.connect(filter);
    filter.connect(gain);
    gain.connect(ctx.destination);
    src.start(startSec);
    src.stop(startSec + durSec + 0.002);
  }

  private _emitVisualPulse(pulse: VisualPulseDescriptor): void {
    for (const fn of this._visualListeners) fn(pulse);
  }
}
