import { useEffect, useRef } from 'preact/hooks';
import { call } from '../api';

/** In-flight study state that outlives the window: kept in the database, restored silently on launch. */
export type CheckpointKind = 'review_round' | 'recall_draft' | 'teachback_draft' | 'chat_draft' | 'quiz_progress' | 'shell';

const DEBOUNCE_MS = 400;

interface Row {
  kind: string;
  scope: string;
  payload: string;
}

const keyOf = (kind: CheckpointKind, scope: string) => `${kind}\u0000${scope}`;

/** What the last launch left behind; each entry is handed out once. */
const restored = new Map<string, unknown>();
const pending = new Map<string, { kind: CheckpointKind; scope: string; payload: string; timer: ReturnType<typeof setTimeout> }>();
let loading: Promise<void> | null = null;

/** Reads every checkpoint once per launch. A failed read means a fresh start, never an error. */
export function loadCheckpoints(): Promise<void> {
  loading ??= call<Row[]>('session_checkpoint_list').then(
    (rows) => {
      for (const row of Array.isArray(rows) ? rows : []) {
        try {
          restored.set(keyOf(row.kind as CheckpointKind, row.scope ?? ''), JSON.parse(row.payload));
        } catch {
          // A row that does not parse is as good as none.
        }
      }
    },
    () => {},
  );
  return loading;
}

export function takeRestored<T>(kind: CheckpointKind, scope = ''): T | null {
  const key = keyOf(kind, scope);
  const value = restored.get(key);
  restored.delete(key);
  return (value as T | undefined) ?? null;
}

export function peekRestored<T>(kind: CheckpointKind, scope = ''): T | null {
  return (restored.get(keyOf(kind, scope)) as T | undefined) ?? null;
}

const send = (kind: CheckpointKind, scope: string, payload: string) =>
  call('session_checkpoint_save', { kind, scope, payload }).then(
    () => {},
    () => {},
  );

/** Writes after a short pause, so typing is one write and a burst of ratings is one write. */
export function saveCheckpoint(kind: CheckpointKind, scope: string, value: unknown): void {
  const key = keyOf(kind, scope);
  const payload = JSON.stringify(value);
  const queued = pending.get(key);
  if (queued) clearTimeout(queued.timer);
  const timer = setTimeout(() => {
    pending.delete(key);
    void send(kind, scope, payload);
  }, DEBOUNCE_MS);
  pending.set(key, { kind, scope, payload, timer });
}

/** Removes a finished checkpoint and cancels any write still waiting behind it. */
export function clearCheckpoint(kind: CheckpointKind, scope = ''): Promise<void> {
  const key = keyOf(kind, scope);
  const queued = pending.get(key);
  if (queued) clearTimeout(queued.timer);
  pending.delete(key);
  restored.delete(key);
  return call('session_checkpoint_clear', { kind, scope }).then(
    () => {},
    () => {},
  );
}

/** Writes everything still waiting; for the moment before the window goes away. */
export async function flushCheckpoints(): Promise<void> {
  const waiting = [...pending.values()];
  pending.clear();
  for (const item of waiting) clearTimeout(item.timer);
  await Promise.all(waiting.map((item) => send(item.kind, item.scope, item.payload)));
}

/** Saves this piece of state whenever it changes; `null` means nothing is in flight and clears it. */
export function useCheckpoint(kind: CheckpointKind, scope: string, value: unknown | null): void {
  const had = useRef(false);
  const last = useRef('');
  const json = value === null ? null : JSON.stringify(value);
  // Moving to another scope, or leaving, abandons what was kept for the old one.
  useEffect(
    () => () => {
      if (!had.current) return;
      had.current = false;
      last.current = '';
      void clearCheckpoint(kind, scope);
    },
    [kind, scope],
  );
  useEffect(() => {
    if (json === null) {
      if (had.current) {
        had.current = false;
        last.current = '';
        void clearCheckpoint(kind, scope);
      }
      return;
    }
    if (json === last.current) return;
    had.current = true;
    last.current = json;
    saveCheckpoint(kind, scope, JSON.parse(json));
  }, [kind, scope, json]);
}

if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
  window.addEventListener('pagehide', () => void flushCheckpoints());
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'hidden') void flushCheckpoints();
  });
}
