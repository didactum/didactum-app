// Tutor stream events -> the turn being rendered.

import type { ToolCallRecord } from '../types';

export type TutorEvent = { conversationId: string; /** Missing only from a host older than this page. */ turnId?: string } & (
  | { type: 'thinking_delta'; delta: string }
  | { type: 'text_delta'; delta: string }
  | { type: 'tool_started'; toolId: string; name: string; kind?: string }
  | { type: 'tool_finished'; record: ToolCallRecord }
  | { type: 'drafting'; draftId: string; tool: string; kind?: string; title?: string; outline?: string[]; items?: number }
  | { type: 'stage_ops'; delta: Record<string, unknown>; betGate?: boolean }
  | { type: 'explainer_updated'; explainerId: string; slug: string; version: number }
  | { type: 'library_changed' }
  | { type: 'heartbeat' }
  | { type: 'done'; messageId: string }
  | { type: 'error'; message: string }
);

/**
 * `TutorStreamEvent` renames its variants but not their fields, so the wire says
 * `conversation_id`; a host that re-serializes in camelCase is accepted too.
 */
export function normalizeTutorEvent(raw: unknown): TutorEvent | null {
  if (!raw || typeof raw !== 'object') return null;
  const event: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(raw)) {
    event[key.replace(/_(\w)/g, (_, c: string) => c.toUpperCase())] = value;
  }
  if (typeof event.type !== 'string' || typeof event.conversationId !== 'string') return null;
  return event as unknown as TutorEvent;
}

export interface ToolActivity {
  id: string;
  name: string;
  kind?: string;
  running: boolean;
  ok: boolean;
  summary: string;
  explainerId: string | null;
  build?: string;
}

const MAKE_KINDS = ['quiz', 'flashcards', 'test', 'notebook', 'slideshow', 'cheatsheet', 'explainer', 'lesson'] as const;

/** Mirrors `artifact_family` in the tutor engine. */
function artifactFamily(tool: { name: string; kind?: string; summary?: string }): string | null {
  if (tool.name !== 'make') return null;
  if (tool.kind) return tool.kind;
  const lower = (tool.summary ?? '').toLowerCase();
  for (const kind of MAKE_KINDS) {
    if (lower.includes(kind)) return kind;
  }
  return 'lesson';
}
const READ_ONLY = new Set(['search_library', 'get_explainer', 'load_skill', 'plan', 'find', 'look', 'read', 'see', 'show', 'wait']);

/** Tools that make or change something and therefore warrant a live draft entry. */
const WRITING_TOOLS = new Set([
  'make',
  'express',
  'record',
  'create_explainer',
  'create_slideshow',
  'create_quiz',
  'create_flashcards',
  'patch_explainer',
  'create_subject',
  'organize_library',
  'link_concepts',
  'log_mastery',
  'save_learner_profile',
  'act',
]);

/** What the learner still has to be told about: a failure no later call made good. */
export function unsavedWork(tools: { name: string; kind?: string; summary?: string; ok: boolean }[]): 'lesson' | 'step' | null {
  let found: 'step' | null = null;
  for (const [at, tool] of tools.entries()) {
    if (tool.ok || READ_ONLY.has(tool.name)) continue;
    const artFamily = artifactFamily(tool);
    const family = artFamily ?? tool.name;
    if (tools.slice(at + 1).some((t) => t.ok && (artifactFamily(t) ?? t.name) === family)) continue;
    if (artFamily) return 'lesson';
    found = 'step';
  }
  return found;
}

/** `sending` and `waiting_model`: the host has not taken the turn yet. `retrying`: asked once more by itself. */
export type TurnStatus =
  | 'queued'
  | 'sending'
  | 'waiting_model'
  | 'thinking'
  | 'streaming'
  | 'retrying'
  | 'stopping'
  | 'done'
  | 'stopped'
  | 'error';

export interface LiveDraft {
  id: string;
  tool: string;
  kind?: string;
  title?: string;
  outline: string[];
  items: number;
}

export interface LiveTurn {
  turnId: string;
  /** The last saved message before this turn's reply: only a newer one can be that reply. */
  baselineMessageId?: string;
  thinking: string;
  text: string;
  tools: ToolActivity[];
  draft?: LiveDraft | null;
  stageOps?: Record<string, unknown>[];
  betGateActive?: boolean;
  betGateRevealed?: boolean;
  status: TurnStatus;
  error: string | null;
}

export const newTurn = (turnId = '', status: TurnStatus = 'streaming'): LiveTurn => ({
  turnId,
  thinking: '',
  text: '',
  tools: [],
  draft: null,
  stageOps: [],
  betGateActive: false,
  betGateRevealed: false,
  status,
  error: null,
});

/**
 * Splits prose into its first sentence and the held remainder, so a slip in chat cannot spoil a
 * prediction or lie hunt. Only for a reply whose board is on the Stage and still waiting.
 */
export function splitBetHold(text: string): { first: string; rest: string } {
  const trimmed = text.trimStart();
  if (!trimmed) return { first: '', rest: '' };
  const lead = text.slice(0, text.length - trimmed.length);
  // Find the first sentence terminator followed by whitespace or end (handles Latin, CJK, Arabic).
  for (let i = 0; i < trimmed.length; i++) {
    const ch = trimmed[i]!;
    if (ch === '。' || ch === '！' || ch === '？' || ch === '؟') {
      const first = lead + trimmed.slice(0, i + 1);
      const rest = trimmed.slice(i + 1).trimStart();
      return { first, rest };
    }
    if (ch === '.' || ch === '!' || ch === '?') {
      const next = trimmed[i + 1];
      if (next === undefined || /\s/.test(next)) {
        const first = lead + trimmed.slice(0, i + 1);
        const rest = trimmed.slice(i + 1).trimStart();
        return { first, rest };
      }
    }
  }
  return { first: text, rest: '' };
}

const ENDED: readonly TurnStatus[] = ['done', 'stopped', 'error'];
const BEFORE_OUTPUT: readonly TurnStatus[] = ['queued', 'sending', 'waiting_model', 'retrying'];

export const turnActive = (turn: Pick<LiveTurn, 'status'> | null | undefined): boolean => Boolean(turn) && !ENDED.includes(turn!.status);

/** The first sign of work moves a waiting turn on. */
const atWork = (turn: LiveTurn): LiveTurn => (BEFORE_OUTPUT.includes(turn.status) ? { ...turn, status: 'thinking' } : turn);

export function reduceTurn(before: LiveTurn, event: TutorEvent): LiveTurn {
  if (event.type === 'heartbeat') return before;
  const turn = event.type === 'done' || event.type === 'error' ? before : atWork(before);
  switch (event.type) {
    case 'thinking_delta':
      return { ...turn, thinking: turn.thinking + event.delta };
    case 'text_delta':
      return { ...turn, text: turn.text + event.delta, status: turn.status === 'thinking' ? 'streaming' : turn.status };
    case 'stage_ops':
      if (event.delta.refused === true) {
        return { ...turn, stageOps: [], betGateActive: false, text: '' };
      }
      // The turn builds the real thing instead: its board goes, the words around it stay.
      if (event.delta.dropped === true) {
        const stageOps = (turn.stageOps ?? []).filter((d) => d.stageId !== event.delta.stageId);
        return { ...turn, stageOps, betGateActive: Boolean(turn.betGateActive && stageOps.length) };
      }
      return {
        ...turn,
        stageOps: [...(turn.stageOps ?? []), event.delta],
        betGateActive: Boolean(turn.betGateActive || event.betGate),
      };
    case 'drafting': {
      const draftToolId = `draft:${event.draftId}`;
      const existingById = turn.tools.findIndex((t) => t.id === draftToolId && t.running);
      if (!WRITING_TOOLS.has(event.tool) && event.tool !== 'working') {
        const tools = existingById >= 0 ? turn.tools.filter((_, i) => i !== existingById) : turn.tools;
        const draft = turn.draft?.id === event.draftId ? null : turn.draft;
        return tools === turn.tools && draft === turn.draft ? turn : { ...turn, draft, tools };
      }
      const draft: LiveDraft = {
        id: event.draftId,
        tool: event.tool,
        kind: event.kind,
        title: event.title,
        outline: event.outline ?? [],
        items: event.items ?? 0,
      };
      let tools = turn.tools;
      if (existingById >= 0) {
        tools = turn.tools.map((t, i) =>
          i === existingById
            ? { ...t, name: event.tool, ...(event.kind ? { kind: event.kind } : {}) }
            : t,
        );
      } else if (!turn.tools.some((t) => t.running && t.name === event.tool)) {
        tools = [
          ...turn.tools,
          {
            id: draftToolId,
            name: event.tool,
            ...(event.kind ? { kind: event.kind } : {}),
            running: true,
            ok: true,
            summary: '',
            explainerId: null,
          },
        ];
      }
      return { ...turn, draft, tools };
    }
    case 'tool_started': {
      const draftIdx = turn.tools.findIndex(
        (t) => t.running && t.id.startsWith('draft:') && (t.name === event.name || t.name === 'working'),
      );
      const draftKind = draftIdx >= 0 ? turn.tools[draftIdx]!.kind : undefined;
      const resolvedKind = event.kind ?? draftKind;
      const tool: ToolActivity = {
        id: event.toolId,
        name: event.name,
        ...(resolvedKind ? { kind: resolvedKind } : {}),
        running: true,
        ok: true,
        summary: '',
        explainerId: null,
      };
      if (draftIdx >= 0) {
        const tools = turn.tools
          .map((t, i) => (i === draftIdx ? tool : t))
          .filter((t, i) => i === draftIdx || t.id !== tool.id);
        return { ...turn, tools };
      }
      return { ...turn, tools: [...turn.tools.filter((t) => t.id !== tool.id), tool] };
    }
    case 'tool_finished': {
      const { record } = event;
      const at = turn.tools.findIndex((t) => t.id === record.id);
      const prevKind = at >= 0 ? turn.tools[at]!.kind : undefined;
      const done: ToolActivity = { ...record, ...(prevKind ? { kind: prevKind } : {}), running: false };
      const tools = at < 0 ? [...turn.tools, done] : turn.tools.map((t, i) => (i === at ? done : t));
      const clearDraft = turn.draft && (turn.draft.tool === record.name || turn.draft.tool === 'working');
      return { ...turn, tools, draft: clearDraft ? null : turn.draft };
    }
    case 'done': {
      const tools = turn.tools.filter((t) => !(t.running && t.id.startsWith('draft:')));
      return turn.status === 'error' ? { ...turn, draft: null, tools } : { ...turn, draft: null, tools, status: 'done' };
    }
    case 'error': {
      const tools = turn.tools.filter((t) => !(t.running && t.id.startsWith('draft:')));
      return /cancel/i.test(event.message) || turn.status === 'stopping'
        ? { ...turn, draft: null, tools, status: 'stopped' }
        : { ...turn, draft: null, tools, status: 'error', error: event.message };
    }
    default:
      return turn;
  }
}
