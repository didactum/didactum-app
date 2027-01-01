import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { PRODUCT } from '../brand.generated';
import { t } from '../i18n';
import { call, errorText } from '../api';
import { notify } from '../components/ui';
import { stageFocusFor } from '../lib/stageFocus';
import { adoptVisuals, producersFor } from '../lib/visuals';
import { attachmentProblem, mimeTypeOf, toBase64 } from '../lib/files';
import { type LiveTurn, newTurn, normalizeTutorEvent, reduceTurn, type TutorEvent, turnActive } from '../lib/stream';
import type { SourcePage } from '../lib/stageFocus';
import type { AttachmentRecord, ChatMessage, Conversation } from '../types';

export interface PendingAttachment {
  key: string;
  filename: string;
  record: AttachmentRecord | null;
}

/** A message waiting for the reply before it, or for a model. They go out in order. */
export interface QueuedFollowUp {
  turnId: string;
  conversationId: string;
  text: string;
  activeExplainerId?: string | null;
  attach?: AttachmentRecord[];
  castDeckMode?: boolean;
  diagnostic?: string;
  sourcePage?: SourcePage;
  ink?: string;
  serviceGuided?: boolean;
}

interface SendOptions {
  conversationId?: string;
  activeExplainerId?: string | null;
  fromComposer?: boolean;
  attach?: AttachmentRecord[];
  castDeckMode?: boolean;
  /** Sent with the turn, never shown: the page error behind an Auto-Fix request. */
  diagnostic?: string;
  /** The page on the Stage: the tutor reads it with this turn. */
  sourcePage?: SourcePage;
  /** Optional PNG data URI of freehand ink working on `sourcePage`. */
  ink?: string;
  serviceGuided?: boolean;
}

/** What one turn asks the host, kept so that it can be asked again. */
interface Request {
  content: string;
  options: SendOptions;
  attachments: AttachmentRecord[];
  /** The question as the transcript shows it; none for a step the tutor takes by itself. */
  messageId?: string;
}

/** Where a running turn stands, for the watchdog. Times are `Date.now()`. */
interface Watch {
  conversationId: string;
  started: number;
  /** The last sign of life, a heartbeat included. */
  heard: number;
  /** The last thing worth showing. */
  progressed: number;
  /** The host took the turn: a model is ready and was asked. */
  accepted: boolean;
  output: boolean;
  retried: boolean;
  timer?: ReturnType<typeof setTimeout>;
}

const MODEL_WAIT_MS = 90_000;
const FIRST_SIGN_MS = 15_000;
const STALL_MS = 20_000;
/** Longer than the host lets a model work with nothing to show. */
const NO_PROGRESS_MS = 11 * 60_000;
/** A timer this late means the Mac slept, not that the model did. */
const OVERSLEPT_MS = 5_000;
/** A send slower than this is waiting for a model. */
const SEND_IS_SLOW_MS = 800;

const SETTLE_TRIES = 6;
const SETTLE_WAIT_MS = 300;
const STOP_GRACE_MS = 2000;
export const ATTACHMENT_ONLY_PROMPT = PRODUCT.modes.includes('study')
  ? 'Turn these notes, snapshot, or worksheet into an interactive lesson and playable practice workbench.'
  : 'Summarize the attached files.';

/** Where a question stands whose conversation could not be made. */
const UNSAVED = '';
const untagged = (conversationId: string) => `untagged:${conversationId}`;

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/** Streamed text not yet rendered, per conversation. */
interface PendingDeltas {
  turnId: string;
  thinking: string;
  text: string;
}

/** Runs `flush` on the next animation frame (a microtask without one); returns a canceller. */
function scheduleFrame(flush: () => void): () => void {
  if (typeof requestAnimationFrame === 'function') {
    const handle = requestAnimationFrame(flush);
    return () => cancelAnimationFrame(handle);
  }
  let live = true;
  queueMicrotask(() => live && flush());
  return () => {
    live = false;
  };
}

/** The reply to `turn`, if the saved conversation ends in one. */
function savedReply(list: ChatMessage[], turn: LiveTurn): ChatMessage | undefined {
  const last = list[list.length - 1];
  return last?.role === 'assistant' && last.id !== turn.baselineMessageId ? last : undefined;
}

/** `reduceTurn` over the buffered deltas, as if each had arrived alone. */
function withDeltas(
  all: Record<string, LiveTurn>,
  pending: Map<string, PendingDeltas>,
  saved: Map<string, string | undefined>,
): Record<string, LiveTurn> {
  const next = { ...all };
  for (const [conversationId, { turnId, thinking, text }] of pending) {
    let turn = next[conversationId] ?? { ...newTurn(turnId), baselineMessageId: saved.get(conversationId) };
    if (thinking) turn = reduceTurn(turn, { conversationId, type: 'thinking_delta', delta: thinking });
    if (text) turn = reduceTurn(turn, { conversationId, type: 'text_delta', delta: text });
    next[conversationId] = turn;
  }
  pending.clear();
  return next;
}

const localMessage = (conversationId: string, role: string, content: string, extra: Partial<ChatMessage> = {}): ChatMessage => ({
  id: `local-${crypto.randomUUID()}`,
  conversationId,
  role,
  content,
  reasoning: null,
  toolCalls: [],
  attachments: [],
  createdAt: Math.floor(Date.now() / 1000),
  ...extra,
});

const NO_OPS: Record<string, unknown>[] = [];

/** `tutorName` is only copy (`Qwen4 is still answering`); it never reaches the backend. */
export function useChat(_tutorName = t('ai.tutor'), aiReady = true, seed?: Promise<Conversation[] | undefined>) {
  const [conversations, setConversations] = useState<Conversation[]>([]);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [messages, setMessages] = useState<Record<string, ChatMessage[]>>({});
  const [turns, setTurns] = useState<Record<string, LiveTurn>>({});
  const [heldBetMessages, setHeldBetMessages] = useState<Record<string, string>>({});
  const [rpcStageOps, setRpcStageOps] = useState<Record<string, unknown>[]>([]);
  // A board outlives its turn: the learner is still answering it when the reply is saved.
  const [settledStage, setSettledStage] = useState<{ id: string; ops: Record<string, unknown>[] } | null>(null);
  const [dismissedStage, setDismissedStage] = useState<Record<string, unknown> | null>(null);
  const dismissedStageRef = useRef<Record<string, unknown> | null>(null);
  dismissedStageRef.current = dismissedStage;
  const liveStageHead = useRef<Record<string, unknown> | undefined>(undefined);
  const [draft, setDraft] = useState('');
  const [attachments, setAttachments] = useState<PendingAttachment[]>([]);
  const [queue, setQueue] = useState<QueuedFollowUp[]>([]);
  const [focusRequest, setFocusRequest] = useState(0);

  const activeRef = useRef(activeId);
  const turnsRef = useRef(turns);
  const queueRef = useRef(queue);
  const conversationsRef = useRef(conversations);
  const sendRef = useRef<(text: string, options?: SendOptions, ahead?: boolean) => Promise<void>>(async () => {});
  const flushRef = useRef<(id: string) => boolean>(() => false);
  const creating = useRef<Promise<string> | null>(null);
  const settling = useRef(new Set<string>());
  activeRef.current = activeId;
  queueRef.current = queue;
  conversationsRef.current = conversations;
  const aiReadyRef = useRef(aiReady);
  aiReadyRef.current = aiReady;
  // Deltas arrive 60-150+ times a second; they render once per frame, never one by one.
  const pendingDeltas = useRef(new Map<string, PendingDeltas>());
  const watches = useRef(new Map<string, Watch>());
  const requests = useRef(new Map<string, Request>());
  /** Turns that are over (done, stopped, replaced, deleted): a late event must not reopen or end another. */
  const closedTurns = useRef(new Set<string>());
  const cancelFrame = useRef<(() => void) | null>(null);
  /** The newest message known to be saved, per conversation. */
  const lastSaved = useRef(new Map<string, string | undefined>());

  /** Shows a conversation as it is saved. */
  const showSaved = useCallback((id: string, list: ChatMessage[]) => {
    lastSaved.current.set(id, list[list.length - 1]?.id);
    setMessages((all) => ({ ...all, [id]: list }));
  }, []);

  /** Every change to the turns lands buffered deltas first, so nothing renders out of order. */
  const patchTurns = useCallback((update: (all: Record<string, LiveTurn>) => Record<string, LiveTurn>) => {
    cancelFrame.current?.();
    cancelFrame.current = null;
    const current = pendingDeltas.current.size ? withDeltas(turnsRef.current, pendingDeltas.current, lastSaved.current) : turnsRef.current;
    turnsRef.current = update(current);
    setTurns(turnsRef.current);
  }, []);

  const flushDeltas = useCallback(() => {
    if (pendingDeltas.current.size) patchTurns((all) => all);
  }, [patchTurns]);

  const mountedRef = useRef(true);
  const stopTimersRef = useRef<Set<ReturnType<typeof setTimeout>>>(new Set());

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      cancelFrame.current?.();
      cancelFrame.current = null;
      for (const timer of stopTimersRef.current) clearTimeout(timer);
      for (const watch of watches.current.values()) clearTimeout(watch.timer);
      watches.current.clear();
      stopTimersRef.current.clear();
    };
  }, []);

  const unwatch = useCallback((turnId: string) => {
    clearTimeout(watches.current.get(turnId)?.timer);
    watches.current.delete(turnId);
  }, []);

  const dropTurn = useCallback(
    (id: string) => {
      const turnId = turnsRef.current[id]?.turnId;
      closedTurns.current.add(untagged(id));
      if (turnId) {
        closedTurns.current.add(turnId);
        requests.current.delete(turnId);
        unwatch(turnId);
      }
      pendingDeltas.current.delete(id);
      patchTurns((all) => {
        const next = { ...all };
        delete next[id];
        return next;
      });
    },
    [patchTurns, unwatch],
  );

  /** Changes a turn only while it is still that conversation's running one. */
  const patchRunning = useCallback(
    (id: string, turnId: string, change: Partial<LiveTurn>): boolean => {
      const turn = turnsRef.current[id];
      if (turn?.turnId !== turnId || !turnActive(turn)) return false;
      patchTurns((all) => ({ ...all, [id]: { ...all[id]!, ...change } }));
      return true;
    },
    [patchTurns],
  );

  const conversationsSeq = useRef(0);
  const refreshConversations = useCallback(async () => {
    const seq = ++conversationsSeq.current;
    try {
      const list = await call<Conversation[]>('list_conversations');
      if (seq === conversationsSeq.current) setConversations(list);
    } catch (error) {
      notify(errorText(error), 'bad');
    }
  }, []);

  /** Reloads the conversation list and, when idle, the active conversation's persisted messages. */
  const refresh = useCallback(async () => {
    const id = activeRef.current;
    const tasks: Promise<unknown>[] = [refreshConversations()];
    if (id && !turnActive(turnsRef.current[id])) {
      tasks.push(
        call<ChatMessage[]>('list_messages', { conversationId: id }).then(
          (list) => {
            if (!turnActive(turnsRef.current[id])) showSaved(id, list);
          },
          (error) => notify(errorText(error), 'bad'),
        ),
      );
    }
    await Promise.all(tasks);
  }, [refreshConversations, showSaved]);

  /** After dropped events: a turn the backend already finished (reply persisted) is swapped for it. */
  const resync = useCallback(async () => {
    await refresh();
    for (const [id, turn] of Object.entries(turnsRef.current)) {
      // A turn on its way to the host is not there to ask about yet.
      if (!turnActive(turn) || watches.current.get(turn.turnId)?.accepted === false) continue;
      try {
        // Asked first: a turn that ends in between has its reply in the list.
        const host = await call<{ active?: boolean } | null>('chat_turn_active', { conversationId: id });
        if (host?.active === true) continue;
        const list = await call<ChatMessage[]>('list_messages', { conversationId: id });
        const now = turnsRef.current[id];
        if (!mountedRef.current || now?.turnId !== turn.turnId || !turnActive(now)) continue;
        // A reply cut short by a failure is saved too.
        if (savedReply(list, now)) {
          showSaved(id, list);
          if (id === activeRef.current && turn.stageOps?.length) setSettledStage({ id, ops: turn.stageOps });
          dropTurn(id);
          flushRef.current(id);
        } else if (host?.active === false && now.status !== 'stopping') {
          patchRunning(id, turn.turnId, { status: 'error', error: t('chat.stalled') });
          unwatch(turn.turnId);
        }
      } catch {
        // The streamed turn stays on screen.
      }
    }
  }, [refresh, dropTurn, patchRunning, showSaved, unwatch]);

  useEffect(() => {
    if (!seed) return void refreshConversations();
    void seed.then((list) => {
      if (!list) void refreshConversations();
      // A conversation created meanwhile is newer than the snapshot.
      else setConversations((current) => (current.length ? current : list));
    });
  }, [refreshConversations]);

  const changeQueue = useCallback((next: QueuedFollowUp[]) => {
    queueRef.current = next;
    setQueue(next);
  }, []);

  /** Takes back one waiting message, or all of the open conversation's. */
  const cancelQueued = useCallback(
    (turnId?: string) =>
      changeQueue(queueRef.current.filter((item) => (turnId ? item.turnId !== turnId : item.conversationId !== activeRef.current))),
    [changeQueue],
  );

  /** Sends the conversation's next waiting message, if it can be answered now. */
  const flushQueued = useCallback(
    (id: string): boolean => {
      const item = queueRef.current.find((q) => q.conversationId === id);
      if (!item || !aiReadyRef.current || turnActive(turnsRef.current[id])) return false;
      changeQueue(queueRef.current.filter((q) => q !== item));
      const { turnId: _turnId, text, ...options } = item;
      void sendRef.current(text, options, true);
      return true;
    },
    [changeQueue],
  );
  flushRef.current = flushQueued;

  // The tutor turning ready sends whatever was staged while it was down.
  useEffect(() => {
    if (!aiReady) return;
    for (const id of new Set(queueRef.current.map((item) => item.conversationId))) flushQueued(id);
  }, [aiReady, flushQueued]);

  const select = useCallback(
    async (id: string | null) => {
      const prevId = activeRef.current;
      creating.current = null;
      activeRef.current = id;
      setActiveId(id);
      setAttachments([]);
      setRpcStageOps([]);
      setSettledStage(null);
      setHeldBetMessages((all) => {
        let next: Record<string, string> | null = null;
        for (const key of [prevId, id]) {
          if (key && key in all && !turnActive(turnsRef.current[key])) {
            next ??= { ...all };
            delete next[key];
          }
        }
        return next ?? all;
      });
      if (turnsRef.current[UNSAVED]) {
        dropTurn(UNSAVED);
        setMessages((all) => ({ ...all, [UNSAVED]: [] }));
      }
      if (!id) {
        setFocusRequest((n) => n + 1);
        return;
      }
      // A running turn already holds the newest view of this conversation.
      if (turnActive(turnsRef.current[id])) return;
      try {
        showSaved(id, await call<ChatMessage[]>('list_messages', { conversationId: id }));
      } catch (error) {
        notify(errorText(error), 'bad');
      }
    },
    [dropTurn, showSaved],
  );

  /** The conversation to write into, created on first use so no empty chats pile up. */
  const ensureConversation = useCallback((): Promise<string> => {
    if (activeRef.current) return Promise.resolve(activeRef.current);
    creating.current ??= call<Conversation>('create_conversation').then(
      (conversation) => {
        activeRef.current = conversation.id;
        adoptVisuals(conversation.id);
        setActiveId(conversation.id);
        setConversations((all) => [conversation, ...all]);
        setMessages((all) => ({ ...all, [conversation.id]: [] }));
        return conversation.id;
      },
      (error) => {
        creating.current = null;
        throw error;
      },
    );
    return creating.current;
  }, []);

  /** Swaps the streamed turn for what the backend persisted. */
  const settle = useCallback(
    async (id: string) => {
      const turn = turnsRef.current[id];
      if (!id || !turn || settling.current.has(turn.turnId)) return;
      const { turnId } = turn;
      settling.current.add(turnId);
      try {
        for (let attempt = 0; attempt < SETTLE_TRIES; attempt++) {
          if (!mountedRef.current) return;
          if (turnsRef.current[id]?.turnId !== turnId) return;
          const list = await call<ChatMessage[]>('list_messages', { conversationId: id });
          if (!mountedRef.current) return;
          // `done` can arrive just before the reply is written.
          const settledTurn = turnsRef.current[id];
          if (settledTurn?.turnId !== turnId) return;
          const reply = savedReply(list, settledTurn);
          if (reply && !turnActive(settledTurn)) {
            showSaved(id, list);
            const keepStage =
              id === activeRef.current &&
              Boolean(settledTurn.stageOps?.length) &&
              settledTurn.stageOps![0] !== dismissedStageRef.current;
            if (keepStage) {
              setSettledStage({ id, ops: settledTurn.stageOps! });
              // Carry an unrevealed prediction/lie hold onto the settled message only while its board remains active.
              if (settledTurn.betGateActive && !settledTurn.betGateRevealed) {
                setHeldBetMessages((all) => ({ ...all, [id]: reply.id }));
              }
            } else {
              setHeldBetMessages((all) => {
                if (!(id in all)) return all;
                const next = { ...all };
                delete next[id];
                return next;
              });
            }
            // A failed turn stays for its notice; what it streamed is now in the saved reply.
            if (settledTurn.status !== 'error') dropTurn(id);
            else patchTurns((all) => ({ ...all, [id]: { ...all[id]!, text: '', thinking: '', tools: [] } }));
            return;
          }
          if (turn.status !== 'done') return;
          await wait(SETTLE_WAIT_MS);
        }
      } catch {
        // The streamed reply stays on screen.
      } finally {
        settling.current.delete(turnId);
        if (mountedRef.current) void refreshConversations();
      }
    },
    [dropTurn, patchTurns, refreshConversations, showSaved],
  );

  /** Ends a turn the host will not end: says so, and keeps what was written. */
  const failTurn = useCallback(
    (id: string, turnId: string, error: string) => {
      unwatch(turnId);
      if (!patchRunning(id, turnId, { status: 'error', error, draft: null })) return;
      call('stop_chat_generation', { conversationId: id, turnId }).catch(() => {});
      void settle(id);
    },
    [patchRunning, settle, unwatch],
  );

  /** Ends a turn that was being stopped, and goes on with what waits. */
  const finishStop = useCallback(
    (id: string, turnId: string) => {
      const turn = turnsRef.current[id];
      if (!mountedRef.current || turn?.turnId !== turnId || turn.status !== 'stopping') return;
      unwatch(turnId);
      patchRunning(id, turnId, { status: 'stopped' });
      closedTurns.current.add(turnId);
      if (!flushQueued(id)) void settle(id);
    },
    [flushQueued, patchRunning, settle, unwatch],
  );

  const askAgainRef = useRef<(id: string, turnId: string) => void>(() => {});

  /** No turn runs unwatched: each ends in a reply or in words that say why not. */
  const watch = useCallback(
    (id: string, turnId: string, accepted: boolean, retried = false) => {
      unwatch(turnId);
      const now = Date.now();
      const entry: Watch = { conversationId: id, started: now, heard: now, progressed: now, accepted, output: false, retried };
      watches.current.set(turnId, entry);
      const due = () =>
        entry.accepted
          ? Math.min(entry.heard + (entry.output ? STALL_MS : FIRST_SIGN_MS), entry.progressed + NO_PROGRESS_MS)
          : entry.started + MODEL_WAIT_MS;
      const arm = () => {
        const at = due();
        entry.timer = setTimeout(() => check(at), Math.max(0, at - Date.now()));
      };
      const check = (at: number) => {
        if (watches.current.get(turnId) !== entry) return;
        if (Date.now() - at > OVERSLEPT_MS) {
          entry.started = entry.heard = entry.progressed = Date.now();
          return arm();
        }
        if (due() > Date.now()) return arm();
        if (!entry.accepted) return failTurn(id, turnId, t('chat.modelSlow'));
        if (entry.output) return failTurn(id, turnId, t('chat.stalled'));
        if (entry.retried || !requests.current.has(turnId)) return failTurn(id, turnId, t('chat.noReply'));
        askAgainRef.current(id, turnId);
      };
      arm();
      // The wait for the first sign is shorter than the wait for a model.
      return () => {
        entry.accepted = true;
        entry.heard = entry.progressed = Date.now();
        clearTimeout(entry.timer);
        arm();
      };
    },
    [failTurn, unwatch],
  );

  /** Puts a turn on screen in place of the one before it, whose reply stays in the transcript if it was never saved. */
  const openTurn = useCallback(
    (id: string, turn: LiveTurn, question?: ChatMessage) => {
      const previous = turnsRef.current[id];
      const unsaved = previous && (previous.text || previous.tools.length) ? previous : undefined;
      if (unsaved || question) {
        setMessages((all) => ({
          ...all,
          [id]: [
            ...(all[id] ?? []),
            ...(unsaved
              ? [localMessage(id, 'assistant', unsaved.text, { reasoning: unsaved.thinking || null, toolCalls: unsaved.tools })]
              : []),
            ...(question ? [question] : []),
          ],
        }));
      }
      if (previous) {
        closedTurns.current.add(previous.turnId);
        requests.current.delete(previous.turnId);
        unwatch(previous.turnId);
      }
      pendingDeltas.current.delete(id);
      closedTurns.current.delete(untagged(id));
      patchTurns((all) => ({ ...all, [id]: { ...turn, baselineMessageId: lastSaved.current.get(id) } }));
    },
    [patchTurns, unwatch],
  );

  const handleEvent = useCallback(
    (raw: unknown): TutorEvent | null => {
      const event = normalizeTutorEvent(raw);
      if (!event) return null;
      const id = event.conversationId;
      const running = turnsRef.current[id];
      const turnId = event.turnId ?? running?.turnId ?? pendingDeltas.current.get(id)?.turnId ?? untagged(id);
      // Only new content opens a turn: a late notice after `done` must not look like a reply in progress.
      const opens = event.type === 'tool_started' || event.type === 'stage_ops' || event.type === 'drafting';
      if (opens && turnId === untagged(id)) closedTurns.current.delete(turnId);
      // Another turn's news, or news of one that is over. Only its first work makes a turn the next one.
      if (closedTurns.current.has(turnId)) return event;
      if (running && running.turnId !== turnId && (turnActive(running) || !opens)) return event;

      const seen = watches.current.get(turnId);
      if (seen) {
        seen.heard = Date.now();
        if (event.type !== 'heartbeat') {
          seen.progressed = seen.heard;
          seen.output = true;
        }
      }
      if (event.type === 'heartbeat') return event;

      if (event.type === 'thinking_delta' || event.type === 'text_delta') {
        if (running && !turnActive(running)) return event;
        const pending = pendingDeltas.current.get(id) ?? { turnId, thinking: '', text: '' };
        if (pending.turnId !== turnId) return event;
        if (event.type === 'thinking_delta') pending.thinking += event.delta;
        else pending.text += event.delta;
        pendingDeltas.current.set(id, pending);
        if (!seen) watch(id, turnId, true);
        cancelFrame.current ??= scheduleFrame(() => {
          cancelFrame.current = null;
          flushDeltas();
        });
        return event;
      }
      // Structural events see every character that came before them.
      flushDeltas();
      let current: LiveTurn | undefined = turnsRef.current[id];
      if (!current && !opens) return event;
      if (current && current.turnId !== turnId) {
        if (turnActive(current) || !opens) return event;
        openTurn(id, newTurn(turnId));
        current = turnsRef.current[id];
      }
      if (event.type === 'done' || event.type === 'error') {
        // Given up here, yet the host finished it after all: the reply wins.
        const late = event.type === 'done' && current?.status === 'error';
        if (!current || (!turnActive(current) && !late)) return event;
        unwatch(turnId);
        let next = late ? { ...current, status: 'done' as const, error: null } : reduceTurn(current, event);
        if (event.type === 'done' && event.messageId) {
          lastSaved.current.set(id, event.messageId);
          // The list may have been read between the reply's saving and this news of it.
          if (next.baselineMessageId === event.messageId) next = { ...next, baselineMessageId: undefined };
        }
        patchTurns((all) => ({ ...all, [id]: next }));
        const ended = turnsRef.current[id]?.status;
        // After a failure what waits stays waiting: the person may want to ask again first.
        if (ended === 'error' || !flushQueued(id)) void settle(id);
        return event;
      }
      // Work of a turn that was stopped or given up changes nothing on screen.
      if (current && !turnActive(current)) return event;
      if (event.type === 'stage_ops') setRpcStageOps([]);
      if (!seen && opens) watch(id, turnId, true);
      if (!current) openTurn(id, newTurn(turnId));
      patchTurns((all) => ({ ...all, [id]: reduceTurn(all[id]!, event) }));
      // A reply that starts a build and draws nothing leaves the board of an earlier reply behind.
      if (event.type === 'tool_finished' && event.record.build && !turnsRef.current[id]?.stageOps?.length) {
        setSettledStage((held) => (held?.id === id ? null : held));
      }
      return event;
    },
    [flushDeltas, flushQueued, openTurn, patchTurns, settle, unwatch, watch],
  );

  const releaseBet = useCallback((id: string) => {
    setHeldBetMessages((all) => {
      if (!(id in all)) return all;
      const next = { ...all };
      delete next[id];
      return next;
    });
  }, []);

  /** Hands a turn to the host. False if the host had nothing to go on with. */
  const ask = useCallback(
    async (id: string, turnId: string, request: Request, retried = false): Promise<boolean> => {
      const { content, options, attachments: files, messageId } = request;
      requests.current.set(turnId, request);
      const accepted = watch(id, turnId, false, retried);
      const slow = setTimeout(() => {
        if (turnsRef.current[id]?.status === 'sending') patchRunning(id, turnId, { status: 'waiting_model' });
      }, SEND_IS_SLOW_MS);
      const stageFocus = messageId ? stageFocusFor(options.activeExplainerId) : undefined;
      const producers = messageId ? producersFor(id) : [];
      const saved = messageId && !messageId.startsWith('local-') ? messageId : undefined;
      try {
        const reply = await call<{ userMessage?: ChatMessage; continued?: boolean } | null>('send_chat_message', {
          conversationId: id,
          turnId,
          content,
          ...(messageId ? { attachmentIds: files.map((a) => a.id) } : { continueArc: true }),
          activeExplainerId: options.activeExplainerId ?? undefined,
          ...(saved ? { retryOf: saved } : {}),
          ...(options.castDeckMode ? { castDeckMode: true } : {}),
          ...(options.diagnostic ? { diagnostic: options.diagnostic } : {}),
          ...(stageFocus ? { stageFocus } : {}),
          ...(options.sourcePage ? { sourcePage: options.sourcePage } : {}),
          ...(options.ink ? { ink: options.ink } : {}),
          ...(options.serviceGuided ? { serviceGuided: true } : {}),
          ...(producers.length ? { producers } : {}),
        });
        if (!mountedRef.current) return false;
        const taken = reply?.userMessage;
        if (taken) {
          request.messageId = taken.id;
          const asking = turnsRef.current[id];
          if (asking?.turnId === turnId && turnActive(asking)) {
            lastSaved.current.set(id, taken.id);
            patchRunning(id, turnId, { baselineMessageId: taken.id });
          }
          setMessages((all) => ({ ...all, [id]: (all[id] ?? []).map((m) => (m.id === messageId ? taken : m)) }));
        }
        const turn = turnsRef.current[id];
        if (reply?.continued === false) {
          if (turn?.turnId === turnId) dropTurn(id);
          return false;
        }
        if (turn?.turnId === turnId && turnActive(turn)) {
          if (!watches.current.get(turnId)?.accepted) accepted();
          if (turn.status === 'sending' || turn.status === 'waiting_model') patchRunning(id, turnId, { status: 'thinking' });
        } else if (!turnActive(turn) && turn?.turnId === turnId && turn.status !== 'done') {
          // Stopped or given up while the host was still waiting for a model.
          call('stop_chat_generation', { conversationId: id, turnId }).catch(() => {});
        }
        return true;
      } catch (error) {
        unwatch(turnId);
        // Stopped while it waited for a model: the host kept nothing of it.
        if (turnsRef.current[id]?.status === 'stopping') finishStop(id, turnId);
        else patchRunning(id, turnId, { status: 'error', error: errorText(error) });
        return false;
      } finally {
        clearTimeout(slow);
      }
    },
    [dropTurn, finishStop, patchRunning, unwatch, watch],
  );

  askAgainRef.current = (id, turnId) => {
    const request = requests.current.get(turnId);
    const again = crypto.randomUUID();
    if (!request || !patchRunning(id, turnId, { turnId: again, status: 'retrying' })) return;
    closedTurns.current.add(turnId);
    requests.current.delete(turnId);
    unwatch(turnId);
    requests.current.set(again, request);
    void (async () => {
      // The reply may be there, and only its events were lost.
      const list = await call<ChatMessage[]>('list_messages', { conversationId: id }).catch(() => []);
      const turn = turnsRef.current[id];
      if (turn?.turnId !== again || turn.status !== 'retrying') {
        // Stopped meanwhile: the host still has the turn under its first name.
        call('stop_chat_generation', { conversationId: id, turnId }).catch(() => {});
        return;
      }
      if (savedReply(list, turn)) {
        showSaved(id, list);
        dropTurn(id);
        flushQueued(id);
        return;
      }
      await ask(id, again, request, true);
    })();
  };

  const send = useCallback(
    /** `ahead`: it was asked before what waits now. */
    async (text: string, options: SendOptions = {}, ahead = false) => {
      const ready = options.fromComposer
        ? attachments.flatMap((a) => (a.record ? [a.record] : []))
        : (options.attach ?? []);
      const content = text.trim() || (ready.length ? ATTACHMENT_ONLY_PROMPT : '');
      if (!content) return;
      const turnId = crypto.randomUUID();
      const emptyComposer = () => {
        if (!options.fromComposer) return;
        setDraft('');
        setAttachments([]);
      };

      let id = options.conversationId ?? activeRef.current;
      if (!id) {
        try {
          id = await ensureConversation();
        } catch (error) {
          const question = localMessage(UNSAVED, 'user', content, { attachments: ready });
          openTurn(UNSAVED, { ...newTurn(turnId, 'error'), error: errorText(error) }, question);
          requests.current.set(turnId, { content, options, attachments: ready, messageId: question.id });
          emptyComposer();
          return;
        }
      }
      // With no tutor running a question waits in the queued chip and goes out the moment one is ready.
      // After a failure it goes behind what already waits, which goes on with it.
      const behind = !ahead && queueRef.current.some((item) => item.conversationId === id);
      if (!aiReadyRef.current || turnActive(turnsRef.current[id]) || behind) {
        const { fromComposer: _fromComposer, ...rest } = options;
        const item = { ...rest, turnId, conversationId: id, text: content, attach: ready };
        changeQueue(ahead ? [item, ...queueRef.current] : [...queueRef.current, item]);
        emptyComposer();
        flushQueued(id);
        return;
      }

      const question = localMessage(id, 'user', content, { attachments: ready });
      releaseBet(id);
      openTurn(id, newTurn(turnId, 'sending'), question);
      emptyComposer();
      await ask(id, turnId, { content, options, attachments: ready, messageId: question.id });
    },
    [ask, attachments, changeQueue, ensureConversation, flushQueued, openTurn, releaseBet],
  );
  sendRef.current = send;

  const continueArc = useCallback(
    async (conversationId: string, activeExplainerId?: string | null): Promise<boolean> => {
      if (!conversationId || !aiReadyRef.current || turnActive(turnsRef.current[conversationId])) {
        return false;
      }
      const turnId = crypto.randomUUID();
      openTurn(conversationId, newTurn(turnId, 'sending'));
      return ask(conversationId, turnId, { content: '', options: { activeExplainerId }, attachments: [] });
    },
    [ask, openTurn],
  );

  /** Asks the last question again, with everything that went with it. */
  const retry = useCallback(
    (activeExplainerId?: string | null, sourcePage?: SourcePage): void => {
      const id = activeRef.current ?? UNSAVED;
      const turn = turnsRef.current[id];
      if (turnActive(turn)) return;
      const list = messages[id] ?? [];
      const last = [...list].reverse().find((m) => m.role === 'user');
      const held = turn && requests.current.get(turn.turnId);
      // A step the tutor took by itself has no question to repeat.
      if (held && !held.messageId) {
        void continueArc(id, held.options.activeExplainerId);
        return;
      }
      if (!last) return;
      const options: SendOptions = {
        ...(held?.messageId === last.id ? held.options : {}),
        fromComposer: false,
        attach: last.attachments,
        ...(activeExplainerId !== undefined ? { activeExplainerId } : {}),
        ...(sourcePage ? { sourcePage } : {}),
      };
      const unanswered = list[list.length - 1] === last && !turn?.text && !turn?.tools.length;
      if (id && unanswered && aiReadyRef.current && !last.id.startsWith('local-')) {
        const turnId = crypto.randomUUID();
        openTurn(id, newTurn(turnId, 'sending'));
        void ask(id, turnId, { content: last.content, options, attachments: last.attachments, messageId: last.id });
        return;
      }
      // A message the backend never took would otherwise show twice.
      if (last.id.startsWith('local-')) {
        setMessages((all) => ({ ...all, [id]: (all[id] ?? []).filter((m) => m.id !== last.id) }));
      }
      if (!id) dropTurn(UNSAVED);
      void send(last.content, options, true);
    },
    [ask, continueArc, dropTurn, messages, openTurn, send],
  );

  const stop = useCallback(async () => {
    const id = activeRef.current;
    const turn = id ? turnsRef.current[id] : undefined;
    if (!id || !turn || !turnActive(turn)) return;
    const { turnId } = turn;
    const before = turn.status === 'stopping' ? 'streaming' : turn.status;
    patchRunning(id, turnId, { status: 'stopping' });
    try {
      const { stopped } = await call<{ stopped: boolean }>('stop_chat_generation', { conversationId: id, turnId });
      if (!mountedRef.current) return;
      if (!stopped) finishStop(id, turnId);
      else {
        const timer = setTimeout(() => {
          stopTimersRef.current.delete(timer);
          finishStop(id, turnId);
        }, STOP_GRACE_MS);
        stopTimersRef.current.add(timer);
      }
    } catch (error) {
      if (mountedRef.current && turnsRef.current[id]?.status === 'stopping') patchRunning(id, turnId, { status: before });
      notify(errorText(error), 'bad');
    }
  }, [finishStop, patchRunning]);

  const restore = useCallback(
    async (id: string, selectAfter = false) => {
      try {
        await call<Conversation>('restore_conversation', { id });
        await refreshConversations();
        if (selectAfter && !activeRef.current) await select(id);
      } catch (error) {
        notify(errorText(error), 'bad');
      }
    },
    [refreshConversations, select],
  );

  const remove = useCallback(
    async (id: string) => {
      try {
        const title = conversationsRef.current.find((c) => c.id === id)?.title;
        const wasActive = activeRef.current === id;
        changeQueue(queueRef.current.filter((item) => item.conversationId !== id));
        if (turnActive(turnsRef.current[id])) await call('stop_chat_generation', { conversationId: id });
        await call('delete_conversation', { id });
        dropTurn(id);
        setHeldBetMessages((all) => {
          if (!(id in all)) return all;
          const next = { ...all };
          delete next[id];
          return next;
        });
        if (wasActive) await select(null);
        await refreshConversations();
        notify(title ? t('trash.deleted', { title }) : t('trash.deletedChat'), 'note', [
          { label: t('common.undo'), run: () => void restore(id, wasActive) },
        ]);
      } catch (error) {
        notify(errorText(error), 'bad');
      }
    },
    [changeQueue, dropTurn, refreshConversations, restore, select],
  );

  const addFiles = useCallback(
    async (files: Iterable<File>) => {
      for (const file of files) {
        const problem = attachmentProblem(file);
        if (problem) {
          notify(problem, 'bad');
          continue;
        }
        const key = crypto.randomUUID();
        setAttachments((all) => [...all, { key, filename: file.name, record: null }]);
        try {
          const conversationId = await ensureConversation();
          const record = await call<AttachmentRecord>('upload_attachment', {
            conversationId,
            filename: file.name,
            mimeType: mimeTypeOf(file),
            dataBase64: await toBase64(file),
          });
          setAttachments((all) => all.map((a) => (a.key === key ? { ...a, record } : a)));
        } catch (error) {
          setAttachments((all) => all.filter((a) => a.key !== key));
          notify(t('airdrop.unreadable', { file: file.name, error: errorText(error) }), 'bad');
        }
      }
    },
    [ensureConversation],
  );

  /** Attaches a file the backend announced (AirDrop, Open with), read from disk by the backend. */
  const ingestAirDrop = useCallback(
    async (path: string): Promise<AttachmentRecord> =>
      call<AttachmentRecord>('ingest_airdrop_file', { path, conversationId: await ensureConversation() }),
    [ensureConversation],
  );

  const removeAttachment = useCallback((key: string) => setAttachments((all) => all.filter((a) => a.key !== key)), []);

  const appendAttachment = useCallback((record: AttachmentRecord) => {
    setAttachments((all) => {
      if (all.some((a) => a.record?.id === record.id)) return all;
      return [...all, { key: record.id, filename: record.filename, record }];
    });
  }, []);

  /** Puts a prompt in the composer for the student to read and send. */
  const prefill = useCallback((text: string) => {
    setDraft(text);
    setFocusRequest((n) => n + 1);
  }, []);

  /** Delivers external `stage_rpc` ops directly to the Stage viewer without opening a streaming chat turn (Defect B). */
  const handleStageRpcOps = useCallback((ev: { delta?: Record<string, unknown>; betGate?: boolean }) => {
    if (ev?.delta && typeof ev.delta === 'object') {
      setSettledStage(null);
      setRpcStageOps((prev) => [...prev, ev.delta!]);
    }
  }, []);

  /** Releases held chat prose after a learner commits on a prediction/lie Stage gate or clicks reveal. */
  const revealBetGate = useCallback(
    (conversationId?: string) => {
      const id = conversationId ?? activeRef.current;
      if (!id) return;
      setHeldBetMessages((all) => {
        if (!(id in all)) return all;
        const next = { ...all };
        delete next[id];
        return next;
      });
      patchTurns((all) => {
        const cur = all[id];
        if (!cur || cur.betGateRevealed) return all;
        return { ...all, [id]: { ...cur, betGateRevealed: true } };
      });
    },
    [patchTurns],
  );

  /** The learner opened something else: a finished board gives way and any hold clears. */
  const releaseSettledStage = useCallback(() => {
    setSettledStage(null);
    revealBetGate();
  }, [revealBetGate]);

  /** The learner closed the board, finished or not. */
  const dismissLiveStage = useCallback(() => {
    dismissedStageRef.current = liveStageHead.current ?? null;
    setDismissedStage(dismissedStageRef.current);
    setRpcStageOps([]);
    setSettledStage(null);
    revealBetGate();
  }, [revealBetGate]);

  const activeTurn = turns[activeId ?? UNSAVED] as LiveTurn | undefined;
  const waiting = activeId ? queue.filter((item) => item.conversationId === activeId) : [];
  const turnStageOps = activeTurn?.stageOps?.length
    ? activeTurn.stageOps
    : settledStage && settledStage.id === activeId
      ? settledStage.ops
      : undefined;
  const shownStageOps = turnStageOps ?? rpcStageOps;
  const dismissed = shownStageOps.length > 0 && shownStageOps[0] === dismissedStage;
  const liveStageOps = dismissed ? NO_OPS : shownStageOps;
  const liveStageSource = dismissed ? '' : turnStageOps ? `turn:${activeId}` : rpcStageOps.length ? 'rpc' : '';
  liveStageHead.current = liveStageOps[0];

  return {
    conversations,
    activeId,
    messages: messages[activeId ?? UNSAVED] ?? [],
    turn: activeTurn,
    liveStageOps,
    liveStageSource,
    heldBetMessageId: activeId && liveStageOps.length > 0 ? (heldBetMessages[activeId] ?? null) : null,
    draft,
    setDraft,
    attachments,
    queue: waiting,
    queued: waiting[0] ?? null,
    /** The first message that waits in any conversation, so that a tutor is woken for it. */
    anyQueuedTurnId: queue[0]?.turnId ?? null,
    cancelQueued,
    addFiles,
    ingestAirDrop,
    appendAttachment,
    removeAttachment,
    focusRequest,
    prefill,
    revealBetGate,
    handleStageRpcOps,
    releaseSettledStage,
    dismissLiveStage,
    select,
    send,
    continueArc,
    retry,
    stop,
    remove,
    handleEvent,
    refresh,
    resync,
    refreshConversations,
  };
}

export type Chat = Omit<
  ReturnType<typeof useChat>,
  | 'queue'
  | 'queued'
  | 'anyQueuedTurnId'
  | 'cancelQueued'
  | 'appendAttachment'
  | 'continueArc'
  | 'revealBetGate'
  | 'heldBetMessageId'
  | 'liveStageOps'
  | 'liveStageSource'
  | 'handleStageRpcOps'
  | 'releaseSettledStage'
  | 'dismissLiveStage'
> & {
  queue?: QueuedFollowUp[];
  queued?: QueuedFollowUp | null;
  cancelQueued?: (turnId?: string) => void;
  appendAttachment?: (record: AttachmentRecord) => void;
  continueArc?: (conversationId: string, activeExplainerId?: string | null) => Promise<boolean>;
  revealBetGate?: (conversationId?: string) => void;
  heldBetMessageId?: string | null;
  liveStageOps?: Record<string, unknown>[];
  liveStageSource?: string;
  handleStageRpcOps?: (ev: { delta?: Record<string, unknown>; betGate?: boolean }) => void;
  releaseSettledStage?: () => void;
  dismissLiveStage?: () => void;
};
