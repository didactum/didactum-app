// One view of the tutor engines, whichever backend answers: today's `agy_status`, or the unified
// `engines_status` that adds the Claude Code CLI. The Studio menu reads only this shape.

import { call } from '../api';
import type {
  AgyEffort,
  AgyStatus,
  AirDropArrival,
  AppInfo,
  CastStatus,
  Conversation,
  ModelCatalogItem,
  LocalEngineStatus,
  Settings,
  Subject,
} from '../types';
import { aiStatus, tierPick, TIERS, tutorDisplayName, type AiState } from './format';

export type Provider = 'local_engine' | 'agy' | 'claude' | 'custom';
export type CliProvider = 'agy' | 'claude';

export const isCancelledError = (error: unknown): boolean =>
  Boolean(error && typeof error === 'object' && (error as { code?: unknown }).code === 'cancelled');

/** Every effort a CLI may accept, weakest first. */
export const EFFORTS: readonly AgyEffort[] = ['low', 'medium', 'high', 'xhigh', 'max'];

const EFFORT_SUFFIX = /-(low|medium|high|xhigh|max)$/i;
const LABEL_SUFFIX = /\s*\((low|medium|high|xhigh|max)\)\s*$/i;

/** A base model (`gemini-4-neon`) with the efforts it really supports. */
export interface CliModel {
  id: string;
  label: string;
  efforts: AgyEffort[];
  /** CLI ids per effort, when the CLI lists one model per effort (`gemini-4-neon-high`). */
  variants: Partial<Record<AgyEffort, string>>;
}

export interface CliEngine {
  installed: boolean;
  models: CliModel[];
  /** Efforts the CLI takes for a model that lists none of its own. */
  efforts: AgyEffort[];
  /** The selected base model id. */
  model: string | null;
  effort: AgyEffort;
  error: string | null;
}

/** An Ollama, LM Studio, llama.cpp or MLX-LM server found running on this Mac. */
export interface DiscoveredServer {
  label: string;
  baseUrl: string;
  models: string[];
}

/** "Other Local / LAN Server": any OpenAI-compatible endpoint. */
export interface CustomEngine {
  url: string | null;
  model: string | null;
  keySet: boolean;
  /** The saved endpoint answered `/v1/models`. */
  reachable: boolean;
  models: string[];
  discovered: DiscoveredServer[];
}

export interface Engines {
  provider: Provider;
  offlineMode: boolean;
  agy: CliEngine | null;
  claude: CliEngine | null;
  custom?: CustomEngine | null;
}

const isEffort = (value: unknown): value is AgyEffort =>
  typeof value === 'string' && (EFFORTS as readonly string[]).includes(value);

const efforts = (raw: unknown): AgyEffort[] =>
  Array.isArray(raw) ? EFFORTS.filter((e) => raw.includes(e)) : [];

const str = (value: unknown): string | null => (typeof value === 'string' && value.trim() ? value : null);

export const stripEffort = (id: string): string => id.replace(EFFORT_SUFFIX, '');

/** `Gemini 4 Neon (High)` -> `Gemini 4 Neon`; an id without a label becomes `gemini-4-neon`. */
export const cleanLabel = (label: string | null | undefined, id: string): string =>
  (label ?? '').replace(LABEL_SUFFIX, '').trim() || stripEffort(id);

/**
 * Collapses one-model-per-effort listings into base models. A backend that already groups them
 * (each model carrying `efforts`) passes through untouched.
 */
export function groupModels(raw: unknown): CliModel[] {
  if (!Array.isArray(raw)) return [];
  const byBase = new Map<string, CliModel>();
  for (const entry of raw) {
    const record = (entry ?? {}) as { id?: unknown; label?: unknown; efforts?: unknown };
    const id = str(record.id);
    if (!id) continue;
    const own = efforts(record.efforts);
    const suffix = EFFORT_SUFFIX.exec(id)?.[1]?.toLowerCase();
    const grouped = Array.isArray(record.efforts) || !isEffort(suffix);
    const base = grouped ? id : stripEffort(id);
    const model = byBase.get(base) ?? { id: base, label: cleanLabel(str(record.label), base), efforts: [], variants: {} };
    if (grouped) {
      model.efforts = EFFORTS.filter((e) => model.efforts.includes(e) || own.includes(e));
    } else {
      model.variants[suffix] = id;
      model.efforts = EFFORTS.filter((e) => model.efforts.includes(e) || e === suffix);
    }
    byBase.set(base, model);
  }
  return [...byBase.values()];
}

/** The efforts the pills offer for a model: its own, else whatever the CLI takes. */
export function effortsFor(engine: CliEngine, modelId: string | null): AgyEffort[] {
  const model = engine.models.find((m) => m.id === modelId);
  return model?.efforts.length ? model.efforts : engine.efforts;
}

/** The nearest supported effort, preferring the stronger one on a tie. */
export function clampEffort(effort: AgyEffort, supported: readonly AgyEffort[]): AgyEffort {
  if (supported.length === 0 || supported.includes(effort)) return effort;
  const want = EFFORTS.indexOf(effort);
  return [...supported].sort(
    (a, b) => Math.abs(EFFORTS.indexOf(a) - want) - Math.abs(EFFORTS.indexOf(b) - want) || EFFORTS.indexOf(b) - EFFORTS.indexOf(a),
  )[0];
}

function cliEngine(raw: unknown, selectedModel: unknown, selectedEffort: unknown): CliEngine | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as { installed?: unknown; models?: unknown; efforts?: unknown; defaultModel?: unknown; error?: unknown };
  const models = groupModels(record.models);
  const wanted = str(selectedModel) ?? str(record.defaultModel);
  const model =
    (wanted && (models.find((m) => m.id === wanted) ?? models.find((m) => m.id === stripEffort(wanted)))?.id) ||
    models[0]?.id ||
    null;
  const engine: CliEngine = {
    installed: record.installed === true,
    models,
    efforts: efforts(record.efforts),
    model,
    effort: isEffort(selectedEffort) ? selectedEffort : 'medium',
    error: str(record.error),
  };
  engine.effort = clampEffort(engine.effort, effortsFor(engine, model));
  return engine;
}

const provider = (value: unknown): Provider =>
  value === 'agy' || value === 'claude' || value === 'custom' ? value : 'local_engine';

const strings = (raw: unknown): string[] => (Array.isArray(raw) ? raw.filter((v): v is string => typeof v === 'string' && v !== '') : []);

export function customEngine(raw: unknown): CustomEngine | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  const discovered = (Array.isArray(r.discovered) ? r.discovered : []).flatMap((d): DiscoveredServer[] => {
    const rec = (d ?? {}) as Record<string, unknown>;
    const baseUrl = str(rec.baseUrl);
    return baseUrl ? [{ label: str(rec.label) ?? baseUrl, baseUrl, models: strings(rec.models) }] : [];
  });
  return {
    url: str(r.url),
    model: str(r.model),
    keySet: r.keySet === true,
    reachable: r.reachable === true,
    models: strings(r.models),
    discovered,
  };
}

/** Today's `agy_status` reply. */
export function fromAgyStatus(agy: AgyStatus): Engines {
  return {
    provider: provider(agy.engineProvider),
    offlineMode: agy.offlineMode,
    agy: cliEngine(agy, agy.agyModel, agy.agyEffort),
    claude: null,
    custom: null,
  };
}

/** `engines_status`: `{ provider, offlineMode, localEngine, agy, claude, agyModel, agyEffort, claudeModel, claudeEffort }`. */
export function fromEnginesStatus(raw: Record<string, unknown>): Engines {
  const rawAgy = raw.agy && typeof raw.agy === 'object' ? raw.agy : 'installed' in raw ? raw : null;
  return {
    provider: provider(raw.provider ?? raw.engineProvider),
    offlineMode: raw.offlineMode !== false,
    agy: cliEngine(rawAgy, raw.agyModel, raw.agyEffort),
    claude: cliEngine(raw.claude, raw.claudeModel, raw.claudeEffort),
    custom: customEngine(raw.custom),
  };
}

const looksUnified = (raw: Record<string, unknown>) => 'provider' in raw && ('agy' in raw || 'claude' in raw);

/** Either reply shape, or null when it is neither. */
export function normalizeEngines(raw: unknown): Engines | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  if (looksUnified(record)) return fromEnginesStatus(record);
  if ('installed' in record && 'engineProvider' in record) return fromAgyStatus(raw as AgyStatus);
  return null;
}

/**
 * Whether the backend speaks `engines_status`. Settings that carry a Claude selection come from a
 * backend that has it; asking an older one would only earn a 404.
 */
let unified = false;
export const detectUnified = (settings: Partial<Settings> | Record<string, unknown> | null | undefined): boolean =>
  (unified = Boolean(settings && ('claudeModel' in settings || 'claudeEffort' in settings)));

/** The launch snapshot: everything the Studio renders from, in one reply. */
export interface Bootstrap extends AppInfo {
  settings: Settings;
  subjects: Subject[];
  conversations: Conversation[];
  /** Which of the asked-for lesson slugs are in the library. */
  foundSlugs: string[];
  /** The local engine probe was still running; ask `local_engine_status` for the answer. */
  localEnginePending: boolean;
  /** Null while CLI discovery is still running. */
  engines: Record<string, unknown> | null;
  castStatus: CastStatus;
  pendingArrivals?: AirDropArrival[];
}

/** Null when the app underneath predates the snapshot (a live web update) or it failed. */
export async function loadBootstrap(probeSlugs: string[]): Promise<Bootstrap | null> {
  try {
    const info = await call<Partial<Bootstrap> | null>('get_app_info', { probeSlugs });
    return info?.settings && info.subjects ? (info as Bootstrap) : null;
  } catch {
    // Each part is then asked for alone, and reports its own failure.
    return null;
  }
}

export async function fetchEngines(): Promise<Engines | null> {
  if (unified) return normalizeEngines(await call<unknown>('engines_status'));
  return normalizeEngines(await call<unknown>('agy_status'));
}

/** Installed CLI providers, in the order the selector shows them. */
export function installedProviders(engines: Engines | null): CliProvider[] {
  if (!engines) return [];
  return (['agy', 'claude'] as const).filter((p) => engines[p]?.installed);
}

/** The engine the tutor actually answers with: a CLI only when it is installed. */
export function activeCli(engines: Engines | null): CliEngine | null {
  if (!engines || (engines.provider !== 'agy' && engines.provider !== 'claude')) return null;
  const engine = engines[engines.provider];
  return engine?.installed ? engine : null;
}

/** A reachable custom server with a model answers; the backend already enforces the offline host guard. */
export function customReady(engines: Engines | null): boolean {
  return engines?.provider === 'custom' && engines.custom?.reachable === true && Boolean(engines.custom.model);
}

export interface Selection {
  provider: Provider;
  model?: string | null;
  effort?: AgyEffort;
  /** `custom` only: the endpoint, its model, and a key (`null` clears the saved one). */
  customUrl?: string;
  customModel?: string;
  customApiKey?: string | null;
}

/** The `set_inference_selection` arguments for a choice, resolving per-effort CLI ids. */
export function selectionArgs(engines: Engines, next: Selection): Record<string, unknown> {
  if (next.provider === 'local_engine') return { provider: 'local_engine' };
  if (next.provider === 'custom') {
    const { customUrl, customModel, customApiKey } = next;
    return {
      provider: 'custom',
      ...(customUrl ? { customUrl } : {}),
      ...(customModel ? { customModel } : {}),
      ...(customApiKey !== undefined ? { customApiKey } : {}),
    };
  }
  const engine = engines[next.provider];
  const modelId = next.model ?? engine?.model ?? null;
  const supported = engine ? effortsFor(engine, modelId) : [];
  const effort = clampEffort(next.effort ?? engine?.effort ?? 'medium', supported);
  const model = engine?.models.find((m) => m.id === modelId);
  const cliId = model?.variants[effort] ?? modelId ?? undefined;
  return next.provider === 'agy'
    ? { provider: 'agy', agyModel: cliId, agyEffort: effort }
    : { provider: 'claude', claudeModel: cliId, claudeEffort: effort };
}

/** Applies a selection and returns the engines as the backend now sees them. */
export async function applySelection(engines: Engines, next: Selection): Promise<Engines> {
  const reply = await call<unknown>('set_inference_selection', selectionArgs(engines, next));
  const parsed = normalizeEngines(reply);
  // A unified backend that still answers with the agy-only shape is re-read in full.
  if (parsed && (!unified || looksUnified(reply as Record<string, unknown>))) return parsed;
  return (await fetchEngines()) ?? engines;
}

/**
 * Downloads a local catalog model when not yet installed, activates it in the local engine, and switches the
 * active tutor provider to `local_engine` when currently on a CLI provider.
 */
export async function activateLocalModel(opts: {
  modelId: string;
  model?: Pick<ModelCatalogItem, 'id' | 'repoId' | 'installed'>;
  engines?: Engines | null;
  /** The engine is set up first on a Mac that has none. */
  installed?: boolean;
  onAfterDownload?: (targetId: string) => Promise<void> | void;
  onLocalEngine?: (next: LocalEngineStatus) => void;
  onEngines?: (next: Engines) => void;
}): Promise<{ targetId: string; status: LocalEngineStatus | null }> {
  let targetId = opts.modelId;
  if (opts.installed === false) {
    const installed = await call<LocalEngineStatus>('local_engine_install');
    opts.onLocalEngine?.(installed);
  }
  if (opts.model && !opts.model.installed) {
    const downloaded = await call<ModelCatalogItem | null>('local_engine_download_model', { repoId: opts.model.repoId });
    targetId = downloaded?.id || opts.model.id;
    await opts.onAfterDownload?.(targetId);
  }
  const nextStatus = await call<LocalEngineStatus>('local_engine_set_active_model', { modelId: targetId });
  if (nextStatus) opts.onLocalEngine?.(nextStatus);
  if (opts.engines && opts.engines.provider !== 'local_engine') {
    const nextEngines = await applySelection(opts.engines, { provider: 'local_engine' });
    opts.onEngines?.(nextEngines);
  }
  return { targetId, status: nextStatus ?? null };
}

/** The model to start with: one already on this Mac if a tier means it, else the recommended download. */
export function hardwareModel(models: ModelCatalogItem[] | null | undefined): ModelCatalogItem | null {
  const list = Array.isArray(models) ? models : [];
  const matched = list.filter((m) => m.recommendedForHost);
  return (
    matched.find((m) => m.installed) ??
    [...TIERS].reverse().map((tier) => tierPick(list, tier)).find((m) => m?.installed) ??
    matched[0] ??
    null
  );
}

/** One tap: set up the engine, fetch and activate `model`, start it. */
export async function provisionTutor(opts: {
  model: ModelCatalogItem;
  installed: boolean;
  engines?: Engines | null;
  onLocalEngine?: (next: LocalEngineStatus) => void;
  onEngines?: (next: Engines) => void;
}): Promise<LocalEngineStatus> {
  await activateLocalModel({ ...opts, modelId: opts.model.id });
  const started = await call<LocalEngineStatus>('local_engine_start');
  opts.onLocalEngine?.(started);
  return started;
}

const DEEP: AgyEffort[] = ['high', 'xhigh', 'max'];

/** Whether the selected CLI thinks before it answers, and the effort the Think chip moves it to. */
export function cliThinking(engines: Engines | null): { on: boolean; next: AgyEffort } | null {
  const cli = activeCli(engines);
  const efforts = cli ? effortsFor(cli, cli.model) : [];
  const deep = efforts.find((e) => DEEP.includes(e));
  const standard = efforts.includes('medium') ? 'medium' : efforts.find((e) => !DEEP.includes(e));
  if (!cli || !deep || !standard) return null;
  const on = DEEP.includes(cli.effort);
  return { on, next: on ? standard : deep };
}

/** The selected CLI model's clean name (`Gemini 4 Neon`, `Claude Sonnet`). */
export function cliLabel(engines: Engines | null): string | null {
  const cli = activeCli(engines);
  if (!cli) return null;
  return cli.models.find((m) => m.id === cli.model)?.label || (engines!.provider === 'claude' ? 'Claude' : 'Antigravity');
}

/** What the tutor is called in copy: the CLI model's clean name, or the local model's family. */
export function tutorName(engines: Engines | null, localEngine: LocalEngineStatus | null): string {
  if (engines?.provider === 'custom' && engines.custom?.model) return engines.custom.model;
  const cli = cliLabel(engines);
  return cli && !engines!.offlineMode ? cli : tutorDisplayName(localEngine);
}

/** A one-word engine status for the Studio anchor's quiet sub-label, with its light. */
export function engineSummary(engines: Engines | null, localEngine: LocalEngineStatus | null): { state: AiState; label: string; title: string } {
  if (engines?.provider === 'custom' && engines.custom?.model) {
    const model = engines.custom.model;
    return { state: engines.custom.reachable ? 'ready' : 'offline', label: model, title: model };
  }
  const cli = cliLabel(engines);
  if (cli) return { state: engines!.offlineMode ? 'offline' : 'ready', label: cli, title: cli };
  const ai = aiStatus(localEngine);
  const short = localEngine?.servedModelName;
  return { state: ai.state, label: ai.state === 'ready' && short ? short : ai.label, title: ai.label };
}
