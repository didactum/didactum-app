import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { call } from '../api';
import type { ExplainerKind, TrailEntry } from '../types';

export interface TrailItem {
  explainerId: string;
  title: string;
  kind: ExplainerKind;
  fresh: boolean;
}

export interface Trail {
  entries: TrailEntry[];
  items: TrailItem[];
  markSeen: (explainerId: string) => void;
  step: (currentId: string | null, by: 1 | -1) => string | null;
  entryFor: (messageId: string, explainerId: string, nth: number) => TrailEntry | undefined;
}

/** Resolves the nth (0-based) `made` entry for a message and artifact in `seq` order. */
export function findTrailEntry(
  entries: readonly TrailEntry[],
  messageId: string,
  explainerId: string,
  nth: number,
): TrailEntry | undefined {
  let seen = 0;
  for (const entry of entries) {
    if (entry.origin === 'made' && entry.messageId === messageId && entry.explainerId === explainerId) {
      if (seen === nth) return entry;
      seen += 1;
    }
  }
  return undefined;
}

/** First entry for an artifact in the trail (lowest `seq`). */
export function firstTrailEntry(entries: readonly TrailEntry[], explainerId: string): TrailEntry | undefined {
  for (const entry of entries) {
    if (entry.explainerId === explainerId) return entry;
  }
  return undefined;
}

export function buildTrailItems(
  entries: readonly TrailEntry[],
  mountedAt: number,
  seen: ReadonlySet<string>,
): TrailItem[] {
  const ordered = [...entries].sort((a, b) => a.seq - b.seq);
  const byId = new Map<string, TrailItem>();
  for (const entry of ordered) {
    if (entry.deleted) continue;
    const isFresh = entry.origin === 'made' && entry.createdAt >= mountedAt && !seen.has(entry.explainerId);
    const existing = byId.get(entry.explainerId);
    if (existing) {
      existing.title = entry.title;
      existing.kind = entry.kind;
      if (isFresh) existing.fresh = true;
    } else {
      byId.set(entry.explainerId, {
        explainerId: entry.explainerId,
        title: entry.title,
        kind: entry.kind,
        fresh: isFresh,
      });
    }
  }
  return [...byId.values()];
}

export function useTrail(conversationId: string | null, revision: number): Trail {
  const mountedAtRef = useRef(Math.floor(Date.now() / 1000));
  const [entries, setEntries] = useState<TrailEntry[]>([]);
  const [seen, setSeen] = useState<Set<string>>(() => new Set());

  useEffect(() => {
    if (!conversationId) {
      setEntries([]);
      return;
    }
    let stale = false;
    Promise.resolve(call<TrailEntry[]>('list_conversation_trail', { conversationId })).then(
      (list) => {
        if (!stale && Array.isArray(list)) {
          setEntries([...list].sort((a, b) => a.seq - b.seq));
        }
      },
      () => {
        // Keep the entries we already have on a failed fetch.
      },
    );
    return () => {
      stale = true;
    };
  }, [conversationId, revision]);

  const markSeen = useCallback((explainerId: string) => {
    setSeen((prev) => {
      if (prev.has(explainerId)) return prev;
      const next = new Set(prev);
      next.add(explainerId);
      return next;
    });
  }, []);

  const items = useMemo(() => buildTrailItems(entries, mountedAtRef.current, seen), [entries, seen]);

  const step = useCallback(
    (currentId: string | null, by: 1 | -1): string | null => {
      if (items.length === 0) return null;
      const idx = currentId ? items.findIndex((item) => item.explainerId === currentId) : -1;
      if (idx === -1) return by === -1 ? (items[items.length - 1]?.explainerId ?? null) : null;
      return items[idx + by]?.explainerId ?? null;
    },
    [items],
  );

  const entryFor = useCallback(
    (messageId: string, explainerId: string, nth: number) => findTrailEntry(entries, messageId, explainerId, nth),
    [entries],
  );

  return { entries, items, markSeen, step, entryFor };
}
