// Tutor stream events -> the turn being rendered.

import type { ToolCallRecord } from '../types';

export type TutorEvent = { conversationId: string } & (
  | { type: 'thinking_delta'; delta: string }
  | { type: 'text_delta'; delta: string }
  | { type: 'tool_started'; toolId: string; name: string }
  | { type: 'tool_finished'; record: ToolCallRecord }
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

export interface LiveTurn {
  thinking: string;
  text: string;
  tools: ToolActivity[];
  status: TurnStatus;
  error: string | null;
}

export const newTurn = (): LiveTurn => ({ thinking: '', text: '', tools: [], status: 'streaming', error: null });

export const turnActive = (turn: LiveTurn | undefined): boolean =>
  turn?.status === 'streaming' || turn?.status === 'stopping';

export function reduceTurn(turn: LiveTurn, event: TutorEvent): LiveTurn {
  switch (event.type) {
    case 'thinking_delta':
      return { ...turn, thinking: turn.thinking + event.delta };
    case 'text_delta':
      return { ...turn, text: turn.text + event.delta };
    case 'tool_started': {
      const tool = { id: event.toolId, name: event.name, running: true, ok: true, summary: '', explainerId: null };
      return { ...turn, tools: [...turn.tools.filter((t) => t.id !== tool.id), tool] };
    }
    case 'tool_finished': {
      const { record } = event;
      const done = { ...record, running: false };
      const at = turn.tools.findIndex((t) => t.id === record.id);
      const tools = at < 0 ? [...turn.tools, done] : turn.tools.map((t, i) => (i === at ? done : t));
      return { ...turn, tools };
    }
    case 'done':
      return turn.status === 'error' ? turn : { ...turn, status: 'done' };
    case 'error':
      return /cancel/i.test(event.message) || turn.status === 'stopping'
        ? { ...turn, status: 'stopped' }
        : { ...turn, status: 'error', error: event.message };
    default:
      return turn;
  }
}
