import { initBindings, type BindingController } from './bindings.js';
import * as BRAND from './brand.generated.js';
import { installSandboxHardening } from './hardening.js';
import { PROTOCOL } from './protocol.generated.js';
import { installStoragePolyfill } from './storage.js';
import type {
  ActionResult,
  DeckState,
  DidactumSdk,
  IframeBootstrap,
  ProgressReport,
  StageContext,
  StoreApi,
} from './types.js';
import { byteLength, generateId, toBoundedJson, validateStoreKey } from './utils.js';

const HELLO_EVERY_MS = 250;
const HELLO_ATTEMPTS = 40;
const STORE_EVERY_MS = 50;
const STORE_BATCH = 500;
const STAGE_EVERY_MS = 150;
const ACTION_TIMEOUT_MS = 30_000;
const ACTION_NAME_BYTES = 64;
const ACTION_PAYLOAD_BYTES = 32 * 1024;
const PROMPT_CHARS = 4000;
const FAULT_CHARS = 300;
const FAULTS_HELD = 5;
const URL_CHARS = 16_384;

/** A store change: the key and its JSON text, or null to delete it. */
type Change = [string, string | null];

interface PendingAction {
  frame: Record<string, unknown>;
  sent: boolean;
  timer: ReturnType<typeof setTimeout>;
  resolve: (result: ActionResult) => void;
  reject: (error: Error) => void;
}

const type = (name: string): string => `${BRAND.MSG_PREFIX}${name}`;

const asRecord = (value: unknown): Record<string, unknown> =>
  value !== null && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};

function readVisibleProse(): string {
  let out = '';
  const walk = (n: Node) => {
    if (out.length >= PROMPT_CHARS) return;
    if (n.nodeType === 3) {
      const t = n.textContent?.trim();
      if (t) out += ' ' + t;
    } else if (
      n.nodeType === 1 &&
      !(n as Element).matches?.('script,style,svg,[hidden],[inert],didactum-deck,.dkx-dots,.dkx-row')
    ) {
      for (let c = n.firstChild; c && out.length < PROMPT_CHARS; c = c.nextSibling) walk(c);
    }
  };
  if (document.body) walk(document.body);
  return out;
}

/**
 * The page side of the explainer channel.
 *
 * The page says `hello` to its parent, at the configured app origins only. The app answers
 * `init` with a MessagePort; the message is accepted only from the parent window at one of
 * those origins. Everything after that travels over the port. Whatever the page does before
 * the port arrives is held and sent once it does.
 */
export class BrowserRuntime implements DidactumSdk {
  private _boot: IframeBootstrap;
  private _version: number;
  private _theme = '';
  private _skin = 'classic';
  private _state: unknown;
  private _revision = 0;
  private _doc = generateId('doc');
  private _port: MessagePort | null = null;
  private _ht: ReturnType<typeof setInterval> | null = null;
  private _st: ReturnType<typeof setTimeout> | null = null;
  /** The store as the app last confirmed it. */
  private _cf = new Map<string, unknown>();
  /** Batches sent but not yet answered, oldest first. */
  private _in = new Map<string, Change[]>();
  private _un = new Map<string, string | null>();
  private _ac = new Map<string, PendingAction>();
  private _faults: string[] = [];
  private _deck: DeckState | null = null;
  private _deckDirty = false;
  private _stage: StageContext = {};
  private _gt: ReturnType<typeof setTimeout> | null = null;
  private _r = '';
  private _ls = new Set<(state: any) => void>();
  private _bd: BindingController | null = null;
  private _cl: (() => void)[] = [];
  /** Where an exported file keeps its store; null when the app hosts the page. */
  private _saved: string | null = null;
  private _ow: typeof window.open | undefined;

  constructor(boot?: Partial<IframeBootstrap>) {
    this._boot = {
      protocol: boot?.protocol ?? PROTOCOL.protocolVersion,
      appOrigins: Array.isArray(boot?.appOrigins) ? [...boot.appOrigins] : [],
      explainerId: boot?.explainerId ?? '',
      slug: boot?.slug ?? '',
      version: typeof boot?.version === 'number' ? boot.version : 1,
      theme: boot?.theme ?? '',
      skin: boot?.skin ?? 'classic',
      state: boot?.state ?? {},
      store: asRecord(boot?.store),
    };
    this._version = this._boot.version;
    this._state = this._boot.state;
    this._replaceStore(this._boot.store);
    this._applyAttr('theme', this._boot.theme, ['light', 'dark']);
    this._applyAttr('skin', this._boot.skin ?? 'classic', ['classic', 'modern', 'minimalist']);

    installStoragePolyfill();
    if (boot?.offline === true) {
      // Hardening replaces window.open; an exported file still opens its own links.
      this._ow = window.open?.bind(window);
      this._loadSaved();
    }
    this._cl.push(
      installSandboxHardening(
        (url) => this._open(url),
        (message) => this.reportFault(message),
      ),
    );
    if (this._saved === null) this._listen();
    this._startBindings();
    if (this._saved === null) this._startHello();
  }

  get id(): string {
    return this._boot.explainerId;
  }

  get slug(): string {
    return this._boot.slug;
  }

  get version(): number {
    return this._version;
  }

  get theme(): string {
    return this._theme;
  }

  get skin(): string {
    return this._skin;
  }

  get revision(): number {
    return this._revision;
  }

  get state(): any {
    return this._state;
  }

  get store(): StoreApi {
    return {
      get: (key) => {
        validateStoreKey(key);
        return this._storeView().get(key);
      },
      set: (key, value) => this._storeSet(key, value),
      delete: (key) => this._storeSet(key, null),
      all: () => Object.fromEntries(this._storeView()),
    };
  }

  onState(cb: (state: any) => void): () => void {
    this._ls.add(cb);
    queueMicrotask(() => this._ls.has(cb) && this._call(cb));
    return () => void this._ls.delete(cb);
  }

  action(name: string, payload: unknown = {}): Promise<ActionResult> {
    return new Promise((resolve, reject) => {
      if (!name || byteLength(name) > ACTION_NAME_BYTES || /[\u0000-\u001f\u007f]/.test(name)) {
        throw new Error('Invalid action type');
      }
      const clientActionId = generateId('act');
      const requestId = generateId('req');
      const frame = {
        type: type('action'),
        requestId,
        envelope: {
          v: PROTOCOL.protocolVersion,
          clientActionId,
          contentVersion: this.version,
          ...(this._revision > 0 ? { baseStateRevision: this._revision } : {}),
          name,
          payload: JSON.parse(toBoundedJson(payload, ACTION_PAYLOAD_BYTES)),
        },
      };
      const timer = setTimeout(() => {
        this._ac.delete(requestId);
        reject(new Error('The app did not answer'));
      }, ACTION_TIMEOUT_MS);
      this._ac.set(requestId, { frame, sent: this._send(frame), timer, resolve, reject });
      // An exported file has no app to hand progress to: accept it so the page carries on.
      if (this._saved !== null) this._answer({ requestId, ok: true, result: { offline: true } });
    });
  }

  reportProgress(report: ProgressReport): Promise<ActionResult> {
    return this.action(report.kind, report);
  }

  askTutor(prompt: string, context?: Record<string, unknown>): Promise<ActionResult> {
    if (this._saved !== null) return Promise.reject(new Error('The tutor is not available in an exported page'));
    return this.action('ask_tutor', {
      prompt: String(prompt).slice(0, PROMPT_CHARS),
      ...(context ? { context } : {}),
    });
  }

  reportFault(message: string): void {
    const text = String(message || 'Unknown fault').slice(0, FAULT_CHARS);
    if (this._saved !== null) return console.warn(text);
    if (!this._send({ type: type('fault'), message: text }) && this._faults.length < FAULTS_HELD) {
      this._faults.push(text);
    }
  }

  reportDeckState(state: DeckState | null): void {
    this._deck = state;
    this._deckDirty = !this._send({ type: type('deck_state'), state });
  }

  /** Merges a bounded snapshot of what the learner is on; the app reads it when they ask. */
  reportStageContext(patch: StageContext): void {
    this._stage = { ...this._stage, ...patch };
    this._gt ??= setTimeout(() => {
      this._gt = null;
      this._send({ type: type('stage_context'), context: this._stage });
      const text = readVisibleProse();
      if (text) this.reportReadableText(text);
    }, STAGE_EVERY_MS);
  }

  /** Reports bounded readable prose for the active lesson section or widget. */
  reportReadableText(text: string): void {
    const clean = String(text ?? '').replace(/\s+/g, ' ').trim().slice(0, PROMPT_CHARS);
    if (clean !== this._r) this._send({ type: type('readable_text'), text: (this._r = clean) });
  }

  destroy(): void {
    for (const id of [this._gt, this._st]) if (id) clearTimeout(id);
    this._gt = this._st = null;
    this._stopHello();
    for (const pending of this._ac.values()) clearTimeout(pending.timer);
    this._ac.clear();
    this._bd?.destroy();
    for (const undo of this._cl.splice(0)) undo();
    this._port?.close();
    this._port = null;
  }

  /* ---- the channel ---- */

  private _postParent(message: Record<string, unknown>): void {
    for (const origin of this._boot.appOrigins.length ? this._boot.appOrigins : ['*']) {
      try {
        window.parent.postMessage(message, origin);
      } catch {}
    }
  }

  private _startHello(): void {
    this._stopHello();
    let attempts = 0;
    const hello = () => {
      if (++attempts > HELLO_ATTEMPTS) return this._stopHello();
      this._postParent({
        type: type('hello'),
        v: PROTOCOL.protocolVersion,
        doc: this._doc,
        explainerId: this.id,
        slug: this.slug,
        version: this.version,
      });
    };
    this._ht = setInterval(hello, HELLO_EVERY_MS);
    hello();
  }

  private _stopHello(): void {
    if (this._ht) clearInterval(this._ht);
    this._ht = null;
  }

  private _listen(): void {
    const onMessage = (event: MessageEvent) => {
      if (event.source !== window.parent) return;
      if (!this._boot.appOrigins.includes(event.origin)) return;
      const data = event.data;
      if (!data || typeof data !== 'object') return;
      if (data.type === type('init')) {
        const port = event.ports?.[0];
        if (port && !this._port) this._connect(port, data);
      }
    };
    window.addEventListener('message', onMessage);
    this._cl.push(() => window.removeEventListener('message', onMessage));
    // The frame swallows keys: offer app shortcuts to the host, which keeps the allowlist.
    addEventListener('keydown', (e) => {
      const mod = e.metaKey || e.ctrlKey;
      if (!e.defaultPrevented && (mod || e.key === 'Escape')) this._send({ type: type('key'), key: e.key, mod, shift: e.shiftKey });
    });
  }

  private _connect(port: MessagePort, init: Record<string, unknown>): void {
    this._port = port;
    this._stopHello();
    port.onmessage = (event) => this._receive(event.data);
    port.start?.();
    this._update(init);

    for (const message of this._faults.splice(0)) this._send({ type: type('fault'), message });
    if (this._deckDirty) {
      this._deckDirty = !this._send({ type: type('deck_state'), state: this._deck });
    }
    if (Object.keys(this._stage).length) this._send({ type: type('stage_context'), context: this._stage });
    if (this._r) this._send({ type: type('readable_text'), text: this._r });
    else {
      const text = readVisibleProse();
      if (text) this.reportReadableText(text);
    }
    for (const [requestId, changes] of this._in) this._sendStore(requestId, changes);
    this._flushStore();
    for (const pending of this._ac.values()) {
      const frame = pending.sent ? { ...pending.frame, again: true } : pending.frame;
      pending.sent = this._send(frame) || pending.sent;
    }
  }

  private _send(message: unknown): boolean {
    if (!this._port) return false;
    try {
      this._port.postMessage(message);
      return true;
    } catch {
      return false;
    }
  }

  private _receive(data: any): void {
    if (!data || typeof data !== 'object') return;
    switch (data.type) {
      case type('state'):
      case type('theme'):
      case type('appearance'):
        this._update(data);
        break;
      case type('changed'):
        if (typeof data.revision === 'number') this._revision = data.revision;
        for (const [key, value] of Array.isArray(data.kept) ? data.kept : []) {
          if (value === null) this._cf.delete(key);
          else this._cf.set(key, value);
        }
        this._notify();
        break;
      case type('result'):
        this._answer(data);
        break;
      case type('deck_cmd'):
        if (typeof data.action === 'string') {
          window.dispatchEvent(new CustomEvent(type('deck_cmd'), { detail: data.action }));
        }
        break;
      case type('read_text'): {
        const prev = this._r;
        this._r = '';
        const text = readVisibleProse();
        if (text || prev) this.reportReadableText(text || prev);
        break;
      }
      case type('print'):
        window.print();
        break;
    }
  }

  private _update(data: Record<string, unknown>): void {
    const th = (data.theme && typeof data.theme === 'object' ? data.theme : {}) as { theme?: unknown; skin?: unknown };
    const tVal = typeof data.theme === 'string' ? data.theme : th.theme;
    const sVal = typeof data.skin === 'string' ? data.skin : th.skin;
    const c1 = typeof tVal === 'string' && this._applyAttr('theme', tVal, ['light', 'dark']);
    const c2 = typeof sVal === 'string' && this._applyAttr('skin', sVal, ['classic', 'modern', 'minimalist']);
    if (c1 || c2) {
      window.dispatchEvent(
        new CustomEvent(type('appearance'), {
          detail: { theme: this._theme, skin: this._skin },
        }),
      );
    }
    if (typeof data.revision === 'number') this._revision = data.revision;
    if (data.state !== undefined) this._state = data.state;
    if (data.store !== undefined) this._replaceStore(asRecord(data.store));
    this._notify();
  }

  private _answer(data: any): void {
    const action = this._ac.get(data.requestId);
    if (action) {
      this._ac.delete(data.requestId);
      clearTimeout(action.timer);
      if (data.ok) {
        const { clientActionId } = action.frame.envelope as { clientActionId: string };
        action.resolve({ ok: true, id: clientActionId, result: data.result });
      } else {
        action.reject(new Error(data.error || 'Action failed'));
      }
      return;
    }

    const batch = this._in.get(data.requestId);
    if (!batch) return;
    if (data.ok) {
      // This answer supersedes anything older still unanswered for the same keys.
      for (const [requestId, changes] of this._in) {
        if (requestId === data.requestId) break;
        this._in.set(
          requestId,
          changes.filter(([key]) => !batch.some(([done]) => done === key)),
        );
      }
      this._in.delete(data.requestId);
      for (const [key, json] of batch) {
        if (json === null) this._cf.delete(key);
        else this._cf.set(key, JSON.parse(json));
      }
    } else if (typeof data.retryAfterMs === 'number') {
      const delay = Math.max(50, Math.min(60_000, data.retryAfterMs));
      setTimeout(() => {
        const changes = this._in.get(data.requestId);
        if (changes?.length) this._sendStore(data.requestId, changes);
      }, delay);
    } else {
      // Refused for good: the optimistic value disappears.
      this._in.delete(data.requestId);
      this._notify();
    }
  }

  /* ---- store ---- */

  private _replaceStore(store: Record<string, unknown>): void {
    this._cf = new Map(Object.entries(store).filter(([, v]) => v !== null));
  }

  private _storeView(): Map<string, any> {
    const view = new Map(this._cf);
    for (const changes of [...this._in.values(), [...this._un]]) {
      for (const [key, json] of changes) {
        if (json === null) view.delete(key);
        else view.set(key, JSON.parse(json));
      }
    }
    return view;
  }

  private _storeSet(key: string, value: unknown): void {
    validateStoreKey(key);
    const json =
      value === null || value === undefined
        ? null
        : toBoundedJson(value, PROTOCOL.limits.storeValueBytes);
    const view = this._storeView();
    if (json !== null && !view.has(key) && view.size >= PROTOCOL.limits.storeKeys) {
      throw new Error('The store is full');
    }
    if (this._saved !== null) this._save(key, json);
    else this._un.set(key, json);
    this._notify();
    this._scheduleStore();
  }

  /** The store the file was exported with, then what the learner changed since. */
  private _loadSaved(): void {
    const prefix = (this._saved = `${BRAND.STORAGE_KEY_PREFIX}export.${this.slug}.`);
    try {
      for (let i = 0; i < localStorage.length; i++) {
        const name = localStorage.key(i);
        if (!name?.startsWith(prefix)) continue;
        try {
          this._keep(name.slice(prefix.length), localStorage.getItem(name)!);
        } catch {
          // Not ours to read; the exported value stands.
        }
      }
    } catch {
      // Storage refused: the page still works from the exported values.
    }
  }

  /** Written at once, so a reload right after a change keeps it. */
  private _save(key: string, json: string | null): void {
    // A delete is saved as null, or the exported value would return on reload.
    const text = json ?? 'null';
    this._keep(key, text);
    try {
      localStorage.setItem(this._saved + key, text);
    } catch {
      // Full or refused: the value lasts as long as the page does.
    }
  }

  private _keep(key: string, json: string): void {
    const value: unknown = JSON.parse(json);
    if (value === null) this._cf.delete(key);
    else this._cf.set(key, value);
  }

  private _scheduleStore(): void {
    this._st ??= setTimeout(() => this._flushStore(), STORE_EVERY_MS);
  }

  private _flushStore(): void {
    if (this._st) clearTimeout(this._st);
    this._st = null;
    // Without a port the changes stay queued; connecting flushes them.
    if (!this._port || this._un.size === 0) return;
    const changes = [...this._un].slice(0, STORE_BATCH);
    for (const [key] of changes) this._un.delete(key);
    const requestId = generateId('req');
    this._in.set(requestId, changes);
    this._sendStore(requestId, changes);
    if (this._un.size > 0) this._scheduleStore();
  }

  private _sendStore(requestId: string, changes: Change[]): void {
    this._send({ type: type('store'), requestId, changes });
  }

  /* ---- page ---- */

  private _open(url: string): void {
    if (url.length <= URL_CHARS && /^(https?:|mailto:|tel:|sms:)/i.test(url.trim())) {
      if (this._saved !== null) this._ow?.(url, '_blank', 'noopener,noreferrer');
      else this._send({ type: type('open'), url });
    }
  }

  private _applyAttr(key: 'theme' | 'skin', value: string, allowed: string[]): boolean {
    if (!allowed.includes(value)) return false;
    const prop = `_${key}` as '_theme' | '_skin';
    const changed = this[prop] !== value;
    this[prop] = value;
    document.documentElement.setAttribute(`data-${key}`, value);
    return changed;
  }

  private _bindingView(): Record<string, any> {
    return { ...asRecord(this._state), store: Object.fromEntries(this._storeView()) };
  }

  /** Waits for the document: binding a half-parsed element would duplicate its text. */
  private _startBindings(): void {
    const start = () => {
      this._bd = initBindings(
        () => this._bindingView(),
        (key, value) => this.store.set(key, value),
      );
      this._bd.update(this._bindingView());
      queueMicrotask(() => {
        if (!this._r) {
          const text = readVisibleProse();
          if (text) this.reportReadableText(text);
        }
      });
    };
    if (document.readyState !== 'loading') return start();
    document.addEventListener('DOMContentLoaded', start, { once: true });
    this._cl.push(() => document.removeEventListener('DOMContentLoaded', start));
  }

  private _call(cb: (state: any) => void): void {
    try {
      cb(this._state);
    } catch (err) {
      this.reportFault(String(err));
    }
  }

  private _notify(): void {
    this._bd?.update(this._bindingView());
    for (const cb of this._ls) this._call(cb);
  }
}
