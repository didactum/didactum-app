import type { Difficulty, ExplainerKind, ExplainerSummary, OmlxStatus, SearchQuery } from '../types';

export const KIND_LABEL: Record<ExplainerKind, string> = {
  lesson: 'Lesson',
  quiz: 'Quiz',
  flashcards: 'Flashcards',
  explainer: 'Explainer',
  cheatsheet: 'Cheatsheet',
};

export const DIFFICULTY_LABEL: Record<Difficulty, string> = {
  introductory: 'Introductory',
  intermediate: 'Intermediate',
  advanced: 'Advanced',
};

export const searchQuery = (partial: Partial<SearchQuery> = {}): SearchQuery => ({
  q: '',
  dueOnly: false,
  pinnedOnly: false,
  ...partial,
});

export const percent = (score: number): number => Math.round(Math.max(0, Math.min(1, score || 0)) * 100);

export const plural = (count: number, one: string, many = `${one}s`): string => `${count} ${count === 1 ? one : many}`;

export function relativeTime(seconds: number | null, now = Date.now() / 1000): string {
  if (!seconds) return 'never';
  const ago = Math.max(0, now - seconds);
  if (ago < 60) return 'just now';
  if (ago < 3600) return `${Math.floor(ago / 60)} min ago`;
  if (ago < 86_400) return `${Math.floor(ago / 3600)} h ago`;
  if (ago < 86_400 * 14) return `${plural(Math.floor(ago / 86_400), 'day')} ago`;
  return new Date(seconds * 1000).toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
}

export type LibrarySort = 'recent' | 'mastery' | 'due';

export function sortExplainers(items: ExplainerSummary[], sort: LibrarySort): ExplainerSummary[] {
  const copy = [...items];
  if (sort === 'mastery') copy.sort((a, b) => a.masteryScore - b.masteryScore || b.updatedAt - a.updatedAt);
  else if (sort === 'due') copy.sort((a, b) => b.dueCards - a.dueCards || b.updatedAt - a.updatedAt);
  else copy.sort((a, b) => Number(b.pinned) - Number(a.pinned) || b.updatedAt - a.updatedAt);
  return copy;
}

/** The first line of a page fault, short enough to sit beside the repair button. */
export function faultSummary(fault: string, max = 140): string {
  const line = fault.split('\n').find((l) => l.trim())?.trim() ?? '';
  return line.length > max ? `${line.slice(0, max - 1)}…` : line;
}

export interface ModelGroup<T> {
  family: string;
  label: string;
  models: T[];
}

const FAMILY_LABEL: Record<string, string> = { qwen4: 'Qwen4', inkling: 'Inkling' };
const FAMILY_ORDER = ['qwen4', 'inkling'];

/** Catalog models grouped by family: Qwen4 first, then Inkling, then anything else. */
export function groupModelsByFamily<T extends { family: string }>(models: T[]): ModelGroup<T>[] {
  const by = new Map<string, T[]>();
  for (const model of models) {
    const family = FAMILY_LABEL[model.family] ? model.family : 'mlx';
    by.set(family, [...(by.get(family) ?? []), model]);
  }
  const order = [...FAMILY_ORDER, 'mlx'];
  return order
    .filter((family) => by.has(family))
    .map((family) => ({ family, label: FAMILY_LABEL[family] ?? 'Other MLX models', models: by.get(family)! }));
}

/** `0.8.5` and `v0.8.5` both read `v0.8.5`. */
export const versionLabel = (version: string | null | undefined): string =>
  version ? `v${version.trim().replace(/^v/i, '')}` : '';

export type AiState = 'setup' | 'loading' | 'ready' | 'offline' | 'stopped' | 'unknown';

/** `Qwen4-35B-A3B-oQ4e-mtp` -> `Qwen4`, `Inkling-2-Mini-oQ4e-mtp` -> `Inkling`, else the leaf name. */
export function modelShortName(id?: string | null): string {
  const raw = (id ?? '').trim().replace(/\/+$/, '');
  if (!raw) return '';
  if (/qwen-?4/i.test(raw)) return 'Qwen4';
  if (/inkling/i.test(raw)) return 'Inkling';
  const leaf = raw.split('/').pop()?.trim();
  return leaf || raw;
}

/** The model the tutor is actually running on, from the engine's own report. */
export const servedModel = (status: OmlxStatus | null): string | null =>
  status?.activeModel || status?.loadedModels.find(Boolean) || null;

/** What to call the tutor in copy: the loaded model's family, or `Tutor` while none is loaded. */
export function tutorDisplayName(status: OmlxStatus | null): string {
  return modelShortName(status?.running ? servedModel(status) : null) || 'Tutor';
}

/** oMLX that Didactum neither installed nor owns (a cluster or another app's server). */
export const managedExternally = (status: OmlxStatus | null): boolean => Boolean(status?.installed && !status.binaryPath);

export function aiStatus(status: OmlxStatus | null): { state: AiState; label: string } {
  if (!status) return { state: 'unknown', label: 'Checking local AI…' };
  if (!status.installed) return { state: 'setup', label: 'Setup Local AI' };
  if (status.loading) return { state: 'loading', label: 'Loading…' };
  if (status.running) {
    const name = modelShortName(servedModel(status));
    return { state: 'ready', label: name ? `Ready · ${name}` : 'Ready' };
  }
  if (status.offlineMode) return { state: 'offline', label: 'Offline Mode' };
  return { state: 'stopped', label: 'Engine stopped' };
}
