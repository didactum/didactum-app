import { getLocale, t, tn } from '../i18n';
import type { Difficulty, ExplainerKind, ExplainerSummary, OmlxStatus, SearchQuery } from '../types';

export const EXPLAINER_KINDS: readonly ExplainerKind[] = ['lesson', 'quiz', 'flashcards', 'explainer', 'cheatsheet'];
export const DIFFICULTIES: readonly Difficulty[] = ['introductory', 'intermediate', 'advanced'];

export const kindLabel = (kind: ExplainerKind): string => t(`kind.${kind}`);
export const difficultyLabel = (difficulty: Difficulty): string => t(`difficulty.${difficulty}`);

export const searchQuery = (partial: Partial<SearchQuery> = {}): SearchQuery => ({
  q: '',
  dueOnly: false,
  pinnedOnly: false,
  ...partial,
});

export const percent = (score: number): number => Math.round(Math.max(0, Math.min(1, score || 0)) * 100);

export function relativeTime(seconds: number | null, now = Date.now() / 1000): string {
  if (!seconds) return t('time.never');
  const ago = Math.max(0, now - seconds);
  if (ago < 60) return t('time.justNow');
  if (ago < 3600) return t('time.minutesAgo', { n: Math.floor(ago / 60) });
  if (ago < 86_400) return t('time.hoursAgo', { n: Math.floor(ago / 3600) });
  if (ago < 86_400 * 14) return tn('time.daysAgo', Math.floor(ago / 86_400));
  return new Date(seconds * 1000).toLocaleDateString(getLocale(), { month: 'short', day: 'numeric' });
}

export type LibrarySort = 'recent' | 'mastery' | 'due' | 'fading';

/** A lesson is slipping when recall is low or its latest quiz missed something. */
export const isFading = (recall: number | undefined, missed: boolean): boolean =>
  missed || (recall !== undefined && recall < 0.7);

export function sortExplainers(
  items: ExplainerSummary[],
  sort: LibrarySort,
  recall: Record<string, number> = {},
  missed: ReadonlySet<string> = new Set(),
): ExplainerSummary[] {
  const copy = [...items];
  const rank = (item: ExplainerSummary) => Number(isFading(recall[item.id], missed.has(item.id)));
  if (sort === 'mastery') copy.sort((a, b) => a.masteryScore - b.masteryScore || b.updatedAt - a.updatedAt);
  else if (sort === 'fading')
    copy.sort((a, b) => rank(b) - rank(a) || (recall[a.id] ?? 2) - (recall[b.id] ?? 2) || b.updatedAt - a.updatedAt);
  else if (sort === 'due') copy.sort((a, b) => b.dueCards - a.dueCards || b.updatedAt - a.updatedAt);
  else copy.sort((a, b) => Number(b.pinned) - Number(a.pinned) || b.updatedAt - a.updatedAt);
  return copy;
}

export interface ModelGroup<T> {
  family: string;
  label: string;
  models: T[];
}

const FAMILY_LABEL: Record<string, string> = {
  gemma4: 'Gemma 4',
  qwen: 'Qwen',
  qwen4: 'Qwen4',
  inkling: 'Inkling',
};
const FAMILY_ORDER = ['gemma4', 'qwen', 'qwen4', 'inkling'];

/** Catalog models grouped by family: Gemma 4, Qwen, Qwen4, Inkling, then anything else. */
export function groupModelsByFamily<T extends { family: string }>(models: T[]): ModelGroup<T>[] {
  const by = new Map<string, T[]>();
  for (const model of models) {
    const family = FAMILY_LABEL[model.family] ? model.family : 'mlx';
    by.set(family, [...(by.get(family) ?? []), model]);
  }
  const order = [...FAMILY_ORDER, 'mlx'];
  return order
    .filter((family) => by.has(family))
    .map((family) => ({ family, label: FAMILY_LABEL[family] ?? t('ai.otherModels'), models: by.get(family)! }));
}

/** `0.8.5` and `v0.8.5` both read `v0.8.5`. */
export const versionLabel = (version: string | null | undefined): string =>
  version ? `v${version.trim().replace(/^v/i, '')}` : '';

export type AiState = 'setup' | 'loading' | 'ready' | 'offline' | 'stopped' | 'unknown';

/** `gemma-4-12B-it-MLX-4bit` -> `Gemma 4`, `Qwen3.5-9B-MLX-4bit` -> `Qwen 3.5`, `Qwen4-35B-A3B-oQ4e-mtp` -> `Qwen4`, `Inkling-2-Mini-oQ4e-mtp` -> `Inkling`, else the leaf name. */
export function modelShortName(id?: string | null): string {
  const raw = (id ?? '').trim().replace(/\/+$/, '');
  if (!raw) return '';
  if (/gemma-?4/i.test(raw)) return 'Gemma 4';
  if (/qwen-?4/i.test(raw)) return 'Qwen4';
  if (/qwen-?3[._-]?5/i.test(raw)) return 'Qwen 3.5';
  if (/qwen/i.test(raw)) return 'Qwen';
  if (/inkling/i.test(raw)) return 'Inkling';
  const leaf = raw.split('/').pop()?.trim();
  return leaf || raw;
}

/** The model the tutor is actually running on, from the engine's own report. */
export const servedModel = (status: OmlxStatus | null): string | null =>
  status?.activeModel || status?.loadedModels.find(Boolean) || null;

/** What to call the tutor in copy: the loaded model's family, or `Tutor` while none is loaded. */
export function tutorDisplayName(status: OmlxStatus | null): string {
  return modelShortName(status?.running ? servedModel(status) : null) || t('ai.tutor');
}

/** True when no model is loaded and copy should say "your tutor" instead of a model name. */
export const isGenericTutor = (name: string): boolean => name === t('ai.tutor');

/** oMLX that Didactum neither installed nor owns (a cluster or another app's server). */
export const managedExternally = (status: OmlxStatus | null): boolean => Boolean(status?.installed && !status.binaryPath);

export function aiStatus(status: OmlxStatus | null): { state: AiState; label: string } {
  if (!status) return { state: 'unknown', label: t('ai.checking') };
  if (!status.installed) return { state: 'setup', label: t('ai.setup') };
  if (status.loading) return { state: 'loading', label: t('ai.loading') };
  if (status.running) {
    const name = modelShortName(servedModel(status));
    return { state: 'ready', label: name ? t('ai.readyModel', { name }) : t('ai.ready') };
  }
  if (status.offlineMode) return { state: 'offline', label: t('ai.offline') };
  return { state: 'stopped', label: t('ai.stopped') };
}

/** Messages written for a developer. A learner gets nothing from them. */
const INTERNAL = /\bline \d+|\bcolumn \d+|json|serde|panicked|tool error|\bexpected\b|\btool turns\b|\boMLX returned\b|::|[{}<>]/i;

/** A backend error worth showing, or nothing. Plain advice such as "sign in" passes through. */
export const learnerError = (error: string | null | undefined): string => (error && !INTERNAL.test(error) ? error : '');
