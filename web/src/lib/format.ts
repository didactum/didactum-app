import { getLocale, t, tn } from '../i18n';
import type { Difficulty, ExplainerKind, ExplainerSummary, OmlxStatus, SearchQuery } from '../types';

export const EXPLAINER_KINDS: readonly ExplainerKind[] = [
  'lesson',
  'board',
  'notebook',
  'slideshow',
  'quiz',
  'test',
  'flashcards',
  'explainer',
  'cheatsheet',
];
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

/** Formats Unix seconds (UTC) as `YYYY-MM-DD` for `<input type="date">`, or `""` when unset. */
export const targetDateIso = (seconds: number | null | undefined): string =>
  typeof seconds === 'number' && Number.isFinite(seconds) && seconds > 0
    ? new Date(seconds * 1000).toISOString().slice(0, 10)
    : '';

export const examCountdownText = (daysRemaining: number): string =>
  daysRemaining < 0
    ? t('exam.passed')
    : daysRemaining === 0
      ? t('exam.today')
      : tn('exam.countdown', daysRemaining);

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

const FAMILY_ORDER = ['gemma4', 'qwen', 'qwen4', 'inkling'];

/** Catalog models grouped by family: Gemma 4, Qwen, Qwen4, Inkling, then anything else. */
export function groupModelsByFamily<T extends { family: string; familyLabel: string }>(models: T[]): ModelGroup<T>[] {
  const by = new Map<string, ModelGroup<T>>();
  for (const model of models) {
    const family = model.familyLabel ? model.family : 'mlx';
    const group = by.get(family) ?? { family, label: model.familyLabel || t('ai.otherModels'), models: [] };
    group.models.push(model);
    by.set(family, group);
  }
  const rank = (family: string) => (FAMILY_ORDER.includes(family) ? FAMILY_ORDER.indexOf(family) : FAMILY_ORDER.length);
  return [...by.values()].sort((a, b) => rank(a.family) - rank(b.family));
}

/** `6.77` -> `6.8 GB`, in the reader's own number format. */
export const gigabytes = (value: number): string =>
  `${new Intl.NumberFormat(getLocale(), { maximumFractionDigits: value >= 100 ? 0 : 1 }).format(value)} GB`;

/** `0.8.5` and `v0.8.5` both read `v0.8.5`. */
export const versionLabel = (version: string | null | undefined): string =>
  version ? `v${version.trim().replace(/^v/i, '')}` : '';

export type AiState = 'setup' | 'loading' | 'ready' | 'offline' | 'stopped' | 'unknown';

/** The model the tutor is actually running on, from the engine's own report. */
export const servedModel = (status: OmlxStatus | null): string | null =>
  status?.activeModel || status?.loadedModels.find(Boolean) || null;

/** What to call the tutor in copy: the loaded model's family, or `Tutor` while none is loaded. */
export function tutorDisplayName(status: OmlxStatus | null): string {
  return (status?.running && status.servedModelName) || t('ai.tutor');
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
    const name = status.servedModelName;
    return { state: 'ready', label: name ? t('ai.readyModel', { name }) : t('ai.ready') };
  }
  if (status.offlineMode) return { state: 'offline', label: t('ai.offline') };
  return { state: 'stopped', label: t('ai.stopped') };
}

/** Messages written for a developer. A learner gets nothing from them. */
const INTERNAL = /\bline \d+|\bcolumn \d+|json|serde|panicked|tool error|\bexpected\b|\btool turns\b|\bmodel server returned\b|::|[{}<>]/i;

/** A backend error worth showing, or nothing. Plain advice such as "sign in" passes through. */
export const learnerError = (error: string | null | undefined): string => (error && !INTERNAL.test(error) ? error : '');
