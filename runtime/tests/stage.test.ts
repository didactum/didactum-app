import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  DidactumStage,
  HapticDispatcher,
  StageClock,
  applyDeltaToState,
  computeSceneHash,
  createEmptyState,
  mountStage,
  parseSayAnchors,
  replayStageState,
  serializeStageHtml,
  type StageContextEmit,
  type StageDelta,
} from '../src/stage.js';

function fakeMessagePort() {
  const sent: unknown[] = [];
  const listeners = new Set<(ev: MessageEvent) => void>();
  return {
    sent,
    onmessage: null as null | ((ev: { data: unknown }) => void),
    addEventListener(type: string, fn: (ev: MessageEvent) => void) {
      if (type === 'message') listeners.add(fn);
    },
    removeEventListener(type: string, fn: (ev: MessageEvent) => void) {
      if (type === 'message') listeners.delete(fn);
    },
    postMessage(msg: unknown) {
      sent.push(msg);
    },
    start() {},
    close() {},
    dispatch(data: unknown) {
      const ev = { data } as MessageEvent;
      this.onmessage?.(ev);
      for (const fn of listeners) fn(ev);
    },
  };
}

describe('<didactum-stage>', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    document.body.innerHTML = '';
    delete (window as unknown as Record<string, unknown>).__didactumHaptic;
    delete (window as unknown as Record<string, unknown>).Didactum;
  });

  afterEach(() => {
    document.body.innerHTML = '';
    vi.useRealTimers();
    vi.restoreAllMocks();
    delete (window as unknown as Record<string, unknown>).__didactumHaptic;
    delete (window as unknown as Record<string, unknown>).Didactum;
  });

  it('paints the first mark immediately after the first stage_ops chunk before stream close', () => {
    const port = fakeMessagePort();
    const host = document.createElement('div');
    document.body.append(host);
    const stage = mountStage(host, { port: port as unknown as MessagePort, muted: true });

    // Chunk 1 arrives while stream is still open (no beat/end yet).
    port.dispatch({
      type: 'didactum:stage_ops',
      delta: {
        stageId: 's1',
        seq: 1,
        ir: 1,
        frame: '',
        ops: [
          { op: 'scene', title: 'Seasons' },
          { op: 'put', id: 'sun', label: 'Sun', place: { at: 'local', x: 200, y: 500 } },
        ],
      } satisfies StageDelta,
    });

    const firstNode = stage.querySelector('g.ds-node[data-id="sun"]');
    expect(firstNode).not.toBeNull();
    expect(firstNode?.textContent).toBe('Sun');
    const firstTransform = firstNode?.getAttribute('transform');

    // Chunk 2 places one node beside an id that is not drawn yet, then draws it.
    port.dispatch({
      type: 'didactum:stage_ops',
      delta: {
        stageId: 's1',
        seq: 2,
        ir: 1,
        frame: '',
        ops: [{ op: 'put', id: 'moon', label: 'Moon', place: { at: 'rel', rel: 'right-of', of: 'earth' } }],
      } satisfies StageDelta,
    });
    const moonAtFirst = stage.querySelector('g.ds-node[data-id="moon"]')?.getAttribute('transform');
    port.dispatch({
      type: 'didactum:stage_ops',
      delta: {
        stageId: 's1',
        seq: 3,
        ir: 1,
        frame: '',
        ops: [
          { op: 'put', id: 'earth', label: 'Earth', place: { at: 'rel', rel: 'right-of', of: 'sun' } },
          { op: 'link', id: 'sun>earth', from: 'sun', to: 'earth', label: 'light' },
          { op: 'beat', n: 1 },
        ],
      } satisfies StageDelta,
    });

    // Append-stable: exact same DOM node reference for `sun`, pinned coords untouched.
    expect(stage.querySelector('g.ds-node[data-id="sun"]')).toBe(firstNode);
    expect(firstNode?.getAttribute('transform')).toBe(firstTransform);
    // Nothing already on screen jumps when the missing anchor turns up.
    expect(stage.querySelector('g.ds-node[data-id="moon"]')?.getAttribute('transform')).toBe(moonAtFirst);
    expect(stage.querySelector('g.ds-link[data-id="sun>earth"] text')?.textContent).toBe('light');

    // Does not clobber existing MessagePort `onmessage` handler.
    let hostSaw = 0;
    port.onmessage = () => hostSaw++;
    port.dispatch({ type: 'didactum:stage_context', context: { step: 1 } });
    expect(hostSaw).toBe(1);

    stage.destroy();
  });

  it('produces identical sceneHash for live streaming vs scrubbed/replayed state at every beat', () => {
    const deltas: StageDelta[] = [
      {
        stageId: 'eq',
        seq: 1,
        ir: 1,
        frame: '',
        ops: [
          { op: 'scene', title: 'Momentum' },
          { op: 'put', id: 'a', label: 'Cart A', place: { at: 'auto' } },
          { op: 'beat', n: 1 },
        ],
      },
      {
        stageId: 'eq',
        seq: 2,
        ir: 1,
        frame: '',
        ops: [
          { op: 'put', id: 'b', label: 'Cart B', place: { at: 'rel', rel: 'right-of', of: 'a' } },
          { op: 'link', id: 'a>b', from: 'a', to: 'b', label: 'hits' },
          { op: 'mark', target: 'b', mark: 'focus' },
          { op: 'beat', n: 2 },
        ],
      },
      {
        stageId: 'eq',
        seq: 3,
        ir: 1,
        frame: '',
        ops: [
          { op: 'text', id: 'note', text: 'p is conserved', place: { at: 'rel', rel: 'below', of: 'a' } },
          { op: 'beat', n: 3 },
        ],
      },
    ];

    const live = new DidactumStage({ muted: true });
    document.body.append(live);
    const liveHashes = new Map<number, string>();
    for (const d of deltas) {
      live.applyDelta(d);
      liveHashes.set(live.state.beat, live.liveSceneHash());
    }

    // Scrub through every beat and compare against live hashes AND fresh replay.
    for (const beat of [1, 2, 3, 2, 1, 3]) {
      const scrubbed = live.scrubToBeat(beat);
      const pureReplay = computeSceneHash(replayStageState(deltas, beat));
      expect(scrubbed).toBe(liveHashes.get(beat));
      expect(pureReplay).toBe(liveHashes.get(beat));
    }

    // Fresh offline-hydrated stage matches every beat hash.
    const replayEl = new DidactumStage({ muted: true });
    document.body.append(replayEl);
    for (const d of deltas) replayEl.applyDelta(d);
    for (const beat of [0, 1, 2, 3]) {
      expect(replayEl.sceneHash(beat)).toBe(live.sceneHash(beat));
    }

    live.destroy();
    replayEl.destroy();
  });

  it('supports word-anchored @anchor cues with deterministic char-proportion fallback and explicit timestamps', () => {
    const fallback = parseSayAnchors('Which is [zero]{z}?', 0);
    expect(fallback.cleanText).toBe('Which is zero?');
    expect(fallback.anchors).toHaveLength(1);
    expect(fallback.anchors[0].id).toBe('z');
    expect(fallback.anchors[0].charStart).toBe(9);
    // Deterministic char-proportion: 9 / 14 of durationMs
    expect(fallback.anchors[0].startMs).toBe(Math.round((9 / 14) * fallback.durationMs));

    const explicit = parseSayAnchors('Which is [zero]{z}?', 100, { z: { startMs: 420, endMs: 650 } });
    expect(explicit.anchors[0].startMs).toBe(520);
    expect(explicit.anchors[0].endMs).toBe(750);

    const clock = new StageClock();
    const stage = new DidactumStage({ clock, muted: true });
    document.body.append(stage);
    stage.applyDelta({
      stageId: 'cue',
      seq: 1,
      ir: 1,
      frame: '',
      ops: [
        { op: 'put', id: 'v', label: '0', place: { at: 'auto' } },
        { op: 'say', text: 'Which is [zero]{z}?', marks: { z: { startMs: 500, endMs: 700 } } },
        { op: 'mark', target: 'v', mark: 'focus', at: '@z' },
      ],
    });

    // Not fired before @z timestamp.
    clock.advance(400);
    expect(stage.querySelector('g.ds-node[data-id="v"]')?.classList.contains('ds-mark-focus')).toBe(false);
    // Fires right at @z timestamp.
    clock.advance(120);
    expect(stage.querySelector('g.ds-node[data-id="v"]')?.classList.contains('ds-mark-focus')).toBe(true);

    stage.destroy();
  });

  it('halts progression on beat wait:ID until resolved, then resumes and emits stage_context', () => {
    const emitted: StageContextEmit[] = [];
    const clock = new StageClock();
    const port = fakeMessagePort();
    const stage = new DidactumStage({
      clock,
      port: port as unknown as MessagePort,
      muted: true,
      onContext: (ctx) => emitted.push(ctx),
    });
    document.body.append(stage);

    stage.applyDelta({
      stageId: 'w',
      seq: 1,
      ir: 1,
      frame: '',
      ops: [
        { op: 'put', id: 'b', label: 'Ball', place: { at: 'auto' } },
        { op: 'say', text: 'Watch [now]{n}.', marks: { n: { startMs: 300, endMs: 500 } } },
        { op: 'mark', target: 'b', mark: 'highlight', at: '@n' },
        { op: 'beat', n: 1, wait: 'bet', prompt: 'Does it bounce higher?', options: ['Higher', 'Lower'] },
      ],
    });

    expect(stage.getAttribute('data-waiting')).toBe('bet');
    expect(clock.heldBy).toBe('bet');
    // No modal dialog used — clean inline wait bar only.
    expect(stage.querySelector('dialog, [role="dialog"]')).toBeNull();

    // Progression is frozen while wait:bet is unresolved.
    clock.advance(600);
    expect(clock.timeMs).toBe(0);
    expect(stage.querySelector('g.ds-node[data-id="b"]')?.classList.contains('ds-mark-highlight')).toBe(false);

    // Click option button to resolve hold.
    const lowerBtn = [...stage.querySelectorAll('.ds-wait button')].find((b) => b.textContent === 'Lower') as HTMLButtonElement;
    expect(lowerBtn).toBeDefined();
    lowerBtn.click();

    expect(stage.getAttribute('data-waiting')).toBeNull();
    expect(clock.heldBy).toBeNull();
    expect(emitted.some((e) => e.stage.includes('[STAGE]') && e.stage.includes('wait:bet=Lower'))).toBe(true);
    expect(
      port.sent.some(
        (m: any) => m?.type === 'didactum:stage_context' && String(m.context?.stage).includes('wait:bet=Lower'),
      ),
    ).toBe(true);

    // Clock resumes cleanly after hold release.
    clock.advance(350);
    expect(clock.timeMs).toBe(350);
    expect(stage.querySelector('g.ds-node[data-id="b"]')?.classList.contains('ds-mark-highlight')).toBe(true);

    stage.destroy();
  });

  it('keeps `mark ID lie` why text completely hidden from DOM until learner submits or reveals', () => {
    const secretWhy = 'SECRET_REASON_HEAT_FLOWS_HOT_TO_COLD';
    const emitted: StageContextEmit[] = [];
    const stage = new DidactumStage({ muted: true, onContext: (c) => emitted.push(c) });
    document.body.append(stage);

    stage.applyDelta({
      stageId: 'hunt',
      seq: 1,
      ir: 1,
      frame: '',
      ops: [
        { op: 'put', id: 'c1', label: 'Heat rises', place: { at: 'auto' } },
        { op: 'put', id: 'c2', label: 'Cold flows into tea', place: { at: 'auto' } },
        { op: 'mark', target: 'c2', mark: `lie why:"${secretWhy}"` },
      ],
    });

    // Zero leakage anywhere in serialized DOM, textContent, or aria attributes!
    expect(stage.innerHTML).not.toContain(secretWhy);
    expect(stage.textContent).not.toContain(secretWhy);
    expect(stage.innerHTML).not.toContain('is-lie');
    expect(stage.querySelector('g.ds-node[data-id="c2"]')?.getAttribute('data-marks')).toBeNull();
    expect(stage.querySelector('g.ds-node[data-id="c1"]')?.getAttribute('class')).toBe(
      stage.querySelector('g.ds-node[data-id="c2"]')?.getAttribute('class'),
    );

    // Miss does not leak why either.
    expect(stage.submitLieGuess('c1')).toBe('miss');
    expect(stage.innerHTML).not.toContain(secretWhy);
    expect(emitted[emitted.length - 1].stage).toBe('[STAGE] hunt miss=c1');

    // Correct guess reveals why via textContent.
    expect(stage.submitLieGuess('c2')).toBe('found');
    expect(stage.querySelector('.ds-hunt-note')?.textContent).toContain(secretWhy);
    expect(emitted[emitted.length - 1].stage).toBe('[STAGE] hunt found=c2');

    // Also test explicit Reveal button with `why` field on op.
    const stage2 = new DidactumStage({ muted: true, onContext: (c) => emitted.push(c) });
    document.body.append(stage2);
    stage2.applyDelta({
      stageId: 'hunt2',
      seq: 1,
      ir: 1,
      frame: '',
      ops: [
        { op: 'put', id: 'x', label: 'Claim X', place: { at: 'auto' } },
        { op: 'mark', target: 'x', mark: 'lie', why: 'HIDDEN_EXPLANATION_2' },
      ],
    });
    expect(stage2.innerHTML).not.toContain('HIDDEN_EXPLANATION_2');
    (stage2.querySelector('.ds-hunt button') as HTMLButtonElement).click();
    expect(stage2.querySelector('.ds-hunt-note')?.textContent).toContain('HIDDEN_EXPLANATION_2');

    stage.destroy();
    stage2.destroy();
  });

  it('rate-limits triple-fallback haptics and degrades cleanly on MacBook Neo (no Force Touch / AudioContext)', () => {
    let clockNow = 1000;
    const nativeCalls: string[] = [];
    (window as unknown as Record<string, unknown>).__didactumHaptic = (k: string) => nativeCalls.push(k);

    const haptics = new HapticDispatcher({ now: () => clockNow, minIntervalMs: 60, windowMax: 3 });
    const target = document.createElement('div');
    document.body.append(target);

    // 1. Native fires + visual settle fires.
    const r1 = haptics.trigger('snap', target);
    expect(r1).toMatchObject({ channel: 'native', nativeFired: true, audioFired: false, visualFired: true });
    expect(target.getAttribute('data-pulse')).toBe('snap');

    // Rate-limited inside 60ms cooldown.
    clockNow += 20;
    const throttled = haptics.trigger('thud', target);
    expect(throttled.channel).toBe('throttled');
    expect(nativeCalls).toEqual(['snap']);

    // Allowed after cooldown up to sliding window cap (3 per 1000ms).
    clockNow += 60;
    expect(haptics.trigger('heavy', target).channel).toBe('native');
    clockNow += 60;
    expect(haptics.trigger('sticky', target).channel).toBe('native');
    clockNow += 60;
    expect(haptics.trigger('tick', target).channel).toBe('throttled');

    // 2. MacBook Neo simulation: no Force Touch bridge, no AudioContext -> visual pseudo-haptic fallback.
    delete (window as unknown as Record<string, unknown>).__didactumHaptic;
    const savedAudio = (window as unknown as { AudioContext?: unknown }).AudioContext;
    delete (window as unknown as { AudioContext?: unknown }).AudioContext;
    try {
      clockNow += 1500;
      const neo = haptics.trigger('snap', target);
      expect(neo).toMatchObject({ channel: 'visual', nativeFired: false, audioFired: false, visualFired: true });
      expect(target.classList.contains('ds-pulse-snap')).toBe(true);
    } finally {
      if (savedAudio !== undefined) (window as unknown as { AudioContext?: unknown }).AudioContext = savedAudio;
    }

    // 3. Pointer gain curves for pseudo-haptics.
    expect(haptics.applyPointerGain(10, 'heavy')).toBeCloseTo(4.5);
    expect(haptics.applyPointerGain(10, 'sticky', true)).toBeCloseTo(2.5);
    expect(haptics.applyPointerGain(10, 'snap', false)).toBeCloseTo(11.5);

    // 4. Audio click fallback when AudioContext exists and Force Touch is absent.
    let started = 0;
    class FakeAudioContext {
      sampleRate = 44100;
      state = 'running';
      currentTime = 0;
      destination = {};
      createBuffer(_ch: number, len: number) {
        return { getChannelData: () => new Float32Array(len) };
      }
      createBufferSource() {
        return { buffer: null, connect() {}, start: () => void started++ };
      }
      createBiquadFilter() {
        return { type: '', frequency: { value: 0 }, Q: { value: 0 }, connect() {} };
      }
      createGain() {
        return { gain: { value: 0 }, connect() {} };
      }
      close() {
        return Promise.resolve();
      }
    }
    (window as unknown as { AudioContext?: unknown }).AudioContext = FakeAudioContext;
    clockNow += 1500;
    const audioFallback = haptics.trigger('tick', target);
    expect(audioFallback).toMatchObject({ channel: 'audio', nativeFired: false, audioFired: true, visualFired: true });
    expect(started).toBe(1);

    haptics.destroy();
  });

  it('guards against XSS across labels, captions, embeds, glyphs, and offline HTML serialization', () => {
    const xssTitle = '<script>window.__xss=1</script>';
    const xssLabel = '<img src=x onerror="window.__xss=2">';
    const xssSay = '</script><svg onload="window.__xss=3">';
    const stage = new DidactumStage({ muted: true });
    document.body.append(stage);

    const deltas: StageDelta[] = [
      {
        stageId: 'xss',
        seq: 1,
        ir: 1,
        frame: '',
        ops: [
          { op: 'scene', title: xssTitle },
          { op: 'glyph', name: 'bad', viewBox: [0, 0, 10, 10], d: 'M0 0"><script>alert(1)</script>' },
          { op: 'put', id: 'n1', label: xssLabel, place: { at: 'auto' } },
          { op: 'link', id: 'l1', from: 'n1', to: 'n1', label: xssLabel },
          { op: 'say', text: xssSay },
          { op: 'embed', id: 'badTag', tag: 'script' as any, json: { bad: true } },
          { op: 'future_op_v99', foo: 'bar' },
        ],
      },
    ];

    for (const d of deltas) stage.applyDelta(d);

    // Strictly literal text inside live DOM — zero injected <script>, <img>, or disallowed embed tags.
    expect(stage.querySelector('script')).toBeNull();
    expect(stage.querySelector('img')).toBeNull();
    expect(stage.querySelector('[onerror]')).toBeNull();
    expect(stage.querySelector('[onload]')).toBeNull();
    expect(stage.querySelector('.ds-title')?.textContent).toBe(xssTitle);
    expect(stage.querySelector('g.ds-node[data-id="n1"] text')?.textContent).toBe(xssLabel);
    expect(stage.querySelector('.ds-say')?.textContent).toBe(xssSay);
    expect(stage.querySelector('symbol')).toBeNull();

    // Offline self-contained HTML serialization escapes tags, scripts, and uses zero external CDNs.
    const html = serializeStageHtml({ title: xssTitle, deltas, source: 'put a "</script><!-- comment --><b>"' });
    expect(html).not.toContain('https://');
    expect(html).not.toContain('http://');
    expect(html).toContain('&lt;script&gt;window.__xss=1&lt;/script&gt;');
    expect(html).toContain('&lt;img src=x onerror=&quot;window.__xss=2&quot;&gt;');
    expect(html).toContain('\\u003c/script>');
    expect(html).not.toContain('<\\!--');
    // Parsing serialized HTML produces zero executable scripts, zero imgs, zero event handlers.
    const doc = new DOMParser().parseFromString(html, 'text/html');
    expect(doc.querySelector('img')).toBeNull();
    expect(doc.querySelector('[onerror], [onload]')).toBeNull();
    const scripts = [...doc.querySelectorAll('script')];
    expect(scripts.every((s) => s.type === 'application/json' || s.type === 'text/x-didactum-stage')).toBe(true);
    expect(doc.title).toBe(xssTitle);

    // Defect #5: embedded JSON with `<!--` and `</script>` round-trips cleanly via JSON.parse.
    const commentDeltas: StageDelta[] = [
      {
        stageId: 'comments',
        seq: 1,
        ir: 1,
        frame: '',
        ops: [
          { op: 'text', id: 't', text: 'HTML comments start with <!-- and close </script>', place: { at: 'auto' } },
        ],
      },
    ];
    const commentHtml = serializeStageHtml({ title: 'Comments', deltas: commentDeltas });
    const commentDoc = new DOMParser().parseFromString(commentHtml, 'text/html');
    const jsonScript = commentDoc.querySelector('script[type="application/json"]')?.textContent ?? '';
    expect(jsonScript).not.toContain('<!--');
    expect(jsonScript).not.toContain('</');
    expect(jsonScript).not.toContain('<\\!--');
    const parsed = JSON.parse(jsonScript) as StageDelta[];
    expect(parsed).toEqual(commentDeltas);

    stage.destroy();
  });

  it('handles crates/stage wire JSON for gate boundaries, mark reveal, and detent handles', () => {
    // Exact JSON delta shapes serialized by `crates/stage::Session` (zero wire drift!).
    const rustGateDeltas: StageDelta[] = JSON.parse(
      JSON.stringify([
        {
          stageId: 'rust-wire',
          seq: 1,
          ir: 1,
          frame: '',
          ops: [
            { op: 'put', id: 'a', label: 'A', glyph: '', place: { at: 'auto' } },
            { op: 'beat', n: 1 },
          ],
        },
        {
          stageId: 'rust-wire',
          seq: 2,
          ir: 1,
          frame: '',
          ops: [
            { op: 'put', id: 'b', label: 'B', glyph: '', place: { at: 'auto' } },
            { op: 'handle', id: 'bob', param: 'bob', min: 0, max: 1, value: 0.5, label: 'Bob', feel: 'detent' },
            { op: 'gate', n: 2, wait: 'bob' },
          ],
        },
        {
          stageId: 'rust-wire',
          seq: 3,
          ir: 1,
          frame: '',
          ops: [
            { op: 'put', id: 'c', label: 'C', glyph: '', place: { at: 'auto' } },
            { op: 'beat', n: 3 },
          ],
        },
      ]),
    );

    // 1. Live `applyDeltaToState` must honor `gate` (kills deleting `case 'gate':`).
    const live = createEmptyState();
    applyDeltaToState(live, rustGateDeltas[0]);
    expect(live.beat).toBe(1);
    expect(live.waits.size).toBe(0);
    applyDeltaToState(live, rustGateDeltas[1]);
    expect(live.beat).toBe(2);
    expect(live.waits.get('bob')).toMatchObject({ id: 'bob', beat: 2, resolved: false });
    expect(live.handles.get('bob')?.feel).toBe('detent');

    // 2. Scrubbing/replaying treats `gate` as a real beat boundary.
    const atBeat1 = replayStageState(rustGateDeltas, 1);
    const atBeat2 = replayStageState(rustGateDeltas, 2);
    const atBeat3 = replayStageState(rustGateDeltas, 3);
    expect([...atBeat1.nodes.keys()]).toEqual(['a']);
    expect(atBeat1.waits.size).toBe(0);
    expect([...atBeat2.nodes.keys()].sort()).toEqual(['a', 'b']);
    expect(atBeat2.waits.has('bob')).toBe(true);
    expect(atBeat2.beat).toBe(2);
    expect(computeSceneHash(atBeat1)).not.toBe(computeSceneHash(atBeat2));
    expect([...atBeat3.nodes.keys()].sort()).toEqual(['a', 'b', 'c']);
    expect(atBeat3.beat).toBe(3);

    // 3. `mark ID reveal` (as emitted by `board.rs`) flips `lie.revealed = true` and lifts the hunt bar.
    const stage = new DidactumStage({ muted: true });
    document.body.append(stage);
    const lieDeltas: StageDelta[] = [
      {
        stageId: 'rust-lie',
        seq: 1,
        ir: 1,
        frame: '',
        ops: [
          { op: 'text', id: 's1', text: 'a = b', place: { at: 'auto' } },
          { op: 'text', id: 's2', text: '2 = 1', place: { at: 'auto' } },
          { op: 'mark', target: 's2', mark: 'lie', why: 'Divided by zero.', hidden: true },
          { op: 'gate', n: 1, wait: 'lie' },
        ],
      },
      {
        stageId: 'rust-lie',
        seq: 2,
        ir: 1,
        frame: '',
        ops: [{ op: 'mark', target: 's2', mark: 'reveal' }],
      },
    ];
    stage.applyDelta(lieDeltas[0]);
    expect(stage.state.lies.get('s2')?.revealed).toBe(false);
    expect(stage.querySelector('.ds-hunt-prompt')?.textContent).toContain('Spot the lie');
    expect(stage.textContent).not.toContain('Divided by zero.');

    // Post-gate `mark s2 reveal` stays buffered while `wait:lie` is unresolved (Defect C).
    stage.applyDelta(lieDeltas[1]);
    expect(stage.state.lies.get('s2')?.revealed).toBe(false);
    expect(stage.textContent).not.toContain('Divided by zero.');

    // Releasing the gate flushes `mark s2 reveal`, sets `revealed = true`, and lifts the hunt bar.
    expect(stage.resolveWait('lie', 'continue')).toBe(true);
    expect(stage.state.lies.get('s2')?.revealed).toBe(true);
    expect(stage.querySelector('.ds-hunt-prompt')).toBeNull();
    expect(stage.querySelector('.ds-hunt-note')?.textContent).toContain('Divided by zero.');
    expect(stage.querySelector('g.ds-node[data-id="s2"]')?.classList.contains('is-lie-revealed')).toBe(true);

    // 4. `detent` haptic kind uses exact 880 Hz audio click frequency (kills Mutant #13).
    const recordedFreqs: number[] = [];
    class DetentAudioContext {
      sampleRate = 44100;
      state = 'running';
      destination = {};
      createBuffer(_c: number, len: number) {
        return { getChannelData: () => new Float32Array(len) };
      }
      createBufferSource() {
        return { buffer: null, connect() {}, start() {} };
      }
      createBiquadFilter() {
        const freq = {
          _v: 0,
          set value(v: number) {
            this._v = v;
            recordedFreqs.push(v);
          },
          get value() {
            return this._v;
          },
        };
        return { type: '', frequency: freq, Q: { value: 0 }, connect() {} };
      }
      createGain() {
        return { gain: { value: 0 }, connect() {} };
      }
      close() {
        return Promise.resolve();
      }
    }
    const prevAudioCtx = (window as unknown as { AudioContext?: unknown }).AudioContext;
    (window as unknown as { AudioContext?: unknown }).AudioContext = DetentAudioContext;
    const haptics = new HapticDispatcher({ now: () => 5000 });
    const target = document.createElement('div');
    document.body.append(target);
    const detentRes = haptics.trigger('detent', target);
    expect(detentRes.kind).toBe('detent');
    expect(detentRes.audioFired).toBe(true);
    expect(detentRes.visualFired).toBe(true);
    expect(recordedFreqs).toEqual([880]);
    expect(haptics.applyPointerGain(10, 'detent', true)).toBeCloseTo(3.0);

    haptics.destroy();
    (window as unknown as { AudioContext?: unknown }).AudioContext = prevAudioCtx;
    stage.destroy();
  });

  it('buffers post-gate ops for real crates/stage prompt examples 1 & 2 until bet handle move or lie find', () => {
    // Prompt Example 1 (exact wire shape produced by `crates/stage::Session`):
    const ex1Deltas: StageDelta[] = [
      {
        stageId: 'ex1',
        seq: 1,
        ir: 1,
        frame: '',
        ops: [{ op: 'scene', title: 'Where sine climbs fastest' }],
      },
      {
        stageId: 'ex1',
        seq: 2,
        ir: 1,
        frame: 'wave',
        ops: [
          { op: 'frame', form: 'shader.wave', layout: 'flow' },
          { op: 'field', id: 'wave.field', expr: 'sin(k*x)', params: [['k', 1]] },
        ],
      },
      {
        stageId: 'ex1',
        seq: 3,
        ir: 1,
        frame: '',
        ops: [
          { op: 'handle', id: 'bet', param: 'bet', min: 0, max: 6.28, value: 1.57, label: 'your bet' },
          { op: 'say', text: 'Drag the handle to where the curve climbs fastest.' },
          { op: 'gate', n: 1, wait: 'bet' },
          { op: 'note', id: 'sfx9', atMs: 0, durMs: 350, hz: 660, voice: 'rise' },
          {
            op: 'say',
            text: 'Higher slope, faster climb. It peaks here.',
            anchors: { p: { word: 'here', start: 36, end: 40 } },
          },
          { op: 'mark', target: 'bet', mark: 'spotlight', at: 'p' },
          { op: 'handle', id: 'bet', param: 'bet', min: 0, max: 6.28, value: 0, label: 'your bet', feel: 'snap' },
          { op: 'beat', n: 2 },
          { op: 'text', id: 'rule', text: '$\\frac{d}{dx}\\sin x = \\cos x$', place: { at: 'rel', rel: 'below', of: 'bet' } },
          { op: 'say', text: 'At the top, where most people point, it is not climbing at all.' },
        ],
      },
    ];

    const stage1 = new DidactumStage({ muted: true });
    document.body.append(stage1);
    for (const d of ex1Deltas) stage1.applyDelta(d);

    // Before moving `bet`: gate holds! `rule`, closing caption, and post-gate `set bet` must NOT leak.
    expect(stage1.getAttribute('data-waiting')).toBe('bet');
    expect(stage1.querySelector('g.ds-node[data-id="rule"]')).toBeNull();
    expect(stage1.querySelector('.ds-say')?.textContent).toBe('Drag the handle to where the curve climbs fastest.');
    expect(stage1.state.handles.get('bet')).toMatchObject({ min: 0, max: 6.28, value: 1.57 });
    expect(stage1.state.handles.get('bet')?.feel).toBeUndefined();

    // Moving handle `bet` resolves `wait:bet` and flushes post-gate `rule`, caption, and `set bet`.
    stage1.setHandleValue('bet', 0.25);
    expect(stage1.getAttribute('data-waiting')).toBeNull();
    // One beat at a time: the first lands at once, the next after its sentence has been read.
    expect(stage1.querySelector('.ds-say')?.textContent).toContain('Higher slope');
    expect(stage1.querySelector('g.ds-node[data-id="rule"]')).toBeNull();
    vi.advanceTimersByTime(60_000);
    expect(stage1.querySelector('g.ds-node[data-id="rule"]')).not.toBeNull();
    expect(stage1.querySelector('.ds-say')?.textContent).toBe(
      'At the top, where most people point, it is not climbing at all.',
    );
    expect(stage1.state.handles.get('bet')).toMatchObject({ min: 0, max: 6.28, value: 0, feel: 'snap' });
    stage1.destroy();

    // Prompt Example 2 (exact wire shape produced by `crates/stage::Session`):
    const ex2Deltas: StageDelta[] = [
      {
        stageId: 'ex2',
        seq: 1,
        ir: 1,
        frame: '',
        ops: [
          { op: 'scene', title: 'A proof that 2 = 1' },
          { op: 'text', id: 's4', text: '$(a+b)(a-b) = b(a-b)$', place: { at: 'auto' } },
          { op: 'text', id: 's5', text: '$a + b = b$', place: { at: 'rel', rel: 'below', of: 's4' } },
          { op: 'mark', target: 's5', mark: 'lie', why: 'Reached by dividing by a - b, which is 0.', hidden: true },
          { op: 'say', text: 'Six steps. Each looks legal. One is not. Tap it.' },
          { op: 'gate', n: 1, wait: 'lie' },
        ],
      },
      {
        stageId: 'ex2',
        seq: 2,
        ir: 1,
        frame: '',
        ops: [
          { op: 'say', text: 'Step five divides both sides by a minus b. Which is zero.' },
          { op: 'text', id: 's4', text: '$(a+b)\\cdot 0 = b\\cdot 0$', place: { at: 'auto' } },
          { op: 'mark', target: 's5', mark: 'reveal' },
          { op: 'beat', n: 2 },
          { op: 'say', text: 'That is what one missing rule costs.' },
        ],
      },
    ];

    const stage2 = new DidactumStage({ muted: true });
    document.body.append(stage2);
    for (const d of ex2Deltas) stage2.applyDelta(d);

    // Before finding the lie: `s4` is NOT rewritten, closing caption is NOT shown, `why` is hidden.
    expect(stage2.getAttribute('data-waiting')).toBe('lie');
    expect(stage2.querySelector('g.ds-node[data-id="s4"] text')?.textContent).toBe('(a+b)(a-b) = b(a-b)');
    expect(stage2.querySelector('.ds-say')?.textContent).toBe('Six steps. Each looks legal. One is not. Tap it.');
    expect(stage2.textContent).not.toContain('Reached by dividing by a - b');

    // Finding lie `s5` resolves `wait:lie` and flushes post-gate rewrite + closing caption.
    expect(stage2.submitLieGuess('s5')).toBe('found');
    expect(stage2.getAttribute('data-waiting')).toBeNull();
    vi.advanceTimersByTime(60_000);
    expect(stage2.querySelector('g.ds-node[data-id="s4"] text')?.textContent).toBe('(a+b)· 0 = b· 0');
    expect(stage2.querySelector('.ds-say')?.textContent).toBe('That is what one missing rule costs.');
    expect(stage2.querySelector('.ds-hunt-note')?.textContent).toContain('Reached by dividing by a - b');
    stage2.destroy();
  });

  it('never leaks buffered post-gate ops or captions when scrubbing to 0 and back to max while pending (Defect K)', () => {
    // Case 1: Stage ending with beat wait:bet, write rule, say (no later beat).
    const sBet = new DidactumStage({ muted: true });
    document.body.append(sBet);
    sBet.applyDelta({
      stageId: 'k-bet',
      seq: 1,
      ir: 1,
      frame: '',
      ops: [
        { op: 'handle', id: 'bet', param: 'bet', min: 0, max: 6.28, value: 1.57, label: 'bet' },
        { op: 'say', text: 'Place your bet first.' },
        { op: 'gate', n: 1, wait: 'bet' },
        { op: 'text', id: 'rule', text: 'ANSWER-42', place: { at: 'auto' } },
        { op: 'say', text: 'The answer is 42.' },
      ],
    });
    expect(sBet.getAttribute('data-waiting')).toBe('bet');
    sBet.scrubToBeat(0);
    sBet.scrubToBeat(sBet.state.maxBeat);
    expect(sBet.getAttribute('data-waiting')).toBe('bet');
    expect(sBet.querySelector('g.ds-node[data-id="rule"]')).toBeNull();
    expect(sBet.textContent).not.toContain('ANSWER-42');
    expect(sBet.querySelector('.ds-say')?.textContent).toBe('Place your bet first.');
    sBet.destroy();

    // Case 2: Unknown-id wait: with buffered trailing ops (separate delta).
    const sUnknown = new DidactumStage({ muted: true });
    document.body.append(sUnknown);
    sUnknown.applyDelta({
      stageId: 'k-unk',
      seq: 1,
      ir: 1,
      frame: '',
      ops: [
        { op: 'put', id: 'p1', label: 'Question', place: { at: 'auto' } },
        { op: 'say', text: 'Think first.' },
        { op: 'beat', n: 1, wait: 'unknown_id' },
      ],
    });
    sUnknown.applyDelta({
      stageId: 'k-unk',
      seq: 2,
      ir: 1,
      frame: '',
      ops: [
        { op: 'text', id: 'rule', text: 'ANSWER-42', place: { at: 'auto' } },
        { op: 'say', text: 'The answer is 42.' },
      ],
    });
    expect(sUnknown.getAttribute('data-waiting')).toBe('unknown_id');
    sUnknown.scrubToBeat(0);
    sUnknown.scrubToBeat(sUnknown.state.maxBeat);
    expect(sUnknown.getAttribute('data-waiting')).toBe('unknown_id');
    expect(sUnknown.querySelector('g.ds-node[data-id="rule"]')).toBeNull();
    expect(sUnknown.textContent).not.toContain('ANSWER-42');
    expect(sUnknown.querySelector('.ds-say')?.textContent).toBe('Think first.');
    sUnknown.destroy();

    // Case 3: Lie-by-id wait:s5 with buffered reveal & answer caption.
    const sLie = new DidactumStage({ muted: true });
    document.body.append(sLie);
    sLie.applyDelta({
      stageId: 'k-lie',
      seq: 1,
      ir: 1,
      frame: '',
      ops: [
        { op: 'text', id: 's5', text: '2 = 1', place: { at: 'auto' } },
        { op: 'mark', target: 's5', mark: 'lie', why: 'SECRET-DIV-ZERO', hidden: true },
        { op: 'say', text: 'Tap the bad step.' },
        { op: 'gate', n: 1, wait: 's5' },
        { op: 'mark', target: 's5', mark: 'reveal' },
        { op: 'text', id: 'rule', text: 'ANSWER-42', place: { at: 'auto' } },
        { op: 'say', text: 'The answer is 42.' },
      ],
    });
    expect(sLie.getAttribute('data-waiting')).toBe('s5');
    sLie.scrubToBeat(0);
    sLie.scrubToBeat(sLie.state.maxBeat);
    expect(sLie.getAttribute('data-waiting')).toBe('s5');
    expect(sLie.querySelector('g.ds-node[data-id="rule"]')).toBeNull();
    expect(sLie.textContent).not.toContain('ANSWER-42');
    expect(sLie.textContent).not.toContain('SECRET-DIV-ZERO');
    expect(sLie.querySelector('.ds-say')?.textContent).toBe('Tap the bad step.');
    sLie.destroy();
  });

  it('resolves handle wait on change (release) rather than input drag and snaps slider DOM on post-gate set (Defect L)', () => {
    const emitted: StageContextEmit[] = [];
    const stage = new DidactumStage({ muted: true, onContext: (c) => emitted.push(c) });
    document.body.append(stage);

    stage.applyDelta({
      stageId: 'ex1-drag',
      seq: 1,
      ir: 1,
      frame: '',
      ops: [
        { op: 'scene', title: 'Where sine climbs fastest' },
        { op: 'handle', id: 'bet', param: 'bet', min: 0, max: 6.28, value: 1.57, label: 'your bet' },
        { op: 'say', text: 'Drag the handle to where the curve climbs fastest.' },
        { op: 'gate', n: 1, wait: 'bet' },
        { op: 'say', text: 'Higher slope, faster climb. It peaks here.' },
        { op: 'handle', id: 'bet', param: 'bet', min: 0, max: 6.28, value: 0, label: 'your bet', feel: 'snap' },
        { op: 'beat', n: 2 },
        { op: 'text', id: 'rule', text: 'cos x', place: { at: 'auto' } },
        { op: 'say', text: 'At the top, where most people point, it is not climbing at all.' },
      ],
    });

    const slider = stage.querySelector('.ds-handle[data-id="bet"] input[type="range"]') as HTMLInputElement;
    const readout = stage.querySelector('.ds-handle[data-id="bet"] .ds-handle-val') as HTMLElement;
    expect(slider).not.toBeNull();

    // Dragging emits `input` events — updates live value smoothly, must NOT resolve wait or flush reveal.
    for (const v of ['1.63', '3.1', '4.71']) {
      slider.value = v;
      slider.dispatchEvent(new Event('input', { bubbles: true }));
      expect(stage.getAttribute('data-waiting')).toBe('bet');
      expect(stage.state.handles.get('bet')?.value).toBeCloseTo(Number(v), 2);
      expect(readout.textContent).toBe(String(Number(v)));
      expect(emitted.some((e) => e.stage.includes('wait:bet='))).toBe(false);
      expect(stage.querySelector('g.ds-node[data-id="rule"]')).toBeNull();
      expect(stage.querySelector('.ds-say')?.textContent).toBe('Drag the handle to where the curve climbs fastest.');
    }

    // Arrow keys move the value and fire `change` too; only Enter or Lock in answers from the keyboard.
    slider.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
    slider.dispatchEvent(new Event('change', { bubbles: true }));
    expect(stage.getAttribute('data-waiting')).toBe('bet');

    // Releasing a drag resolves wait:bet=4.71 once, reveals beat by beat, and snaps slider DOM to 0.
    slider.dispatchEvent(new Event('pointerdown', { bubbles: true }));
    slider.dispatchEvent(new Event('change', { bubbles: true }));
    const waitEmits = emitted.filter((e) => e.stage.includes('wait:bet='));
    expect(waitEmits).toHaveLength(1);
    expect(waitEmits[0].stage).toContain('wait:bet=4.71');
    expect(stage.getAttribute('data-waiting')).toBeNull();
    vi.advanceTimersByTime(60_000);
    expect(stage.querySelector('g.ds-node[data-id="rule"]')?.textContent).toBe('cos x');
    expect(stage.querySelector('.ds-say')?.textContent).toBe(
      'At the top, where most people point, it is not climbing at all.',
    );
    expect(stage.state.handles.get('bet')?.value).toBe(0);
    expect(slider.value).toBe('0');
    expect(readout.textContent).toBe('0');

    // Subsequent change does not re-emit wait:bet=.
    slider.value = '1.2';
    slider.dispatchEvent(new Event('change', { bubbles: true }));
    expect(emitted.filter((e) => e.stage.includes('wait:bet='))).toHaveLength(1);
    stage.destroy();
  });

  it('locks a bet with a number, then shows every held sentence in order and reports the reveal', () => {
    const emitted: string[] = [];
    const stage = new DidactumStage({ muted: true, onContext: (c) => emitted.push(c.stage) });
    document.body.append(stage);
    stage.applyDelta({
      stageId: 'lock',
      seq: 1,
      ir: 1,
      frame: '',
      ops: [
        { op: 'handle', id: 'g', param: 'g', label: 'Bet', min: -1, max: 1, value: 0 },
        { op: 'say', text: 'Place your bet.' },
        { op: 'gate', n: 1, wait: 'g' },
        { op: 'say', text: 'First.' },
        { op: 'beat', n: 2 },
        { op: 'say', text: 'Second.' },
        { op: 'beat', n: 3 },
        { op: 'say', text: 'Third.' },
      ],
    });
    const heard = () => [...stage.querySelectorAll('.ds-said p, .ds-say')].map((el) => el.textContent);
    expect(stage.textContent).not.toContain('First.');
    stage.querySelector<HTMLButtonElement>('.ds-handle-lock')!.click();
    expect(emitted).toContain('[STAGE] beat=1 wait:g=0');
    expect(stage.querySelector('.ds-handle-lock')).toBeNull();
    expect(heard()).toEqual(['Place your bet.', 'First.']);
    vi.advanceTimersByTime(1200);
    expect(heard()).toEqual(['Place your bet.', 'First.', 'Second.']);
    expect(emitted).not.toContain('[STAGE] reveal=done');
    vi.advanceTimersByTime(1500);
    expect(heard()).toEqual(['Place your bet.', 'First.', 'Second.', 'Third.']);
    expect(emitted.at(-1)).toBe('[STAGE] reveal=done');
    stage.destroy();
  });

  it('stops draining buffered ops at a second beat wait:y gate until y resolves (C second gate guard)', () => {
    const stage = new DidactumStage({ muted: true });
    document.body.append(stage);

    stage.applyDelta({
      stageId: 'two-gates',
      seq: 1,
      ir: 1,
      frame: '',
      ops: [
        { op: 'put', id: 'p0', label: 'Start', place: { at: 'auto' } },
        { op: 'gate', n: 1, wait: 'x' },
      ],
    });
    stage.applyDelta({
      stageId: 'two-gates',
      seq: 2,
      ir: 1,
      frame: '',
      ops: [
        { op: 'text', id: 'afterX', text: 'First reveal', place: { at: 'auto' } },
        { op: 'gate', n: 2, wait: 'y' },
      ],
    });
    stage.applyDelta({
      stageId: 'two-gates',
      seq: 3,
      ir: 1,
      frame: '',
      ops: [
        { op: 'text', id: 'afterY', text: 'Second reveal', place: { at: 'auto' } },
        { op: 'say', text: 'Both gates done.' },
      ],
    });

    expect(stage.getAttribute('data-waiting')).toBe('x');
    expect(stage.querySelector('g.ds-node[data-id="afterX"]')).toBeNull();
    expect(stage.querySelector('g.ds-node[data-id="afterY"]')).toBeNull();

    // Resolving first gate `x` flushes `afterX` and MUST stop at second gate `y`.
    expect(stage.resolveWait('x', 'go')).toBe(true);
    expect(stage.getAttribute('data-waiting')).toBe('y');
    expect(stage.querySelector('g.ds-node[data-id="afterX"]')?.textContent).toBe('First reveal');
    expect(stage.querySelector('g.ds-node[data-id="afterY"]')).toBeNull();
    expect(stage.textContent).not.toContain('Second reveal');
    expect(stage.textContent).not.toContain('Both gates done.');

    // Scrubbing while `y` is pending must also keep `afterY` hidden.
    stage.scrubToBeat(0);
    stage.scrubToBeat(stage.state.maxBeat);
    expect(stage.getAttribute('data-waiting')).toBe('y');
    expect(stage.querySelector('g.ds-node[data-id="afterY"]')).toBeNull();

    // Resolving `y` flushes the remaining post-y ops.
    expect(stage.resolveWait('y', 'go')).toBe(true);
    expect(stage.getAttribute('data-waiting')).toBeNull();
    expect(stage.querySelector('g.ds-node[data-id="afterY"]')?.textContent).toBe('Second reveal');
    expect(stage.querySelector('.ds-say')?.textContent).toBe('Both gates done.');
    stage.destroy();
  });

  it('hydrates embedded JSON script even when appended after connectedCallback (sync <head> script parser order)', async () => {
    const stage = document.createElement('didactum-stage') as DidactumStage;
    stage.setAttribute('data-ir', '1');
    // Mount FIRST (before child <script> exists — reproduces <script src="stage.js"> in <head>!).
    document.body.append(stage);
    expect(stage.querySelectorAll('g.ds-node')).toHaveLength(0);

    const script = document.createElement('script');
    script.type = 'application/json';
    script.textContent = JSON.stringify([
      { stageId: 's-late', seq: 1, ir: 1, frame: '', ops: [{ op: 'scene', title: 'Band to car radio' }] },
      { stageId: 's-late', seq: 2, ir: 1, frame: '', ops: [{ op: 'put', id: 'band', label: 'Musician', place: { at: 'auto' } }] },
      { stageId: 's-late', seq: 3, ir: 1, frame: '', ops: [{ op: 'put', id: 'mic', label: 'Microphone', place: { at: 'rel', rel: 'right-of', of: 'band' } }, { op: 'beat', n: 1 }] },
    ]);
    stage.append(script);

    // Flush microtasks (MutationObserver + queueMicrotask) without relying on real timers under vi.useFakeTimers().
    await Promise.resolve();
    await Promise.resolve();

    expect(stage.querySelectorAll('g.ds-node')).toHaveLength(2);
    expect(stage.querySelector('.ds-beat')?.textContent).toBe('1/1');
    expect(stage.querySelector('.ds-beat')?.hasAttribute('hidden')).toBe(true);
    expect(stage.querySelector('.ds-scrub')?.hasAttribute('hidden')).toBe(true);
    expect(stage.querySelector('[aria-label="Play or pause"]')?.hasAttribute('hidden')).toBe(true);
    expect(stage.querySelector('.ds-bar')?.hasAttribute('hidden')).toBe(true);
    expect(stage.querySelector('.ds-status')?.hasAttribute('hidden')).toBe(true);
    expect(stage.querySelector('.ds-wait')?.hasAttribute('hidden')).toBe(true);
    expect(stage.querySelector('.ds-hunt')?.hasAttribute('hidden')).toBe(true);
    stage.destroy();
  });

  it('hides fake Play/1-of-1 scrubber and silent waveform/sound chrome, and plays/pauses beats & kinetic/stack honestly', () => {
    // 1. Silent 1-beat stage hides entire control bar, Play button, scrubber, Sound button, and waveform strip.
    const single = new DidactumStage({ muted: false });
    document.body.append(single);
    single.applyDelta({
      stageId: 'single-beat',
      seq: 1,
      ir: 1,
      frame: '',
      ops: [
        { op: 'put', id: 'a', label: 'Node A', place: { at: 'auto' } },
        { op: 'beat', n: 1 },
      ],
    });
    expect(single.querySelector('.ds-bar')?.hasAttribute('hidden')).toBe(true);
    expect(single.querySelector('[aria-label="Play or pause"]')?.hasAttribute('hidden')).toBe(true);
    expect(single.querySelector('.ds-scrub')?.hasAttribute('hidden')).toBe(true);
    expect(single.querySelector('.ds-beat')?.hasAttribute('hidden')).toBe(true);
    expect(single.querySelector('.ds-wave-strip')?.hasAttribute('hidden')).toBe(true);
    expect(single.querySelector('.ds-btn-quiet')?.hasAttribute('hidden')).toBe(true);

    // Adding an explicit `sound` op reveals Sound button while keeping dead waveform strip hidden (no active audio).
    single.applyDelta({
      stageId: 'single-beat',
      seq: 2,
      ir: 1,
      frame: '',
      ops: [{ op: 'sound', kind: 'rise' }],
    });
    expect(single.querySelector('.ds-bar')?.hasAttribute('hidden')).toBe(false);
    expect(single.querySelector('.ds-btn-quiet')?.hasAttribute('hidden')).toBe(false);
    expect(single.querySelector('.ds-wave-strip')?.hasAttribute('hidden')).toBe(true);
    single.destroy();

    // 2. Multi-beat stage with kinetic & stack embeds: Play steps 1..maxBeat and flips back to Play; Pause freezes mounts.
    const fakeCtx = {
      fillStyle: '',
      strokeStyle: '',
      lineWidth: 1,
      lineCap: 'butt',
      globalAlpha: 1,
      globalCompositeOperation: 'source-over',
      shadowBlur: 0,
      shadowColor: '',
      filter: 'none',
      font: '',
      textAlign: 'start',
      textBaseline: 'alphabetic',
      save() {},
      restore() {},
      translate() {},
      rotate() {},
      scale() {},
      setTransform() {},
      fillRect() {},
      clearRect() {},
      beginPath() {},
      closePath() {},
      moveTo() {},
      lineTo() {},
      bezierCurveTo() {},
      arc() {},
      ellipse() {},
      rect() {},
      fill() {},
      stroke() {},
      fillText() {},
      createLinearGradient: () => ({ addColorStop() {} }),
      createPattern: () => ({}),
      createImageData: (w: number, h: number) => ({ data: new Uint8ClampedArray(w * h * 4), width: w, height: h }),
      putImageData() {},
    } as unknown as CanvasRenderingContext2D;
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(fakeCtx);
    vi.spyOn(window, 'requestAnimationFrame').mockImplementation(() => 1);
    vi.spyOn(window, 'cancelAnimationFrame').mockImplementation(() => {});

    const spoken: string[] = [];
    const prevSpeech = (window as unknown as { speechSynthesis?: unknown }).speechSynthesis;
    const prevUtter = (window as unknown as { SpeechSynthesisUtterance?: unknown }).SpeechSynthesisUtterance;
    (window as unknown as { SpeechSynthesisUtterance?: unknown }).SpeechSynthesisUtterance = class {
      text: string;
      constructor(text: string) {
        this.text = text;
      }
    };
    (window as unknown as { speechSynthesis?: unknown }).speechSynthesis = {
      speak: (u: { text: string }) => spoken.push(u.text),
      cancel() {},
    };

    try {
      const multi = new DidactumStage({ muted: false });
      document.body.append(multi);
      multi.applyDelta({
        stageId: 'multi',
        seq: 1,
        ir: 1,
        frame: '',
        ops: [
          { op: 'embed', id: 'k', tag: 'didactum-kinetic', json: { shapes: [{ id: 'c', kind: 'circle', r: 12 }] } },
          { op: 'embed', id: 's', tag: 'didactum-stack', json: { spin: 18, slices: [{ z: 0, color: '#38bdf8', shapes: [{ kind: 'circle', r: 20 }] }] } },
          { op: 'say', text: 'First beat' },
          { op: 'beat', n: 1 },
          { op: 'say', text: 'Second beat' },
          { op: 'beat', n: 2 },
        ],
      });

      const playBtn = multi.querySelector('[aria-label="Play or pause"]') as HTMLButtonElement;
      expect(playBtn.hasAttribute('hidden')).toBe(false);
      expect(multi.querySelector('.ds-scrub')?.hasAttribute('hidden')).toBe(false);
      expect(multi.querySelector('.ds-beat')?.textContent).toBe('2/2');

      // Start playback -> steps beat 1 -> Pause -> Resume -> reaches end -> flips back to Play.
      playBtn.click();
      expect(playBtn.textContent).toBe('Pause');
      expect(multi.querySelector('.ds-beat')?.textContent).toBe('1/2');
      expect(spoken.length).toBeGreaterThanOrEqual(1);

      playBtn.click();
      expect(playBtn.textContent).toBe('Play');
      expect(multi.querySelector('.stage-stack-btn')?.textContent).toBe('Spin');

      playBtn.click();
      expect(playBtn.textContent).toBe('Pause');
      expect(multi.querySelector('.stage-stack-btn')?.textContent).toBe('Pause');

      vi.advanceTimersByTime(1000);
      expect(playBtn.textContent).toBe('Play');
      expect(multi.querySelector('.ds-beat')?.textContent).toBe('2/2');
      multi.destroy();
    } finally {
      (window as unknown as { speechSynthesis?: unknown }).speechSynthesis = prevSpeech;
      (window as unknown as { SpeechSynthesisUtterance?: unknown }).SpeechSynthesisUtterance = prevUtter;
    }
  });

  it('hides Play, 1/1 scrubber, and Sound on a 1-beat stage even when a plain say caption is present', () => {
    const single = new DidactumStage({ muted: false });
    document.body.append(single);
    single.applyDelta({
      stageId: 'single-caption',
      seq: 1,
      ir: 1,
      frame: 'main',
      ops: [
        { op: 'scene', title: 'Sunflower phyllotaxis' },
        { op: 'put', id: 'p', label: 'Golden angle' },
        { op: 'say', text: 'Because that angle resists simple fractions, seeds never stack into spokes.' },
        { op: 'beat', n: 1 },
      ],
    });
    expect(single.querySelector('.ds-bar')?.hasAttribute('hidden')).toBe(true);
    expect(single.querySelector('[aria-label="Play or pause"]')?.hasAttribute('hidden')).toBe(true);
    expect(single.querySelector('.ds-scrub')?.hasAttribute('hidden')).toBe(true);
    expect(single.querySelector('.ds-btn-quiet')?.hasAttribute('hidden')).toBe(true);
    single.destroy();
  });

  it('renders inline LaTeX including \\stackrel on board nodes and syncs handle label and bounds', () => {
    const stage = new DidactumStage({ muted: true });
    document.body.append(stage);
    stage.applyDelta({
      stageId: 'math-and-handle',
      seq: 1,
      ir: 1,
      frame: 'main',
      ops: [
        { op: 'scene', title: 'Checking fractions' },
        { op: 'text', id: 'eq', text: '$\\dfrac{3}{4} + \\frac{2}{3} \\stackrel{?}{=} \\frac{5}{7}$' },
        { op: 'text', id: 'stat', text: '$\\bar{x} \\neq \\mu, \\hat{p} \\implies z$' },
        { op: 'handle', id: 'bet', param: 'bet', min: 0, max: 1, value: 0.5, label: 'Soil lost (kg)' },
      ],
    });
    stage.applyDelta({
      stageId: 'math-and-handle',
      seq: 2,
      ir: 1,
      frame: 'main',
      ops: [
        { op: 'handle', id: 'bet', param: 'bet', min: 0, max: 74, value: 37, label: 'Soil lost (kg)' },
      ],
    });

    const svgText = stage.querySelector('svg')?.textContent ?? '';
    expect(svgText).toContain('3/4 + 2/3 =? 5/7');
    expect(svgText).not.toContain('\\stackrel');
    expect(svgText).not.toContain('\\dfrac');
    expect(svgText).toContain('x\u0304 ≠ μ');
    expect(svgText).toContain('p\u0302 ⇒ z');

    const handleName = stage.querySelector('.ds-handle-name')?.textContent;
    const handleInput = stage.querySelector('.ds-handle input') as HTMLInputElement | null;
    expect(handleName).toBe('Soil lost (kg)');
    expect(handleInput?.min).toBe('0');
    expect(handleInput?.max).toBe('74');
    expect(handleInput?.value).toBe('37');
    stage.destroy();
  });

  it('renders Op::Svg graphics from @svg/@mermaid/@plot/@math safely and localizes hunt controls', () => {
    document.documentElement.setAttribute('lang', 'es');
    const stage = new DidactumStage({ muted: true });
    document.body.append(stage);
    stage.applyDelta({
      stageId: 'svg-and-es',
      seq: 1,
      ir: 1,
      frame: 'svg',
      ops: [
        { op: 'scene', title: 'Completa el cuadrado' },
        {
          op: 'svg',
          id: 'svg.graphic',
          label: 'SVG (320x260)',
          width: 320,
          height: 260,
          svg: '<svg viewBox="0 0 320 260" xmlns="http://www.w3.org/2000/svg"><defs><linearGradient id="g1"><stop offset="0%" stop-color="#fff"/></linearGradient></defs><rect x="10" y="10" width="100" height="100" fill="url(#g1)" onclick="evil()" style="fill:url(https://evil.example/x)"/><circle cx="160" cy="80" r="24" style="fill:#3b82f6; stroke:#1d4ed8; stroke-width:2px; font-weight:600; background-image:url(https://evil.example/a); position:fixed"/><path d="M0 0 L10 10" fill="url(https://evil.example/y)"/><text x="60" y="60" style="font-size:14px; color:#f5f1e8">x²</text><script>alert(1)</script><foreignObject><div>nope</div></foreignObject><animate attributeName="x" from="0" to="10"/><style>rect{fill:red}</style><a href="https://evil.example"><circle cx="5" cy="5" r="5"/></a><image href="https://evil.example/i.png"/></svg>',
        },
        { op: 'text', id: 's1', text: 'Paso 1' },
        { op: 'mark', target: 's1', mark: 'lie', why: 'Falso' },
      ],
    });

    const renderedSvg = stage.querySelector('.ds-svgs svg');
    expect(renderedSvg).not.toBeNull();
    expect(renderedSvg?.getAttribute('width')).toBe('320');
    expect(renderedSvg?.getAttribute('height')).toBe('260');
    expect(stage.querySelector('.ds-canvas')?.classList.contains('has-svgs')).toBe(true);
    expect(renderedSvg?.querySelector('rect')).not.toBeNull();
    expect(renderedSvg?.querySelector('rect')?.getAttribute('fill')).toBe('url(#g1)');
    expect(renderedSvg?.querySelector('rect')?.hasAttribute('onclick')).toBe(false);
    expect(renderedSvg?.querySelector('rect')?.hasAttribute('style')).toBe(false);
    const circleStyle = renderedSvg?.querySelector('circle')?.getAttribute('style') ?? '';
    expect(circleStyle).toContain('fill:#3b82f6');
    expect(circleStyle).toContain('stroke:#1d4ed8');
    expect(circleStyle).toContain('stroke-width:2px');
    expect(circleStyle).toContain('font-weight:600');
    expect(circleStyle).not.toContain('url(');
    expect(circleStyle).not.toContain('position');
    const textStyle = renderedSvg?.querySelector('text')?.getAttribute('style') ?? '';
    expect(textStyle).toContain('font-size:14px');
    expect(textStyle).toContain('color:#f5f1e8');
    expect(renderedSvg?.querySelector('path')?.hasAttribute('fill')).toBe(false);
    expect(renderedSvg?.querySelector('script')).toBeNull();
    expect(renderedSvg?.querySelector('foreignObject')).toBeNull();
    expect(renderedSvg?.querySelector('animate')).toBeNull();
    expect(renderedSvg?.querySelector('style')).toBeNull();
    expect(renderedSvg?.querySelector('a')).toBeNull();
    expect(renderedSvg?.querySelector('image')).toBeNull();
    expect(renderedSvg?.textContent).toContain('x²');

    const huntText = stage.querySelector('.ds-hunt')?.textContent ?? '';
    expect(huntText).not.toContain('Spot the lie');
    expect(huntText).not.toContain('Reveal');
    stage.destroy();
    document.documentElement.removeAttribute('lang');
  });

  it('replays first beats of a two-scene board without dropping log or applied deltas', () => {
    const stage = new DidactumStage({ muted: true });
    document.body.append(stage);
    stage.applyDelta({
      stageId: 'two-scene',
      seq: 1,
      ir: 1,
      frame: '',
      ops: [
        { op: 'scene', title: 'Rows 1 and 2' },
        { op: 'put', id: 'h', label: 'Hydrogen' },
        { op: 'beat', n: 1 },
      ],
    });
    stage.applyDelta({
      stageId: 'two-scene',
      seq: 2,
      ir: 1,
      frame: '',
      ops: [
        { op: 'scene', title: 'Rows 3 and 4' },
        { op: 'put', id: 'na', label: 'Sodium' },
        { op: 'beat', n: 2 },
      ],
    });

    // Both deltas remain in the log; live canvas shows scene 2.
    expect(stage.deltas).toHaveLength(2);
    expect(stage.state.maxBeat).toBe(2);
    expect(stage.state.title).toBe('Rows 3 and 4');
    expect(stage.querySelector('svg')?.textContent ?? '').toContain('Sodium');
    expect(stage.querySelector('svg')?.textContent ?? '').not.toContain('Hydrogen');
    expect(stage.liveSceneHash()).toBe(stage.sceneHash(2));

    // Scrubbing back to beat 1 replays scene 1 faithfully.
    stage.scrubToBeat(1);
    expect(stage.querySelector('.ds-title')?.textContent).toBe('Rows 1 and 2');
    expect(stage.querySelector('svg')?.textContent ?? '').toContain('Hydrogen');
    expect(stage.querySelector('svg')?.textContent ?? '').not.toContain('Sodium');

    // Scrubbing forward to beat 2 restores scene 2.
    stage.scrubToBeat(2);
    expect(stage.querySelector('.ds-title')?.textContent).toBe('Rows 3 and 4');
    expect(stage.querySelector('svg')?.textContent ?? '').toContain('Sodium');
    stage.destroy();
  });

  it('replaces a refuted scene when a retried board arrives under the same or a fresh stageId', () => {
    const stage = new DidactumStage({ muted: true });
    document.body.append(stage);
    const base = { stageId: 'stage-conv-ext', seq: 1, ir: 1, frame: '' };
    const first = {
      ...base,
      ops: [
        { op: 'scene', title: 'Bad' },
        { op: 'text', id: 's1', text: 'refuted board' },
        { op: 'text', id: 'stale', text: 'stale line' },
      ],
    };
    stage.applyDelta(first as any);
    // Exact duplicate replay must still be deduplicated.
    stage.applyDelta(first as any);
    expect(stage.deltas).toHaveLength(1);

    // Retried board with same stageId/seq=1 replaces the refuted scene and clears stale nodes.
    stage.applyDelta({
      ...base,
      ops: [
        { op: 'scene', title: 'Fixed' },
        { op: 'text', id: 's1', text: 'repaired board' },
      ],
    } as any);
    let svgText = stage.querySelector('svg')?.textContent ?? '';
    expect(svgText).toContain('repaired board');
    expect(svgText).not.toContain('refuted board');
    expect(svgText).not.toContain('stale line');

    // Retried board arriving under a fresh stageId also replaces the prior scene cleanly.
    stage.applyDelta({
      stageId: 'stage-conv-ext-r1',
      seq: 1,
      ir: 1,
      frame: '',
      ops: [
        { op: 'scene', title: 'Retry Fresh ID' },
        { op: 'text', id: 'r1', text: 'fresh stage id board' },
      ],
    } as any);
    svgText = stage.querySelector('svg')?.textContent ?? '';
    expect(svgText).toContain('fresh stage id board');
    expect(svgText).not.toContain('repaired board');

    // A refused clear delta immediately wipes the board from the live stage.
    stage.applyDelta({
      stageId: 'stage-conv-ext-r1',
      seq: 0,
      ir: 1,
      frame: '',
      ops: [{ op: 'clear' }],
      refused: true,
    } as any);
    expect(stage.querySelector('svg')?.textContent ?? '').not.toContain('fresh stage id board');
    stage.destroy();
  });

  it('keeps every op and title when an edited saved stage_html page receives its own live deltas with reordered JSON keys', () => {
    // Embedded log written by `stage_html` (`serde_json::to_string(&session.log())` — Rust struct field order).
    const savedLog = [
      {
        stageId: 'board-edited',
        seq: 1,
        ir: 1,
        frame: '',
        ops: [
          { op: 'scene', title: 'Cell Respiration' },
          { op: 'put', id: 'glyc', label: 'Glycolysis', kind: 'box', style: { fill: '#38bdf8', stroke: '#0284c7' } },
          { op: 'beat', n: 1 },
        ],
      },
      {
        stageId: 'board-edited',
        seq: 2,
        ir: 1,
        frame: '',
        ops: [
          { op: 'put', id: 'krebs', label: 'Krebs Cycle', kind: 'box', style: { fill: '#a855f7', stroke: '#7e22ce' } },
          { op: 'link', id: 'l1', from: 'glyc', to: 'krebs', label: 'pyruvate' },
          { op: 'beat', n: 2 },
        ],
      },
    ];
    const host = document.createElement('div');
    host.innerHTML = `<didactum-stage data-ir="1"><script type="application/json">${JSON.stringify(savedLog)}</script></didactum-stage>`;
    document.body.append(host);
    const stage = host.querySelector('didactum-stage') as DidactumStage;

    // Live delta re-sent via `emit_stage_delta` (`serde_json::to_value` — BTreeMap alphabetical key order).
    stage.applyDelta({
      frame: '',
      ir: 1,
      ops: [
        { id: 'krebs', kind: 'box', label: 'Krebs Cycle', op: 'put', style: { stroke: '#7e22ce', fill: '#a855f7' } },
        { from: 'glyc', id: 'l1', label: 'pyruvate', op: 'link', to: 'krebs' },
        { n: 2, op: 'beat' },
      ],
      seq: 2,
      stageId: 'board-edited',
    } as any);

    expect(stage.state.title).toBe('Cell Respiration');
    expect(stage.querySelector('.ds-title')?.textContent).toBe('Cell Respiration');
    expect(stage.deltas).toHaveLength(2);
    const svgText = stage.querySelector('svg')?.textContent ?? '';
    expect(svgText).toContain('Glycolysis');
    expect(svgText).toContain('Krebs Cycle');
    expect(stage.state.links.has('l1')).toBe(true);
    stage.destroy();
    host.remove();
  });

  it('refuses SVG attributes and styles holding backslashes, image-set, src(), or non-local url() while keeping local #id refs', () => {
    const stage = new DidactumStage({ muted: true });
    document.body.append(stage);
    stage.applyDelta({
      stageId: 'svg-remote-ref-guard',
      seq: 1,
      ir: 1,
      frame: 'svg',
      ops: [
        {
          op: 'svg',
          id: 'svg.guard',
          label: 'Guard',
          width: 200,
          height: 120,
          svg: [
            '<svg viewBox="0 0 200 120" xmlns="http://www.w3.org/2000/svg">',
            '<defs><linearGradient id="g1"><stop offset="0%" stop-color="#38bdf8"/></linearGradient></defs>',
            '<rect id="r1" x="0" y="0" width="20" height="20" fill="url(#g1)" style="stroke:url(#g1); stroke-width:2px"/>',
            '<rect id="r2" x="20" y="0" width="20" height="20" fill="u\\rl(http://127.0.0.1:9999/a)" style="fill:u\\rl(http://127.0.0.1:9999/b)"/>',
            '<rect id="r3" x="40" y="0" width="20" height="20" fill="image-set(\'http://127.0.0.1:9999/c\' 1x)" style="fill:-webkit-image-set(\'http://127.0.0.1:9999/d\' 1x)"/>',
            '<rect id="r4" x="60" y="0" width="20" height="20" fill="src(\'http://127.0.0.1:9999/e\')" style="fill:src(\'http://127.0.0.1:9999/f\')"/>',
            '<rect id="r5" x="80" y="0" width="20" height="20" clip-path="url(http://127.0.0.1:9999/g#c)" mask="url(#g1) url(http://127.0.0.1:9999/h)" style="fill:u/**/rl(http://127.0.0.1:9999/i); stroke:\\75 rl(http://127.0.0.1:9999/j)"/>',
            '</svg>',
          ].join(''),
        },
      ],
    });

    const svg = stage.querySelector('.ds-svgs svg')!;
    expect(svg.querySelector('#r1')?.getAttribute('fill')).toBe('url(#g1)');
    expect(svg.querySelector('#r1')?.getAttribute('style')).toBe('stroke:url(#g1); stroke-width:2px');
    for (const id of ['#r2', '#r3', '#r4', '#r5']) {
      const el = svg.querySelector(id)!;
      expect(el.hasAttribute('fill')).toBe(false);
      expect(el.hasAttribute('style')).toBe(false);
      expect(el.hasAttribute('clip-path')).toBe(false);
      expect(el.hasAttribute('mask')).toBe(false);
    }
    stage.destroy();
  });
});
