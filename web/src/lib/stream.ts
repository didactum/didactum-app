// Tutor stream events -> the turn being rendered.

import type { ToolCallRecord } from '../types';

export type TutorEvent = { conversationId: string } & (
  | { type: 'thinking_delta'; delta: string }
  | { type: 'text_delta'; delta: string }
  | { type: 'tool_started'; toolId: string; name: string }
  | { type: 'tool_finished'; record: ToolCallRecord }
  | { type: 'drafting'; draftId: string; tool: string; kind?: string; title?: string; outline?: string[]; items?: number }
  | { type: 'stage_ops'; delta: Record<string, unknown>; betGate?: boolean }
  | { type: 'explainer_updated'; explainerId: string; slug: string; version: number }
  | { type: 'library_changed' }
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
  running: boolean;
  ok: boolean;
  summary: string;
  explainerId: string | null;
}

/** Mirrors `artifact_family` in the tutor engine. */
const FAMILY: Record<string, string> = {
  create_explainer: 'lesson',
  patch_explainer: 'lesson',
  create_slideshow: 'lesson',
  create_quiz: 'quiz',
  create_flashcards: 'flashcards',
};
const READ_ONLY = new Set(['search_library', 'get_explainer', 'load_skill']);

/** What the learner still has to be told about: a failure no later call made good. */
export function unsavedWork(tools: { name: string; ok: boolean }[]): 'lesson' | 'step' | null {
  let found: 'step' | null = null;
  for (const [at, tool] of tools.entries()) {
    if (tool.ok || READ_ONLY.has(tool.name)) continue;
    const family = FAMILY[tool.name] ?? tool.name;
    if (tools.slice(at + 1).some((t) => t.ok && (FAMILY[t.name] ?? t.name) === family)) continue;
    if (FAMILY[tool.name]) return 'lesson';
    found = 'step';
  }
  return found;
}

export type TurnStatus = 'streaming' | 'stopping' | 'done' | 'stopped' | 'error';

export interface LiveDraft {
  id: string;
  tool: string;
  kind?: string;
  title?: string;
  outline: string[];
  items: number;
}

export interface LiveTurn {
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

export const newTurn = (): LiveTurn => ({
  thinking: '',
  text: '',
  tools: [],
  draft: null,
  stageOps: [],
  betGateActive: false,
  betGateRevealed: false,
  status: 'streaming',
  error: null,
});

/**
 * Defense-in-depth bet-hold guard: splits prose into its first sentence and the held remainder
 * so a stray LLM slip cannot spoil an active `beat wait:ID` bet or lie hunt before commitment.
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

export const turnActive = (turn: LiveTurn | undefined): boolean =>
  turn?.status === 'streaming' || turn?.status === 'stopping';

export function reduceTurn(turn: LiveTurn, event: TutorEvent): LiveTurn {
  switch (event.type) {
    case 'thinking_delta':
      return { ...turn, thinking: turn.thinking + event.delta };
    case 'text_delta':
      return { ...turn, text: turn.text + event.delta };
    case 'stage_ops':
      return {
        ...turn,
        stageOps: [...(turn.stageOps ?? []), event.delta],
        betGateActive: Boolean(turn.betGateActive || event.betGate),
      };
    case 'drafting': {
      const draft: LiveDraft = {
        id: event.draftId,
        tool: event.tool,
        kind: event.kind,
        title: event.title,
        outline: event.outline ?? [],
        items: event.items ?? 0,
      };
      const draftToolId = `draft:${event.draftId}`;
      const existingById = turn.tools.findIndex((t) => t.id === draftToolId && t.running);
      let tools = turn.tools;
      if (existingById >= 0) {
        tools = turn.tools.map((t, i) => (i === existingById ? { ...t, name: event.tool } : t));
      } else if (!turn.tools.some((t) => t.running && t.name === event.tool)) {
        tools = [
          ...turn.tools,
          { id: draftToolId, name: event.tool, running: true, ok: true, summary: '', explainerId: null },
        ];
      }
      return { ...turn, draft, tools };
    }
    case 'tool_started': {
      const tool = { id: event.toolId, name: event.name, running: true, ok: true, summary: '', explainerId: null };
      const draftIdx = turn.tools.findIndex(
        (t) => t.running && t.id.startsWith('draft:') && (t.name === event.name || t.name === 'working'),
      );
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
      const done = { ...record, running: false };
      const at = turn.tools.findIndex((t) => t.id === record.id);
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
