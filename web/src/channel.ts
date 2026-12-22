// The app side of the explainer channel; the page side is runtime/src/sdk.ts.
//
// The sandboxed page says `hello` to its parent; the app answers `init` with a MessagePort and
// everything after that travels over the port. The page is untrusted: the explainer it may act
// on is fixed here, never read from its messages.

import { BRAND } from './brand.generated';
import type { Skin, Theme } from './types';

const type = (name: string): string => `${BRAND.MSG_PREFIX}${name}`;

const FAULT_CHARS = 300;
const URL_CHARS = 16_384;
export const READABLE_TEXT_CHARS = 4000;

export const cleanReadableText = (raw: unknown): string =>
  typeof raw === 'string' ? raw.replace(/\s+/g, ' ').trim().slice(0, READABLE_TEXT_CHARS) : '';

export type StoreChange = [string, string | null];

export interface DeckState {
  slideIndex: number;
  slideCount: number;
  buildStep: number;
  buildCount: number;
  title: string;
  notes: string;
}

/**
 * The app shortcuts a sandboxed page may hand back: the frame swallows every key typed inside it,
 * so these would otherwise be dead while a lesson has focus. An allowlist, never the raw key.
 */
export type Shortcut = 'escape' | 'search' | 'newChat' | 'sidebar' | 'focus' | 'trailBack' | 'trailNext';

export function shortcutOf(key: unknown, mod: unknown, shift: unknown): Shortcut | null {
  if (typeof key !== 'string') return null;
  const k = key.toLowerCase();
  if (!mod) return k === 'escape' && !shift ? 'escape' : null;
  if (shift) return k === 'f' ? 'focus' : k === 'tab' ? 'trailBack' : null;
  return k === 'k'
    ? 'search'
    : k === 'n'
      ? 'newChat'
      : k === '\\'
        ? 'sidebar'
        : k === '['
          ? 'trailBack'
          : k === ']' || k === 'tab'
            ? 'trailNext'
            : null;
}

/** A bounded snapshot of the lesson page's own widgets; the app re-checks every field. */
export interface StageContext {
  step?: number;
  stepCount?: number;
  params?: Record<string, number>;
  missedConcepts?: string[];
  stage?: string;
}

export type StagePulseKind = 'tick' | 'snap' | 'thud' | 'heavy' | 'sticky' | 'detent';

export interface StagePulse {
  kind: StagePulseKind;
  target?: string;
}

export interface StageDeltaPayload {
  stageId?: string;
  stage_id?: string;
  seq: number;
  ir: number;
  frame: string;
  ops: Record<string, unknown>[];
}

export const STAGE_PULSE_MIN_INTERVAL_MS = 40;
const ALLOWED_STAGE_PULSES = new Set<string>(['tick', 'snap', 'thud', 'heavy', 'sticky', 'detent']);

export function cleanStagePulse(raw: unknown): StagePulse | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  const candidate = typeof r.feel === 'string' ? r.feel : typeof r.kind === 'string' ? r.kind : '';
  const kind = candidate.trim().toLowerCase();
  if (!ALLOWED_STAGE_PULSES.has(kind)) return null;
  const target = typeof r.target === 'string' && r.target.trim() ? r.target.trim().slice(0, 80) : undefined;
  return target ? { kind: kind as StagePulseKind, target } : { kind: kind as StagePulseKind };
}

const PARAMS_HELD = 8;
const MISSED_HELD = 8;

export function cleanStageContext(raw: unknown): StageContext {
  const s = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  const out: StageContext = {};
  const stepCount = Number(s.stepCount);
  const step = Number(s.step);
  if (Number.isInteger(stepCount) && stepCount > 0 && Number.isInteger(step) && step >= 1) {
    out.stepCount = stepCount;
    out.step = Math.min(step, stepCount);
  }
  if (s.params && typeof s.params === 'object' && !Array.isArray(s.params)) {
    const params: Record<string, number> = {};
    for (const [name, value] of Object.entries(s.params as object).slice(0, PARAMS_HELD)) {
      if (typeof value === 'number' && Number.isFinite(value) && /^[A-Za-z_]\w{0,23}$/.test(name)) {
        params[name] = +value.toPrecision(4);
      }
    }
    if (Object.keys(params).length) out.params = params;
  }
  if (Array.isArray(s.missedConcepts)) {
    const missed = s.missedConcepts
      .filter((c): c is string => typeof c === 'string' && c.trim() !== '')
      .slice(0, MISSED_HELD)
      .map((c) => c.replace(/\s+/g, ' ').trim().slice(0, 80));
    if (missed.length) out.missedConcepts = missed;
  }
  if (typeof s.stage === 'string' && s.stage.trim()) {
    out.stage = s.stage.replace(/\s+/g, ' ').trim().slice(0, 240);
  }
  return out;
}

export type DeckCommandAction = 'next' | 'prev' | 'overview' | 'notes';

export interface ChannelExplainer {
  id: string;
  state: unknown;
  stateRevision: number;
  store: Record<string, unknown>;
}

export type AppearanceUpdate = Theme | { theme?: Theme; skin?: Skin };

export interface ExplainerHostDeps {
  explainer: ChannelExplainer;
  frameWindow: () => Window | null | undefined;
  theme: () => Theme;
  skin?: () => Skin;
  patchStore: (explainerId: string, changes: StoreChange[]) => Promise<unknown>;
  runAction: (explainerId: string, name: string, payload: unknown) => Promise<unknown>;
  onAction?: (name: string, payload: unknown) => void;
  onFault?: (message: string) => void;
  onOpen?: (url: string) => void;
  /** An allowlisted app shortcut typed inside the page. */
  onShortcut?: (shortcut: Shortcut) => void;
  /** Compact live slideshow state pushed whenever the open `<didactum-deck>` changes slide/build. */
  onDeckState?: (state: DeckState | null) => void;
  /** The page's own widgets moved: step, plot parameters, missed quiz concepts. */
  onStageContext?: (context: StageContext) => void;
  /** Semantic haptic pulse requested by `<didactum-stage>` (rate-limited >= 40 ms). */
  onStagePulse?: (pulse: StagePulse) => void;
  /** Bounded visible prose from the active non-deck lesson section or stepper. */
  onReadableText?: (text: string) => void;
  /** The page said hello and got its port: it is up. Once per document. */
  onReady?: () => void;
}

export interface ExplainerHost {
  /** Feed every `message` event of the app window here. */
  handleWindowMessage: (event: MessageEvent) => void;
  setTheme: (appearance: AppearanceUpdate) => void;
  setSkin: (skin: Skin) => void;
  /** Forward a remote presenter clicker action into the sandboxed `<didactum-deck>`. */
  sendDeckCommand: (action: DeckCommandAction) => void;
  /** Stream one `StageDelta` into a live `<didactum-stage>` inside the iframe. */
  sendStageOps: (delta: StageDeltaPayload) => void;
  /** Send a semantic `stage_pulse` cue into the iframe's `<didactum-stage>`. */
  sendStagePulse: (pulse: StagePulse) => void;
  /** Ask the page for a fresh snapshot of its visible readable text. */
  requestReadableText: () => void;
  /** Ask the sandboxed page to open its print / Save PDF dialog. */
  print: () => boolean;
  dispose: () => void;
}

/** The database keeps each store value as the JSON text the page sent; the page wants values. */
export function decodeStore(store: Record<string, unknown> | null | undefined): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(store ?? {})) {
    let decoded = value;
    if (typeof value === 'string') {
      try {
        decoded = JSON.parse(value);
      } catch {
        // Not JSON text: pass it on as the string it is.
      }
    }
    Object.defineProperty(out, key, { value: decoded, enumerable: true, writable: true, configurable: true });
  }
  return out;
}

const isChange = (change: unknown): change is StoreChange =>
  Array.isArray(change) &&
  change.length === 2 &&
  typeof change[0] === 'string' &&
  (change[1] === null || typeof change[1] === 'string');

/** How long a click keeps counting as user activation. */
const ACTIVATION_MS = 5000;

/**
 * Whether a page's request to the tutor may be sent without the student pressing Send. The tutor
 * can change the library, so page code alone must not make it act: there has to be live user
 * activation that cannot be the app's own, meaning a click inside the explainer.
 */
export const askedByClick = (activationLive: boolean | undefined, msSinceAppInput: number): boolean =>
  activationLive === true && msSinceAppInput > ACTIVATION_MS;

export function createExplainerHost(deps: ExplainerHostDeps): ExplainerHost {
  let port: MessagePort | null = null;
  let doc: unknown;
  let disposed = false;
  let lastPulseMs = -Infinity;
  const send = (target: MessagePort, message: Record<string, unknown>) => {
    try {
      target.postMessage(message);
    } catch {
      // The page is gone.
    }
  };

  const answer = (target: MessagePort, requestId: unknown, work: Promise<unknown>) => {
    void work.then(
      (result) => send(target, { type: type('result'), requestId, ok: true, result }),
      (error: unknown) =>
        send(target, {
          type: type('result'),
          requestId,
          ok: false,
          error: error instanceof Error ? error.message : String(error),
        }),
    );
  };

  const runAction = async (envelope: { name?: unknown; payload?: unknown } | undefined): Promise<unknown> => {
    const name = envelope?.name;
    if (typeof name !== 'string' || !name) throw new Error('Invalid action');
    const payload = envelope?.payload ?? {};
    const response = await deps.runAction(deps.explainer.id, name, payload);
    deps.onAction?.(name, payload);
    const wrapped = response as { result?: unknown } | null;
    return wrapped && typeof wrapped === 'object' && 'result' in wrapped ? wrapped.result : response;
  };

  const receive = (target: MessagePort, data: any) => {
    if (disposed || target !== port || !data || typeof data !== 'object') return;
    switch (data.type) {
      case type('store'): {
        const changes: unknown = data.changes;
        const work =
          Array.isArray(changes) && changes.every(isChange)
            ? deps.patchStore(deps.explainer.id, changes)
            : Promise.reject(new Error('Invalid store change'));
        answer(target, data.requestId, work.then(() => undefined));
        break;
      }
      case type('action'):
        answer(target, data.requestId, runAction(data.envelope));
        break;
      case type('fault'):
        deps.onFault?.(String(data.message ?? 'Unknown fault').slice(0, FAULT_CHARS));
        break;
      case type('open'):
        if (typeof data.url === 'string' && data.url.length <= URL_CHARS && /^(https?:|mailto:)/i.test(data.url)) {
          deps.onOpen?.(data.url);
        }
        break;
      case type('key'): {
        const shortcut = shortcutOf(data.key, data.mod, data.shift);
        if (shortcut) deps.onShortcut?.(shortcut);
        break;
      }
      case type('stage_context'):
        deps.onStageContext?.(cleanStageContext(data.context));
        break;
      case type('stage_pulse'): {
        const pulse = cleanStagePulse(data);
        if (!pulse) break;
        const now = typeof performance !== 'undefined' ? performance.now() : Date.now();
        if (now - lastPulseMs < STAGE_PULSE_MIN_INTERVAL_MS) break;
        lastPulseMs = now;
        deps.onStagePulse?.(pulse);
        break;
      }
      case type('readable_text'):
        deps.onReadableText?.(cleanReadableText(data.text));
        break;
      case type('deck_state'): {
        const raw = data.state;
        if (raw === null) {
          deps.onDeckState?.(null);
        } else if (raw && typeof raw === 'object') {
          const s = raw as Record<string, unknown>;
          const slideCount = Number(s.slideCount);
          const slideIndex = Number(s.slideIndex);
          if (Number.isInteger(slideCount) && slideCount > 0 && Number.isInteger(slideIndex) && slideIndex >= 0) {
            deps.onDeckState?.({
              slideIndex: Math.min(slideIndex, slideCount - 1),
              slideCount,
              buildStep: Math.max(0, Number(s.buildStep) || 0),
              buildCount: Math.max(0, Number(s.buildCount) || 0),
              title: String(s.title ?? '').slice(0, 200),
              notes: String(s.notes ?? '').slice(0, 4000),
            });
          }
        }
        break;
      }
    }
  };

  return {
    handleWindowMessage(event) {
      if (disposed) return;
      const frame = deps.frameWindow();
      if (!frame || event.source !== frame) return;
      const data = event.data as { type?: unknown; doc?: unknown; explainerId?: unknown } | null;
      if (data?.type !== type('hello')) return;
      if (data.explainerId && data.explainerId !== deps.explainer.id) return;
      // The page repeats hello until init lands; one port per document.
      if (port && data.doc === doc) return;

      port?.close();
      const channel = new MessageChannel();
      const mine = channel.port1;
      port = mine;
      doc = data.doc;
      mine.onmessage = (message) => receive(mine, message.data);

      const { state, stateRevision, store } = deps.explainer;
      // The sandboxed page has an opaque origin, which only '*' can address.
      frame.postMessage(
        {
          type: type('init'),
          theme: deps.theme(),
          skin: deps.skin?.() ?? 'classic',
          revision: stateRevision,
          state,
          store: decodeStore(store),
        },
        '*',
        [channel.port2],
      );
      deps.onReady?.();
    },
    setTheme(appearance) {
      if (!port) return;
      if (typeof appearance === 'string') {
        send(port, { type: type('theme'), theme: appearance });
        return;
      }
      send(port, {
        type: type('theme'),
        ...(appearance.theme ? { theme: appearance.theme } : {}),
        ...(appearance.skin ? { skin: appearance.skin } : {}),
      });
    },
    setSkin(skin) {
      if (port) send(port, { type: type('theme'), skin });
    },
    sendDeckCommand(action) {
      if (port) send(port, { type: type('deck_cmd'), action });
    },
    sendStageOps(delta) {
      if (port) send(port, { type: type('stage_ops'), delta });
    },
    sendStagePulse(pulse) {
      if (port) send(port, { type: type('stage_pulse'), ...pulse });
    },
    requestReadableText() {
      if (port) send(port, { type: type('read_text') });
    },
    print() {
      if (!port) return false;
      send(port, { type: type('print') });
      return true;
    },
    dispose() {
      disposed = true;
      port?.close();
      port = null;
    },
  };
}
