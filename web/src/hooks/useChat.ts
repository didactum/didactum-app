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

export interface QueuedFollowUp {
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

const SETTLE_TRIES = 6;
const SETTLE_WAIT_MS = 300;
const STOP_GRACE_MS = 2000;
export const ATTACHMENT_ONLY_PROMPT = PRODUCT.modes.includes('study')
  ? 'Turn these notes, snapshot, or worksheet into an interactive lesson and playable practice workbench.'
  : 'Summarize the attached files.';

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/** Streamed text not yet rendered, per conversation. */
interface PendingDeltas {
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

/** `reduceTurn` over the buffered deltas, as if each had arrived alone. */
function withDeltas(all: Record<string, LiveTurn>, pending: Map<string, PendingDeltas>): Record<string, LiveTurn> {
  const next = { ...all };
  for (const [conversationId, { thinking, text }] of pending) {
    let turn = next[conversationId] ?? newTurn();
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
  const [queued, setQueued] = useState<QueuedFollowUp | null>(null);
  const [focusRequest, setFocusRequest] = useState(0);

  const activeRef = useRef(activeId);
  const turnsRef = useRef(turns);
  const queuedRef = useRef(queued);
  const conversationsRef = useRef(conversations);
  const sendRef = useRef<(text: string, options?: SendOptions) => Promise<void>>(async () => {});
  const creating = useRef<Promise<string> | null>(null);
  const settling = useRef(new Set<string>());
  activeRef.current = activeId;
  queuedRef.current = queued;
  conversationsRef.current = conversations;
  const aiReadyRef = useRef(aiReady);
  aiReadyRef.current = aiReady;
  // Deltas arrive 60-150+ times a second; they render once per frame, never one by one.
  const pendingDeltas = useRef(new Map<string, PendingDeltas>());
  /** Conversations whose turn was dropped (done, stopped, deleted): a late delta must not reopen one. */
  const closedTurns = useRef(new Set<string>());
  const cancelFrame = useRef<(() => void) | null>(null);

  /** Every change to the turns lands buffered deltas first, so nothing renders out of order. */
  const patchTurns = useCallback((update: (all: Record<string, LiveTurn>) => Record<string, LiveTurn>) => {
    cancelFrame.current?.();
    cancelFrame.current = null;
    const current = pendingDeltas.current.size ? withDeltas(turnsRef.current, pendingDeltas.current) : turnsRef.current;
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
      stopTimersRef.current.clear();
    };
  }, []);

  const dropTurn = useCallback(
    (id: string) => {
      closedTurns.current.add(id);
      pendingDeltas.current.delete(id);
      patchTurns((all) => {
        const next = { ...all };
        delete next[id];
        return next;
      });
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
            if (!turnActive(turnsRef.current[id])) setMessages((all) => ({ ...all, [id]: list }));
          },
          (error) => notify(errorText(error), 'bad'),
        ),
      );
    }
    await Promise.all(tasks);
  }, [refreshConversations]);

  /** After dropped events: a turn the backend already finished (reply persisted) is swapped for it. */
  const resync = useCallback(async () => {
    await refresh();
    for (const [id, turn] of Object.entries(turnsRef.current)) {
      if (!turnActive(turn)) continue;
      try {
        const list = await call<ChatMessage[]>('list_messages', { conversationId: id });
        if (!mountedRef.current || !turnActive(turnsRef.current[id])) continue;
        if (list[list.length - 1]?.role === 'assistant') {
          setMessages((all) => ({ ...all, [id]: list }));
          if (id === activeRef.current && turn.stageOps?.length) setSettledStage({ id, ops: turn.stageOps });
          dropTurn(id);
        }
      } catch {
        // The streamed turn stays on screen.
      }
    }
  }, [refresh, dropTurn]);

  useEffect(() => {
    if (!seed) return void refreshConversations();
    void seed.then((list) => {
      if (!list) void refreshConversations();
      // A conversation created meanwhile is newer than the snapshot.
      else setConversations((current) => (current.length ? current : list));
    });
  }, [refreshConversations]);

  const clearQueued = useCallback((onlyForId?: string) => {
    if (onlyForId && queuedRef.current?.conversationId !== onlyForId) return;
    queuedRef.current = null;
    setQueued(null);
  }, []);

  const cancelQueued = useCallback(() => clearQueued(), [clearQueued]);

  const flushQueued = useCallback((id: string): boolean => {
    const item = queuedRef.current;
    if (!item || item.conversationId !== id || activeRef.current !== id) return false;
    queuedRef.current = null;
    setQueued(null);
    void sendRef.current(item.text, {
      conversationId: id,
      activeExplainerId: item.activeExplainerId,
      attach: item.attach,
      castDeckMode: item.castDeckMode,
      diagnostic: item.diagnostic,
      sourcePage: item.sourcePage,
      ink: item.ink,
      serviceGuided: item.serviceGuided,
    });
    return true;
  }, []);

  // The tutor turning ready sends whatever was staged while it was down.
  useEffect(() => {
    const id = activeRef.current;
    if (aiReady && id && !turnActive(turnsRef.current[id])) flushQueued(id);
  }, [aiReady, flushQueued, activeId]);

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
      clearQueued();
      if (!id) {
        setFocusRequest((n) => n + 1);
        return;
      }
      // A running turn already holds the newest view of this conversation.
      if (turnActive(turnsRef.current[id])) return;
      try {
        const list = await call<ChatMessage[]>('list_messages', { conversationId: id });
        setMessages((all) => ({ ...all, [id]: list }));
      } catch (error) {
        notify(errorText(error), 'bad');
      }
    },
    [clearQueued],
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
      if (settling.current.has(id)) return;
      settling.current.add(id);
      const turn = turnsRef.current[id];
      try {
        for (let attempt = 0; attempt < SETTLE_TRIES; attempt++) {
          if (!mountedRef.current) return;
          if (turnsRef.current[id] && turnActive(turnsRef.current[id])) return;
          const list = await call<ChatMessage[]>('list_messages', { conversationId: id });
          if (!mountedRef.current) return;
          // `done` can arrive just before the reply is written.
          const lastMsg = list[list.length - 1];
          const settledTurn = turnsRef.current[id];
          if (lastMsg?.role === 'assistant' && settledTurn && !turnActive(settledTurn)) {
            setMessages((all) => ({ ...all, [id]: list }));
            const keepStage =
              id === activeRef.current &&
              Boolean(settledTurn.stageOps?.length) &&
              settledTurn.stageOps![0] !== dismissedStageRef.current;
            if (keepStage) {
              setSettledStage({ id, ops: settledTurn.stageOps! });
              // Carry an unrevealed prediction/lie hold onto the settled message only while its board remains active.
              if (settledTurn.betGateActive && !settledTurn.betGateRevealed) {
                setHeldBetMessages((all) => ({ ...all, [id]: lastMsg.id }));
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
          if (turn?.status !== 'done') return;
          await wait(SETTLE_WAIT_MS);
        }
      } catch {
        // The streamed reply stays on screen.
      } finally {
        settling.current.delete(id);
        if (mountedRef.current) void refreshConversations();
      }
    },
    [dropTurn, patchTurns, refreshConversations],
  );

  const handleEvent = useCallback(
    (raw: unknown): TutorEvent | null => {
      const event = normalizeTutorEvent(raw);
      if (!event) return null;
      const id = event.conversationId;
      if (event.type === 'thinking_delta' || event.type === 'text_delta') {
        const current = turnsRef.current[id];
        if (current ? !turnActive(current) : closedTurns.current.has(id)) return event;
        const pending = pendingDeltas.current.get(id) ?? { thinking: '', text: '' };
        if (event.type === 'thinking_delta') pending.thinking += event.delta;
        else pending.text += event.delta;
        pendingDeltas.current.set(id, pending);
        cancelFrame.current ??= scheduleFrame(() => {
          cancelFrame.current = null;
          flushDeltas();
        });
        return event;
      }
      // Structural events see every character that came before them.
      flushDeltas();
      const current = turnsRef.current[id];
      const ending = event.type === 'done' || event.type === 'error';
      // Only new content opens a turn: a late notice after `done` must not look like a reply in progress.
      const opens = event.type === 'tool_started' || event.type === 'stage_ops' || event.type === 'drafting';
      if (!current && !opens) return event;
      if (opens) closedTurns.current.delete(id);
      if (event.type === 'stage_ops') setRpcStageOps([]);
      patchTurns((all) => ({ ...all, [id]: reduceTurn(all[id] ?? newTurn(), event) }));
      // A reply that starts a build and draws nothing leaves the board of an earlier reply behind.
      if (event.type === 'tool_finished' && event.record.build && !turnsRef.current[id]?.stageOps?.length) {
        setSettledStage((held) => (held?.id === id ? null : held));
      }
      if (ending) {
        const nextStatus = turnsRef.current[id]?.status;
        if (nextStatus === 'done' || nextStatus === 'stopped') {
          if (!flushQueued(id)) void settle(id);
        } else {
          clearQueued(id);
          void settle(id);
        }
      }
      return event;
    },
    [clearQueued, flushDeltas, flushQueued, patchTurns, settle],
  );

  const send = useCallback(
    async (text: string, options: SendOptions = {}) => {
      const ready = options.fromComposer
        ? attachments.flatMap((a) => (a.record ? [a.record] : []))
        : (options.attach ?? []);
      const content = text.trim() || (ready.length ? ATTACHMENT_ONLY_PROMPT : '');
      if (!content) return;

      let id: string;
      const knownId = options.conversationId ?? activeRef.current;
      if (knownId) {
        id = knownId;
      } else {
        try {
          id = await ensureConversation();
        } catch (error) {
          notify(errorText(error), 'bad');
          return;
        }
      }
      // With no tutor running a question waits in the queued chip and goes out the moment one is ready.
      if (!aiReadyRef.current || turnActive(turnsRef.current[id])) {
        const next: QueuedFollowUp = {
          conversationId: id,
          text: content,
          activeExplainerId: options.activeExplainerId,
          attach: ready,
          castDeckMode: options.castDeckMode,
          diagnostic: options.diagnostic,
          sourcePage: options.sourcePage,
          ink: options.ink,
          serviceGuided: options.serviceGuided,
        };
        queuedRef.current = next;
        setQueued(next);
        if (options.fromComposer) {
          setDraft('');
          setAttachments([]);
        }
        return;
      }

      const previous = turnsRef.current[id];
      const optimistic = localMessage(id, 'user', content, { attachments: ready });
      setMessages((all) => {
        const list = [...(all[id] ?? [])];
        // A reply that was never persisted (stopped or failed) stays in the transcript.
        if (previous && (previous.text || previous.tools.length)) {
          list.push(
            localMessage(id, 'assistant', previous.text, {
              reasoning: previous.thinking || null,
              toolCalls: previous.tools,
            }),
          );
        }
        return { ...all, [id]: [...list, optimistic] };
      });
      const stageFocus = stageFocusFor(options.activeExplainerId);
      const producers = producersFor(id);
      closedTurns.current.delete(id);
      setHeldBetMessages((all) => {
        if (!(id in all)) return all;
        const next = { ...all };
        delete next[id];
        return next;
      });
      patchTurns((all) => ({ ...all, [id]: newTurn() }));
      if (options.fromComposer) {
        setDraft('');
        setAttachments([]);
      }

      try {
        const { userMessage } = await call<{ userMessage: ChatMessage }>('send_chat_message', {
          conversationId: id,
          content,
          attachmentIds: ready.map((a) => a.id),
          activeExplainerId: options.activeExplainerId ?? undefined,
          ...(options.castDeckMode ? { castDeckMode: true } : {}),
          ...(options.diagnostic ? { diagnostic: options.diagnostic } : {}),
          ...(stageFocus ? { stageFocus } : {}),
          ...(options.sourcePage ? { sourcePage: options.sourcePage } : {}),
          ...(options.ink ? { ink: options.ink } : {}),
          ...(options.serviceGuided ? { serviceGuided: true } : {}),
          ...(producers.length ? { producers } : {}),
        });
        setMessages((all) => ({
          ...all,
          [id]: (all[id] ?? []).map((m) => (m.id === optimistic.id ? userMessage : m)),
        }));
      } catch (error) {
        patchTurns((all) => ({ ...all, [id]: { ...(all[id] ?? newTurn()), status: 'error', error: errorText(error) } }));
      }
    },
    [attachments, ensureConversation, patchTurns],
  );
  sendRef.current = send;

  const continueArc = useCallback(
    async (conversationId: string, activeExplainerId?: string | null): Promise<boolean> => {
      if (!conversationId || !aiReadyRef.current || turnActive(turnsRef.current[conversationId])) {
        return false;
      }
      closedTurns.current.delete(conversationId);
      try {
        const reply = await call<{ continued?: boolean } | null>('send_chat_message', {
          conversationId,
          content: '',
          continueArc: true,
          activeExplainerId: activeExplainerId ?? undefined,
        });
        if (!mountedRef.current || reply?.continued === false) {
          return false;
        }
        const existing = turnsRef.current[conversationId];
        if (!closedTurns.current.has(conversationId) && !turnActive(existing)) {
          if (existing && (existing.text || existing.tools.length)) {
            setMessages((all) => ({
              ...all,
              [conversationId]: [
                ...(all[conversationId] ?? []),
                localMessage(conversationId, 'assistant', existing.text, {
                  reasoning: existing.thinking || null,
                  toolCalls: existing.tools,
                }),
              ],
            }));
          }
          patchTurns((all) => (turnActive(all[conversationId]) ? all : { ...all, [conversationId]: newTurn() }));
        }
        return true;
      } catch (error) {
        notify(errorText(error), 'bad');
        return false;
      }
    },
    [patchTurns],
  );

  /** Asks the last question again, with its attachments. */
  const retry = useCallback(
    (activeExplainerId?: string | null, sourcePage?: SourcePage) => {
      const id = activeRef.current;
      const last = id ? [...(messages[id] ?? [])].reverse().find((m) => m.role === 'user') : undefined;
      if (!id || !last) return;
      // A message the backend never took would otherwise show twice.
      if (last.id.startsWith('local-')) {
        setMessages((all) => ({ ...all, [id]: (all[id] ?? []).filter((m) => m.id !== last.id) }));
      }
      void send(last.content, { activeExplainerId, attach: last.attachments, sourcePage });
    },
    [messages, send],
  );

  const stop = useCallback(async () => {
    const id = activeRef.current;
    const prevStatus = id ? turnsRef.current[id]?.status : undefined;
    if (!id || !turnActive(turnsRef.current[id])) return;
    patchTurns((all) => ({ ...all, [id]: { ...all[id]!, status: 'stopping' } }));
    const finish = () => {
      if (!mountedRef.current || turnsRef.current[id]?.status !== 'stopping') return;
      patchTurns((all) => ({ ...all, [id]: { ...all[id]!, status: 'stopped' } }));
      if (!flushQueued(id)) void settle(id);
    };
    try {
      const { stopped } = await call<{ stopped: boolean }>('stop_chat_generation', { conversationId: id });
      if (!mountedRef.current) return;
      if (!stopped) finish();
      else {
        const timer = setTimeout(() => {
          stopTimersRef.current.delete(timer);
          finish();
        }, STOP_GRACE_MS);
        stopTimersRef.current.add(timer);
      }
    } catch (error) {
      if (mountedRef.current && turnsRef.current[id]?.status === 'stopping') {
        patchTurns((all) => ({
          ...all,
          [id]: { ...all[id]!, status: prevStatus && prevStatus !== 'stopping' ? prevStatus : 'streaming' },
        }));
      }
      notify(errorText(error), 'bad');
    }
  }, [flushQueued, patchTurns, settle]);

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
        clearQueued(id);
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
    [clearQueued, dropTurn, refreshConversations, restore, select],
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

  const activeTurn = activeId ? turns[activeId] : undefined;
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
    messages: activeId ? (messages[activeId] ?? []) : [],
    turn: activeTurn,
    liveStageOps,
    liveStageSource,
    heldBetMessageId: activeId && liveStageOps.length > 0 ? (heldBetMessages[activeId] ?? null) : null,
    draft,
    setDraft,
    attachments,
    queued: activeId && queued?.conversationId === activeId ? queued : null,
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
  | 'queued'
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
  queued?: QueuedFollowUp | null;
  cancelQueued?: () => void;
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
