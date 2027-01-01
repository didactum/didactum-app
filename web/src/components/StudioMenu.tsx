// The one place every non-learning knob lives. At rest it is a quiet anchor at the foot of the
// rail: who is studying and which tutor answers. Opened, it is a single keyboard-navigable layer
// that works the same in Kiosk Mode (the AI engine, language and theme never need the password)
// and in right-to-left Arabic. Anything deeper is one more step away, in Settings & Updates.

import type { ComponentChildren } from 'preact';
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { useAppUpdate } from '../hooks/useAppUpdate';
import { announceCancelled, expectCancel, pauseDownload, useDownloadCancel, wasPaused } from '../hooks/useDownloadCancel';
import { LANGUAGES, type Locale, type MessageKey, t, useLocale } from '../i18n';
import {
  activateLocalModel,
  activeCli,
  applySelection,
  type CliProvider,
  effortsFor,
  engineSummary,
  type Engines,
  installedProviders,
  isCancelledError,
  type Selection,
} from '../lib/engines';
import { servedModel, tierLabel, tierOf } from '../lib/format';
import type { AgyEffort, CastStatus, InstallProgress, ModelCatalogItem, LocalEngineStatus, ProfilesState, Theme } from '../types';
import { Icon, type IconName } from './Icons';
import { findLocalModel, LocalModelPicker, runnable } from './LocalModelPicker';
import { profileColor } from './ProfileSwitcher';
import { hasTiers, ProviderSwitch, TierPicker, TutorDownload } from './TierPicker';
import { notify } from './ui';

export interface StudioMenuProps {
  profiles: ProfilesState | null;
  engines: Engines | null;
  localEngine: LocalEngineStatus | null;
  progress?: InstallProgress | null;
  theme: Theme;
  /** Kiosk Mode is on: everything here still works; only Settings & Updates waits for the educator. */
  locked: boolean;
  /** Kiosk Mode is available on this Mac (its status has loaded). */
  kioskAvailable: boolean;
  /** The rail is collapsed to icons: the anchor shrinks to the learner's avatar. */
  collapsed: boolean;
  onEngines: (next: Engines) => void;
  onLocalEngine?: (next: LocalEngineStatus) => void;
  onClearProgress?: () => void;
  onTheme: (theme: Theme) => void;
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

/** This Mac's four tiers, or a cloud tutor's model and effort. Kiosk Mode never hides them. */
function TutorPanel(props: {
  engines: Engines | null;
  localEngine: LocalEngineStatus | null;
  progress?: InstallProgress | null;
  onEngines: (next: Engines) => void;
  onLocalEngine?: (next: LocalEngineStatus) => void;
  onClearProgress?: () => void;
  onOpenSettings: () => void;
  locked?: boolean;
}) {
  const { engines, localEngine } = props;
  const [busy, setBusy] = useState(false);
  const [localModels, setLocalModels] = useState<ModelCatalogItem[] | null>(null);
  /** What the running download is for, as the learner chose it. */
  const [downloading, setDownloading] = useState<string | null>(null);
  const [downloadingRepoId, setDownloadingRepoId] = useState<string | null>(null);
  const mountedRef = useRef(true);
  const providers = installedProviders(engines);
  const cli = activeCli(engines);
  const offline = engines?.offlineMode ?? localEngine?.offlineMode ?? false;
  const localShown = !cli || offline;

  /** Re-reads the list; `false` when there was nothing to replace it with. */
  const loadModels = async (): Promise<boolean> => {
    const items = await call<ModelCatalogItem[]>('local_engine_models').catch(() => null);
    if (!mountedRef.current) return false;
    if (!Array.isArray(items) || items.length === 0) {
      setLocalModels((prev) => prev ?? []);
      return false;
    }
    setLocalModels(runnable(items.filter((m): m is ModelCatalogItem => Boolean(m && typeof m.id === 'string'))));
    return true;
  };

  useEffect(() => {
    mountedRef.current = true;
    void loadModels();
    return () => {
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
      const status = await call<LocalEngineStatus>('local_engine_set_offline_mode', { offline: false });
      props.onLocalEngine?.(status);
      await call('update_settings', { offlineMode: false });
      props.onEngines({ ...engines, offlineMode: false });
    } catch (error) {
      notify(errorText(error), 'bad');
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  };

  /** Goes on with the paused download. */
  const [paused, setPaused] = useState<(() => void) | null>(null);
  const { cancelling: cancellingDownload, cancel: cancelDownload } = useDownloadCancel({
    cancelled: () => props.onClearProgress?.(),
    failed: (reason) => notify(errorText(reason), 'bad'),
  });

  const chooseLocalModel = async (picked: ModelCatalogItem, download: string) => {
    if (busy) return;
    setBusy(true);
    setPaused(null);
    expectCancel();
    setDownloading(null);
    if (!picked.installed) {
      setDownloading(download);
      setDownloadingRepoId(picked.repoId);
    }
    try {
      await activateLocalModel({
        modelId: picked.id,
        model: picked,
        engines,
        installed: localEngine?.installed,
        onAfterDownload: async (targetId) => {
          if (!(await loadModels()) && mountedRef.current) {
            setLocalModels((prev) =>
              (prev ?? []).map((m) => (m.id === picked.id || m.id === targetId ? { ...m, id: targetId, installed: true } : m)),
            );
          }
        },
        onLocalEngine: props.onLocalEngine,
        onEngines: props.onEngines,
      });
      // Moving between a connected server and this Mac changes what each row offers.
      await loadModels();
    } catch (error) {
      if (isCancelledError(error) && wasPaused()) {
        setPaused(() => () => void chooseLocalModel(picked, download));
      } else if (isCancelledError(error)) {
        props.onClearProgress?.();
        announceCancelled();
      } else {
        notify(errorText(error), 'bad');
      }
    } finally {
      if (mountedRef.current) {
        if (!wasPaused()) {
          setDownloading(null);
          setDownloadingRepoId(null);
        }
        setBusy(false);
      }
    }
  };

  const families = new Map<string, NonNullable<typeof cli>['models']>();
  for (const model of cli?.models ?? []) {
    const family = familyOf(model.id);
    families.set(family, [...(families.get(family) ?? []), model]);
  }
  const supported = cli ? effortsFor(cli, cli.model) : [];
  const provider = (engines?.provider ?? 'local_engine') as CliProvider;

  const activeId = localShown && engines?.provider !== 'custom' ? servedModel(localEngine) : null;

  return (
    <div class="studio-tutor" id="studio-tutor-panel">
      <ProviderSwitch engines={engines} offline={offline} busy={busy} onPick={(p) => void choose({ provider: p })} />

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

      {localShown &&
        localModels &&
        (hasTiers(localModels) ? (
          <TierPicker
            models={localModels}
            selected={tierOf(findLocalModel(localModels, activeId))}
            disabled={busy}
            onPick={(tier, model) => void chooseLocalModel(model, t('tier.downloading', { tier: tierLabel(tier) }))}
          />
        ) : (
          <LocalModelPicker
            models={localModels}
            status={localEngine}
            activeId={activeId}
            disabled={busy}
            onPick={(model) => void chooseLocalModel(model, t('localEngine.downloadingModel', { name: model.displayName }))}
          />
        ))}
      {downloading && (
        <TutorDownload
          label={downloading}
          progress={props.progress}
          paused={paused !== null}
          onPause={() => void pauseDownload((reason) => notify(errorText(reason), 'bad'), downloadingRepoId)}
          onResume={paused ?? undefined}
          onCancel={() => {
            const wasPausedNow = paused !== null;
            void cancelDownload(downloadingRepoId, { paused: wasPausedNow }).then((ok) => {
              if (ok && wasPausedNow) {
                setPaused(null);
                setDownloading(null);
                setDownloadingRepoId(null);
              }
            });
          }}
          cancelling={cancellingDownload}
        />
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
  const engine = engineSummary(props.engines, props.localEngine);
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
            {providers.length > 0 || Boolean(props.localEngine?.installed) ? (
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
                    localEngine={props.localEngine}
                    progress={props.progress}
                    onEngines={props.onEngines}
                    onClearProgress={props.onClearProgress}
                    onOpenSettings={then(props.onOpenSettings)}
                    locked={props.locked}
                    onLocalEngine={props.onLocalEngine}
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
