// The one place every non-learning knob lives. At rest it is a quiet anchor at the foot of the
// rail: who is studying and which tutor answers. Opened, it is a single keyboard-navigable layer
// that works the same in Kiosk Mode (the AI engine, language and theme never need the password)
// and in right-to-left Arabic. Anything deeper is one more step away, in Settings & Updates.

import type { ComponentChildren } from 'preact';
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { call, errorText, refreshAgyModels } from '../api';
import { useAppUpdate } from '../hooks/useAppUpdate';
import { LANGUAGES, type Locale, type MessageKey, t, useLocale } from '../i18n';
import {
  activateLocalModel,
  activeCli,
  applySelection,
  type CliProvider,
  effortsFor,
  engineSummary,
  type Engines,
  fetchEngines,
  installedProviders,
  type Provider,
  type Selection,
} from '../lib/engines';
import { modelShortName } from '../lib/format';
import type { AgyEffort, CastStatus, InstallProgress, ModelCatalogItem, OmlxStatus, ProfilesState, Skin, Theme } from '../types';
import { Icon, type IconName } from './Icons';
import { profileColor } from './ProfileSwitcher';
import { notify, Progress } from './ui';

export interface StudioMenuProps {
  profiles: ProfilesState | null;
  engines: Engines | null;
  omlx: OmlxStatus | null;
  progress?: InstallProgress | null;
  theme: Theme;
  skin?: Skin;
  /** Kiosk Mode is on: everything here still works; only Settings & Updates waits for the educator. */
  locked: boolean;
  /** Kiosk Mode is available on this Mac (its status has loaded). */
  kioskAvailable: boolean;
  /** The rail is collapsed to icons: the anchor shrinks to the learner's avatar. */
  collapsed: boolean;
  onEngines: (next: Engines) => void;
  onOmlx?: (next: OmlxStatus) => void;
  onTheme: (theme: Theme) => void;
  onSkin?: (skin: Skin) => void;
  onLanguage: (locale: Locale) => void;
  onSwitchLearner: () => void;
  onLearningProfile: () => void;
  onToggleKiosk: () => void;
  /** Absent when sharing is not allowed (exam Kiosk Mode). */
  onShare?: () => void;
  /** Optional LAN Cast state and open handler (hidden in exam Kiosk Mode). */
  cast?: CastStatus | null;
  onToggleCast?: () => void;
  onOpenCastStage?: () => void;
  onOpenSettings: () => void;
}

const FOCUSABLE = 'button:not(:disabled), select:not(:disabled), [tabindex="0"]';

const effortLabel = (effort: AgyEffort, short = false): string =>
  t((short && effort === 'medium' ? 'engine.effort.mediumShort' : `engine.effort.${effort}`) as MessageKey);

const PROVIDER_LABEL: Record<Provider, MessageKey> = { omlx: 'engine.localShort', agy: 'engine.agy', claude: 'engine.claude' };

/** `Leo` -> `L`; a name that starts with an emoji or a non-Latin letter keeps its first character. */
const initial = (name: string): string => [...name.trim()][0]?.toLocaleUpperCase() ?? '';

function familyOf(id: string): string {
  const lower = id.toLowerCase();
  if (lower.startsWith('claude') || /^(sonnet|opus|haiku)\b/.test(lower)) return 'Claude';
  if (lower.startsWith('gemini')) return 'Gemini';
  return t('engine.familyOther');
}

function Avatar(props: { name: string; color: string; size?: 'large' }) {
  return (
    <span class={`studio-avatar ${props.size ?? ''}`} style={{ '--learner': props.color }} aria-hidden="true">
      {initial(props.name)}
    </span>
  );
}

function Row(props: {
  icon: IconName;
  label: string;
  onClick: () => void;
  disabled?: boolean;
  title?: string;
  action?: string;
  children?: ComponentChildren;
}) {
  return (
    <button
      type="button"
      class="studio-row"
      data-action={props.action}
      disabled={props.disabled}
      title={props.title}
      onClick={props.onClick}
    >
      <Icon name={props.icon} />
      <span class="ellipsis">{props.label}</span>
      {props.children}
    </button>
  );
}

const gigabytes = (value: number) => (value >= 100 ? `${Math.round(value)} GB` : `${value.toFixed(1)} GB`);

function modelLeaf(id: string | null | undefined): string {
  const trimmed = (id ?? '').trim();
  if (!trimmed) return '';
  const slash = trimmed.lastIndexOf('/');
  return (slash >= 0 ? trimmed.slice(slash + 1) : trimmed).toLowerCase();
}

function sameLocalModel(a: string | null | undefined, b: string | null | undefined): boolean {
  if (!a || !b) return false;
  return a === b || modelLeaf(a) === modelLeaf(b);
}

function ramHint(fitLabel: string | undefined): string | null {
  const clean = (fitLabel ?? '').trim();
  if (!clean) return null;
  if (/^needs\s+\d+\s*gb\s+ram/i.test(clean)) return clean.split('·')[0].trim();
  return null;
}

function readyOptionLabel(model: ModelCatalogItem): string {
  const base = model.displayName || modelShortName(model.id) || model.id;
  const hint = ramHint(model.fitLabel);
  return hint ? `${base} · ${hint}` : base;
}

function downloadOptionLabel(model: ModelCatalogItem): string {
  const base = model.displayName || modelShortName(model.id) || model.id;
  const parts = [base];
  if (model.sizeGb > 0) parts.push(gigabytes(model.sizeGb));
  const hint = ramHint(model.fitLabel);
  if (hint) parts.push(hint);
  return parts.join(' · ');
}

/** Provider, model and effort. Only CLIs installed on this Mac appear; Kiosk Mode never hides them. */
function TutorPanel(props: {
  engines: Engines | null;
  omlx: OmlxStatus | null;
  progress?: InstallProgress | null;
  onEngines: (next: Engines) => void;
  onOmlx?: (next: OmlxStatus) => void;
  onOpenSettings: () => void;
  locked?: boolean;
}) {
  const { engines, omlx } = props;
  const [busy, setBusy] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [localModels, setLocalModels] = useState<ModelCatalogItem[]>([]);
  const [downloadingModel, setDownloadingModel] = useState<ModelCatalogItem | null>(null);
  const mountedRef = useRef(true);
  const providers = installedProviders(engines);
  const cli = activeCli(engines);
  const offline = engines?.offlineMode ?? omlx?.offlineMode ?? false;

  useEffect(() => {
    mountedRef.current = true;
    let cancelled = false;
    call<ModelCatalogItem[]>('omlx_models')
      .then((items) => {
        if (cancelled || !Array.isArray(items)) return;
        setLocalModels(items.filter((m): m is ModelCatalogItem => Boolean(m && typeof m.id === 'string')));
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      mountedRef.current = false;
    };
  }, []);

  const choose = async (next: Selection) => {
    if (busy || !engines) return;
    setBusy(true);
    try {
      props.onEngines(await applySelection(engines, next));
    } catch (error) {
      notify(errorText(error), 'bad');
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  };

  const goOnline = async () => {
    if (busy || !engines) return;
    setBusy(true);
    try {
      const status = await call<OmlxStatus>('omlx_set_offline_mode', { offline: false });
      props.onOmlx?.(status);
      await call('update_settings', { offlineMode: false });
      props.onEngines({ ...engines, offlineMode: false });
    } catch (error) {
      notify(errorText(error), 'bad');
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  };

  const chooseLocalModel = async (modelId: string) => {
    if (busy || !modelId) return;
    const picked = localModels.find((m) => m.id === modelId);
    const needsDownload = Boolean(picked && !picked.installed);
    setBusy(true);
    if (needsDownload && picked) setDownloadingModel(picked);
    try {
      await activateLocalModel({
        modelId,
        model: picked,
        engines,
        onAfterDownload: async (targetId) => {
          const refreshed = await call<ModelCatalogItem[]>('omlx_models').catch(() => null);
          if (!mountedRef.current) return;
          if (Array.isArray(refreshed) && refreshed.length > 0) {
            setLocalModels(refreshed.filter((m): m is ModelCatalogItem => Boolean(m && typeof m.id === 'string')));
          } else if (picked) {
            setLocalModels((prev) =>
              prev.map((m) => (m.id === picked.id || m.id === targetId ? { ...m, id: targetId, installed: true } : m)),
            );
          }
        },
        onOmlx: props.onOmlx,
        onEngines: props.onEngines,
      });
    } catch (error) {
      notify(errorText(error), 'bad');
    } finally {
      if (mountedRef.current) {
        setDownloadingModel(null);
        setBusy(false);
      }
    }
  };

  const startLocalEngine = async () => {
    if (busy) return;
    setBusy(true);
    try {
      const nextStatus = await call<OmlxStatus>('omlx_start');
      if (nextStatus) props.onOmlx?.(nextStatus);
    } catch (error) {
      notify(errorText(error), 'bad');
    } finally {
      setBusy(false);
    }
  };

  const refresh = async () => {
    if (refreshing || !engines) return;
    setRefreshing(true);
    try {
      await refreshAgyModels();
      props.onEngines((await fetchEngines()) ?? engines);
    } catch (error) {
      notify(errorText(error), 'bad');
    } finally {
      setRefreshing(false);
    }
  };

  const families = new Map<string, NonNullable<typeof cli>['models']>();
  for (const model of cli?.models ?? []) {
    const family = familyOf(model.id);
    families.set(family, [...(families.get(family) ?? []), model]);
  }
  const supported = cli ? effortsFor(cli, cli.model) : [];
  const provider = (engines?.provider ?? 'omlx') as CliProvider;

  const fallbackLocalIds = Array.from(
    new Set(
      [omlx?.activeModel, ...(omlx?.loadedModels ?? [])].filter(
        (id): id is string => typeof id === 'string' && id.trim().length > 0,
      ),
    ),
  );
  const currentLocal = omlx?.activeModel || omlx?.loadedModels[0] || '';
  const baseReadyOptions: { id: string; label: string }[] =
    localModels.length > 0
      ? localModels
          .filter((m) => m.installed)
          .map((m) => ({ id: m.id, label: readyOptionLabel(m) }))
      : fallbackLocalIds.map((id) => ({ id, label: modelShortName(id) || id }));
  const matchedReady = currentLocal ? baseReadyOptions.find((m) => sameLocalModel(m.id, currentLocal)) : undefined;
  const readyLocalOptions: { id: string; label: string }[] =
    currentLocal && !matchedReady
      ? [{ id: currentLocal, label: modelShortName(currentLocal) || currentLocal }, ...baseReadyOptions]
      : baseReadyOptions;
  const downloadableLocalOptions: { id: string; label: string }[] = localModels
    .filter((m) => !m.installed)
    .map((m) => ({ id: m.id, label: downloadOptionLabel(m) }));
  const hasLocalOptions = readyLocalOptions.length > 0 || downloadableLocalOptions.length > 0;
  const selectedLocalModel = downloadingModel
    ? downloadingModel.id
    : matchedReady
      ? matchedReady.id
      : currentLocal
        ? currentLocal
        : (readyLocalOptions[0]?.id ?? '');

  return (
    <div class="studio-tutor" id="studio-tutor-panel">
      {engines && providers.length > 0 && (
        <div class="segmented studio-providers" role="group" aria-label={t('engine.title')}>
          {(['omlx', ...providers] as Provider[]).map((p) => (
            <button
              key={p}
              type="button"
              aria-pressed={(cli && !offline ? engines.provider : 'omlx') === p}
              disabled={busy || (p !== 'omlx' && offline)}
              title={p !== 'omlx' && offline ? t('engine.offlineBlocked') : undefined}
              onClick={() => void choose({ provider: p })}
            >
              {t(PROVIDER_LABEL[p])}
            </button>
          ))}
        </div>
      )}

      {offline && providers.length > 0 && (
        <p class="studio-note">
          {t('studio.offlineHint')}{' '}
          <button type="button" class="button small ghost" disabled={busy} onClick={() => void goOnline()}>
            {t('studio.goOnline')}
          </button>{' '}
          <button type="button" class="button small ghost" disabled={props.locked} onClick={props.onOpenSettings}>
            {t('studio.openSettings')}
          </button>
        </p>
      )}

      {(!cli || offline) && hasLocalOptions && (
        <div class="studio-field">
          <span class="studio-field-label" id="studio-local-model-label">
            {t('engine.model')}
          </span>
          <span class="studio-select">
            <select
              aria-labelledby="studio-local-model-label"
              value={selectedLocalModel}
              disabled={busy}
              onChange={(e) => void chooseLocalModel(e.currentTarget.value)}
            >
              {selectedLocalModel === '' && (
                <option value="" disabled>
                  {t('engine.model')}
                </option>
              )}
              {readyLocalOptions.length > 0 && downloadableLocalOptions.length > 0 ? (
                <>
                  <optgroup label={t('omlx.modelReady')}>
                    {readyLocalOptions.map((m) => (
                      <option key={m.id} value={m.id}>
                        {m.label}
                      </option>
                    ))}
                  </optgroup>
                  <optgroup label={t('studio.available')}>
                    {downloadableLocalOptions.map((m) => (
                      <option key={m.id} value={m.id}>
                        {m.label}
                      </option>
                    ))}
                  </optgroup>
                </>
              ) : readyLocalOptions.length > 0 ? (
                readyLocalOptions.map((m) => (
                  <option key={m.id} value={m.id}>
                    {m.label}
                  </option>
                ))
              ) : (
                downloadableLocalOptions.map((m) => (
                  <option key={m.id} value={m.id}>
                    {m.label}
                  </option>
                ))
              )}
            </select>
            <Icon name="down" size={13} />
          </span>
        </div>
      )}

      {(!cli || offline) && downloadingModel && (
        <div class="install-progress" data-testid="studio-model-progress">
          <Progress
            value={props.progress && !props.progress.error ? props.progress.percent : null}
            label={t('omlx.downloadingModel', { name: downloadingModel.displayName })}
          />
          <p class="studio-note">
            {props.progress && !props.progress.error && props.progress.message
              ? props.progress.message
              : t('omlx.downloadingModel', { name: downloadingModel.displayName })}
            {props.progress && !props.progress.error && props.progress.percent !== null
              ? ` · ${Math.round(props.progress.percent)}%`
              : ''}
          </p>
        </div>
      )}

      {(!cli || offline) && omlx?.installed && !omlx.running && !omlx.loading && (
        <div class="studio-field" data-testid="studio-local-start">
          <span class="studio-note">{t('ai.stopped')}</span>
          <button
            type="button"
            class="button small primary"
            data-action="start-omlx"
            disabled={busy}
            onClick={() => void startLocalEngine()}
          >
            {t('omlx.startEngine')}
          </button>
        </div>
      )}

      {cli && !offline && (
        <>
          <div class="studio-field">
            <span class="studio-field-label" id="studio-model-label">
              {t('engine.model')}
            </span>
            {cli.models.length === 0 ? (
              <p class="studio-note">{cli.error || t('engine.noModels')}</p>
            ) : (
              <span class="studio-select">
                <select
                  aria-labelledby="studio-model-label"
                  value={cli.model ?? ''}
                  disabled={busy}
                  onChange={(e) => void choose({ provider, model: e.currentTarget.value })}
                >
                  {families.size > 1
                    ? [...families].map(([family, models]) => (
                        <optgroup key={family} label={family}>
                          {models.map((m) => (
                            <option key={m.id} value={m.id}>
                              {m.label}
                            </option>
                          ))}
                        </optgroup>
                      ))
                    : cli.models.map((m) => (
                        <option key={m.id} value={m.id}>
                          {m.label}
                        </option>
                      ))}
                </select>
                <Icon name="down" size={13} />
              </span>
            )}
            {provider === 'agy' && (
              <button
                type="button"
                class="icon-button studio-refresh"
                aria-label={t('engine.refresh')}
                title={t('engine.refresh')}
                disabled={refreshing}
                onClick={() => void refresh()}
              >
                <Icon name="reload" size={13} />
              </button>
            )}
          </div>

          {supported.length > 0 && (
            <div class="studio-field">
              <span class="studio-field-label">{t('engine.effort')}</span>
              <div
                class="segmented studio-efforts"
                role="group"
                aria-label={t('engine.effort')}
                style={{ '--efforts': supported.length }}
              >
                {supported.map((effort) => (
                  <button
                    key={effort}
                    type="button"
                    aria-pressed={cli.effort === effort}
                    aria-label={effortLabel(effort)}
                    title={effortLabel(effort)}
                    disabled={busy}
                    onClick={() => void choose({ provider, effort })}
                  >
                    {effortLabel(effort, true)}
                  </button>
                ))}
              </div>
            </div>
          )}
        </>
      )}
    </div>
  );
}

export function StudioMenu(props: StudioMenuProps) {
  const locale = useLocale();
  const [open, setOpen] = useState(false);
  const [tutorOpen, setTutorOpen] = useState(false);
  const [place, setPlace] = useState<Record<string, string>>({});
  const wrap = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const layer = useRef<HTMLDivElement>(null);
  const { update, applying, restart } = useAppUpdate();

  const active = props.profiles?.profiles.find((p) => p.id === props.profiles?.activeProfileId);
  const name = active?.name ?? t('nav.profile');
  const color = profileColor(active?.color ?? '');
  const engine = engineSummary(props.engines, props.omlx);
  const providers = installedProviders(props.engines);
  const staged = update && !props.locked ? update : null;
  const { collapsed } = props;

  const close = useCallback((refocus = true) => {
    setOpen(false);
    if (refocus) trigger.current?.focus();
  }, []);

  /** Leaves the layer before a dialog opens, so the dialog hands focus back to the anchor. */
  const then = (action: () => void) => () => {
    close();
    action();
  };

  // The layer is fixed to the viewport: the rail clips anything that overflows it.
  useLayoutEffect(() => {
    if (!open) return;
    const measure = () => {
      const rect = trigger.current?.getBoundingClientRect();
      if (!rect) return;
      const rtl = document.documentElement.dir === 'rtl';
      const vw = window.innerWidth;
      const vh = window.innerHeight;
      const bottom = collapsed ? vh - rect.bottom : vh - rect.top + 6;
      const start = collapsed ? (rtl ? vw - rect.left : rect.right) + 8 : rtl ? vw - rect.right : rect.left;
      setPlace({
        bottom: `${Math.max(8, bottom)}px`,
        insetInlineStart: `${Math.max(8, start)}px`,
        maxHeight: `${Math.max(240, vh - Math.max(8, bottom) - 12)}px`,
      });
    };
    measure();
    window.addEventListener('resize', measure);
    return () => window.removeEventListener('resize', measure);
  }, [open, collapsed, locale]);

  useEffect(() => {
    if (!open) return;
    layer.current?.querySelector<HTMLElement>(FOCUSABLE)?.focus();
    const outside = (event: PointerEvent) => {
      if (wrap.current && !wrap.current.contains(event.target as Node)) close(false);
    };
    document.addEventListener('pointerdown', outside);
    return () => document.removeEventListener('pointerdown', outside);
  }, [open, close]);

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      close();
      return;
    }
    const target = event.target as HTMLElement;
    if (target.tagName === 'SELECT' || !['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return;
    const items = [...(layer.current?.querySelectorAll<HTMLElement>(FOCUSABLE) ?? [])];
    if (items.length === 0) return;
    event.preventDefault();
    const at = items.indexOf(target);
    const next =
      event.key === 'Home'
        ? 0
        : event.key === 'End'
          ? items.length - 1
          : (at + (event.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length;
    items[next]?.focus();
  };

  const anchorLabel = t('studio.openMenu', { name, engine: engine.title }) + (staged ? ` · ${t('studio.updateDot')}` : '');

  return (
    <div
      class="studio-menu-anchor"
      ref={wrap}
      onFocusOut={(event) => {
        const next = event.relatedTarget as Node | null;
        if (open && next && wrap.current && !wrap.current.contains(next)) close(false);
      }}
    >
      <button
        ref={trigger}
        type="button"
        class="studio-anchor"
        data-testid="studio-menu-trigger"
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-controls={open ? 'studio-menu' : undefined}
        aria-label={anchorLabel}
        title={anchorLabel}
        onClick={() => (open ? close() : setOpen(true))}
      >
        {collapsed ? <Avatar name={name} color={color} /> : <span class="dot" style={{ background: color }} />}
        <span class="studio-anchor-text">
          <span class="studio-anchor-name ellipsis">{name}</span>
          <span class={`studio-anchor-engine ai-${engine.state}`} data-ai={engine.state}>
            <span class="ai-light" />
            <span class="ellipsis">{engine.label}</span>
          </span>
        </span>
        <Icon name="selector" size={14} class="studio-anchor-chevron" />
        {staged && <span class="studio-update-dot" />}
      </button>

      {open && (
        <div
          ref={layer}
          id="studio-menu"
          class={`studio-menu ${collapsed ? 'beside' : ''}`}
          data-testid="studio-menu"
          role="dialog"
          aria-label={t('studio.menu')}
          style={place}
          onKeyDown={onKeyDown}
        >
          <header class="studio-learner">
            <Avatar name={name} color={color} size="large" />
            <strong class="ellipsis">{name}</strong>
          </header>
          <div class="studio-learner-actions">
            <button type="button" class="studio-chip" data-action="switch-learner" onClick={then(props.onSwitchLearner)}>
              <Icon name="user" size={14} />
              <span class="ellipsis">{t('studio.switchLearner')}</span>
            </button>
            <button type="button" class="studio-chip" data-action="learning-profile" onClick={then(props.onLearningProfile)}>
              <Icon name="lesson" size={14} />
              <span class="ellipsis">{t('studio.learningProfile')}</span>
            </button>
          </div>

          <div class="studio-group" role="group" aria-label={t('studio.aiTutor')}>
            {providers.length > 0 || Boolean(props.omlx?.installed) ? (
              <>
                <button
                  type="button"
                  class="studio-row"
                  data-action="ai-tutor"
                  aria-expanded={tutorOpen}
                  aria-controls="studio-tutor-panel"
                  onClick={() => setTutorOpen((v) => !v)}
                >
                  <Icon name="spark" />
                  <span class="ellipsis">{t('studio.aiTutor')}</span>
                  <span class={`studio-row-value ai-${engine.state}`}>
                    <span class="ai-light" />
                    <span class="ellipsis">{engine.label}</span>
                  </span>
                  <Icon name={tutorOpen ? 'down' : 'chevron'} size={13} class="studio-row-end" />
                </button>
                {tutorOpen && (
                  <TutorPanel
                    engines={props.engines}
                    omlx={props.omlx}
                    progress={props.progress}
                    onEngines={props.onEngines}
                    onOpenSettings={then(props.onOpenSettings)}
                    locked={props.locked}
                    onOmlx={props.onOmlx}
                  />
                )}
              </>
            ) : (
              <div class="studio-row static" data-action="ai-tutor">
                <Icon name="cpu" />
                <span class="ellipsis">{t('studio.aiTutor')}</span>
                <span class={`studio-row-value ai-${engine.state}`}>
                  <span class="ai-light" />
                  <span class="ellipsis">{engine.title}</span>
                </span>
              </div>
            )}
          </div>

          <div class="studio-group studio-prefs" role="group" aria-label={t('studio.preferences')}>
            <label class="studio-select studio-language" title={t('nav.languageTitle')}>
              <Icon name="globe" size={14} />
              <select
                aria-label={t('common.language')}
                value={locale}
                onChange={(e) => props.onLanguage(e.currentTarget.value as Locale)}
              >
                {LANGUAGES.map((l) => (
                  <option key={l.code} value={l.code} lang={l.code}>
                    {l.native}
                  </option>
                ))}
              </select>
              <Icon name="down" size={13} />
            </label>
            <div class="segmented studio-theme" role="group" aria-label={t('studio.theme')}>
              <button
                type="button"
                aria-pressed={props.theme === 'light'}
                aria-label={t('app.toLight')}
                title={t('app.toLight')}
                onClick={() => props.onTheme('light')}
              >
                <Icon name="sun" size={14} />
              </button>
              <button
                type="button"
                aria-pressed={props.theme === 'dark'}
                aria-label={t('app.toDark')}
                title={t('app.toDark')}
                onClick={() => props.onTheme('dark')}
              >
                <Icon name="moon" size={14} />
              </button>
            </div>
            <div class="segmented studio-skin" role="group" aria-label={t('studio.skin')}>
              {(
                [
                  ['classic', 'studio.skinClassic'],
                  ['modern', 'studio.skinModern'],
                  ['minimalist', 'studio.skinMinimalist'],
                ] as const
              ).map(([id, labelKey]) => (
                <button
                  key={id}
                  type="button"
                  aria-pressed={(props.skin ?? 'classic') === id}
                  onClick={() => props.onSkin?.(id)}
                >
                  <span class="ellipsis">{t(labelKey)}</span>
                </button>
              ))}
            </div>
          </div>

          <div class="studio-group" role="group" aria-label={t('studio.classroom')}>
            {props.kioskAvailable && (
              <Row
                icon="lock"
                action="kiosk"
                label={props.locked ? t('app.kioskLocked') : t('nav.kiosk')}
                title={props.locked ? t('app.kioskUnlockTitle') : t('app.kioskShortcut')}
                onClick={then(props.onToggleKiosk)}
              >
                <kbd dir="ltr">⌘⇧L</kbd>
              </Row>
            )}
            {(props.onToggleCast || props.onOpenCastStage) && (
              <Row
                icon="airdrop"
                action="receive-cast"
                label={t('studio.cast')}
                onClick={then(() => {
                  if (props.cast?.running) (props.onOpenCastStage ?? props.onToggleCast)?.();
                  else (props.onToggleCast ?? props.onOpenCastStage)?.();
                })}
              >
                {props.cast?.running && (
                  <span class="studio-row-value ai-ready">
                    <span class="ai-light" />
                    <span class="ellipsis">{props.cast.connectedDevice ?? t('cast.ready')}</span>
                  </span>
                )}
              </Row>
            )}
            {props.onShare && (
              <Row icon="airdrop" action="share" label={t('nav.share')} title={t('nav.shareTitle')} onClick={then(props.onShare)} />
            )}
          </div>

          {staged && (
            <div class="studio-update" role="status" title={staged.notes || t('update.whenAway')}>
              <Icon name="download" size={14} />
              <span class="ellipsis">{t('update.ready', { version: staged.version })}</span>
              <button type="button" class="button small" data-action="restart" disabled={applying} onClick={() => void restart()}>
                {applying ? t('update.restarting') : t('update.restart')}
              </button>
            </div>
          )}

          <div class="studio-group">
            <Row
              icon="settings"
              action="settings"
              label={t('studio.settings')}
              disabled={props.locked}
              title={props.locked ? t('studio.settingsLocked') : undefined}
              onClick={then(props.onOpenSettings)}
            >
              <Icon name={props.locked ? 'lock' : 'chevron'} size={13} class="studio-row-end" />
            </Row>
          </div>
        </div>
      )}
    </div>
  );
}
