import { getLocale, type MessageKey, t, tn } from '../i18n';
import type { TurnStatus } from './stream';
import type { Difficulty, ExplainerKind, ExplainerSummary, ModelCatalogItem, ModelTier, LocalEngineStatus, SearchQuery } from '../types';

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
  /** Shown closed: nothing most people should pick. */
  folded?: boolean;
}

const FAMILIES = ['Gemma', 'Inkling', 'Mistral', 'Qwen', 'Muse Glimmer', 'DeepSeek'];

/** Models grouped into their families, then whatever else is on this Mac. */
export function groupModelsByFamily<T extends { familyLabel: string }>(models: T[]): ModelGroup<T>[] {
  // An older app labels releases apart (`Gemma 4`, `Qwen4`).
  const familyOf = (model: T) => FAMILIES.find((name) => model.familyLabel.startsWith(name)) ?? '';
  return [...FAMILIES, '']
    .map((family) => ({ family, label: family || t('ai.otherModels'), models: models.filter((m) => familyOf(m) === family) }))
    .filter((group) => group.models.length > 0);
}

/** What a connected server has, as against a model in a folder on this Mac. */
export const isServed = (m: Pick<ModelCatalogItem, 'installed' | 'localPath'>): boolean => m.installed && !m.localPath;

/** Where the connected server runs: on this Mac, or the name of the computer it is on. */
function serverLabel(baseUrl: string | null | undefined): string {
  let host = '';
  try {
    host = new URL(baseUrl ?? '').hostname;
  } catch {
    // An older app does not say.
  }
  return !host ? t('model.connectedServer') : /^(localhost|127\.|\[::1\])/.test(host) ? t('model.serverHere') : t('model.serverAt', { host });
}

/** What suits this Mac first: fast models by what they can do, a connected server, deeper models,
 *  those this Mac cannot hold, and last the tiny ones it has outgrown. */
export function groupModelsForHost(
  models: ModelCatalogItem[],
  activeId: string | null,
  fastLabel: string,
  serverUrl?: string | null,
): ModelGroup<ModelCatalogItem>[] {
  const speedOf = (m: ModelCatalogItem) => m.decodeTokS ?? -1;
  const first = (a: ModelCatalogItem, b: ModelCatalogItem) =>
    Number(b.id === activeId) - Number(a.id === activeId) ||
    Number(Boolean(b.recommendedForHost)) - Number(Boolean(a.recommendedForHost));
  const smarter = (a: ModelCatalogItem, b: ModelCatalogItem) => (b.intelligenceGrade ?? 0) - (a.intelligenceGrade ?? 0);
  const here = (a: ModelCatalogItem, b: ModelCatalogItem) => Number(Boolean(b.installed)) - Number(Boolean(a.installed));
  // All of these are fast enough, so what a model can do comes before how fast it is.
  const byUse = (a: ModelCatalogItem, b: ModelCatalogItem) =>
    first(a, b) ||
    smarter(a, b) ||
    here(a, b) ||
    Number(Boolean(b.speedMeasured)) - Number(Boolean(a.speedMeasured)) ||
    speedOf(b) - speedOf(a);
  const byFit = (a: ModelCatalogItem, b: ModelCatalogItem) => first(a, b) || here(a, b) || speedOf(b) - speedOf(a) || smarter(a, b);

  const groupOf = (m: ModelCatalogItem) =>
    isServed(m) ? 'server' : m.shortOfRam && !m.installed ? 'needs' : m.tinyForHost ? 'tiny' : m.isFastBadge ? 'fast' : 'deeper';
  const inGroup = (family: string, label: string, order: (a: ModelCatalogItem, b: ModelCatalogItem) => number) => ({
    family,
    label,
    models: models.filter((m) => groupOf(m) === family).sort(order),
  });
  return [
    inGroup('fast', t('model.fastGroup', { label: fastLabel }), byUse),
    inGroup('server', serverLabel(serverUrl), byUse),
    inGroup('deeper', t('model.deeperGroup'), byFit),
    inGroup('needs', t('model.moreMemoryGroup'), (a, b) => a.minRamGb - b.minRamGb || speedOf(b) - speedOf(a)),
    { ...inGroup('tiny', t('model.tinyGroup'), byFit), folded: true },
  ].filter((group) => group.models.length > 0);
}

export const TIERS: ModelTier[] = ['fast', 'balanced', 'smart', 'genius'];

export const tierLabel = (tier: ModelTier): string => t(`tier.${tier}`);

/** The model a tier means on this Mac. */
export const tierPick = (models: ModelCatalogItem[], tier: ModelTier): ModelCatalogItem | undefined =>
  models.find((m) => m.tierPicks?.includes(tier));

/** The tier a model answers as. One standing in for two answers as the higher. */
export const tierOf = (model: ModelCatalogItem | null | undefined): ModelTier | null =>
  model?.tierPicks?.at(-1) ?? model?.tier ?? null;

/** `Great fit`, `Tight on 16 GB` or `Needs 24 GB`; empty when an older app does not say. */
export function fitText(model: ModelCatalogItem, hostGb: number | undefined): string {
  if (model.shortOfRam || model.fit === 'needs') return t('model.needs', { size: gigabytes(model.minRamGb) });
  if (model.fit === 'tight') return hostGb ? t('model.tight', { size: gigabytes(Math.round(hostGb)) }) : '';
  return model.fit ? t('model.great') : '';
}

/** Why a model stands out on this Mac: `Recommended · 100+ tok/s`, `Deepest · 0 B SSD`. */
export function modelMarks(model: ModelCatalogItem, figures: boolean): string[] {
  const speed = [100, 60].find((least) => (model.decodeTokS ?? 0) >= least);
  const mark = (on: boolean | undefined, name: MessageKey, figure: string) =>
    on ? [[t(name), figures && figure].filter(Boolean).join(' · ')] : [];
  return [
    // The badge beside the grades says the speed once.
    ...mark(model.recommendedForHost, 'model.recommended', speed && !model.isFastBadge ? `${speed}+ tok/s` : ''),
    ...mark(model.deepestForHost, 'model.deepest', '0 B SSD'),
  ];
}

/** `6.77` -> `6.8 GB`, in the reader's own number format. */
export const gigabytes = (value: number): string =>
  `${new Intl.NumberFormat(getLocale(), { maximumFractionDigits: value >= 100 ? 0 : 1 }).format(value)} GB`;

/** `0.8.5` and `v0.8.5` both read `v0.8.5`. */
export const versionLabel = (version: string | null | undefined): string =>
  version ? `v${version.trim().replace(/^v/i, '')}` : '';

export type AiState = 'setup' | 'loading' | 'ready' | 'offline' | 'stopped' | 'unknown';

/** The model the tutor is actually running on, from the engine's own report. */
export const servedModel = (status: LocalEngineStatus | null): string | null =>
  status?.activeModel || status?.loadedModels?.find(Boolean) || null;

/** What to call the tutor in copy: the loaded model's family, or `Tutor` while none is loaded. */
export function tutorDisplayName(status: LocalEngineStatus | null): string {
  return (status?.running && status.servedModelName) || t('ai.tutor');
}

/** True when no model is loaded and copy should say "your tutor" instead of a model name. */
export const isGenericTutor = (name: string): boolean => name === t('ai.tutor');

/** A server that Didactum neither installed nor owns (a cluster or another app's server). */
export const managedExternally = (status: LocalEngineStatus | null): boolean => Boolean(status?.installed && !status.binaryPath);

export function aiStatus(status: LocalEngineStatus | null): { state: AiState; label: string } {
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

/** Whether the local engine can answer now: it runs, and with a model. Unknown counts as no. */
export const canAnswer = (status: LocalEngineStatus | null): boolean => aiStatus(status).state === 'ready' && servedModel(status) !== null;

/** Messages written for a developer. A learner gets nothing from them. */
const INTERNAL = /\bline \d+|\bcolumn \d+|json|serde|panicked|tool error|\bexpected\b|\btool turns\b|\bmodel server returned\b|::|[{}<>]/i;

/** A backend error worth showing, or nothing. Plain advice such as "sign in" passes through. */
export const learnerError = (error: string | null | undefined): string => (error && !INTERNAL.test(error) ? error : '');

/** What a reply that shows nothing yet is waiting for. */
export const turnLine = (status: TurnStatus, switching: boolean): string =>
  t(status === 'retrying' ? 'chat.retrying' : status !== 'waiting_model' ? 'chat.thinking' : switching ? 'chat.switchingModel' : 'chat.startingModel');
