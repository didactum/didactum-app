// The learner-first Settings drawer. Nothing here is required to study:
// the library, search and review all work without a model.

import { useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText, refreshAgyModels } from '../api';
import { switchUpdateChannel } from '../hooks/useAppUpdate';
import { announceCancelled, expectCancel, pauseDownload, useDownloadCancel, wasPaused } from '../hooks/useDownloadCancel';
import { type MessageKey, t, tn } from '../i18n';
import {
  activateLocalModel,
  activeCli,
  applySelection,
  cliLabel,
  type Engines,
  fetchEngines,
  isCancelledError,
  type Selection,
} from '../lib/engines';
import {
  aiStatus,
  gigabytes,
  managedExternally as isManagedExternally,
  servedModel,
  tierLabel,
  tierOf,
  versionLabel,
} from '../lib/format';
import type {
  AppUpdateStatus,
  InstallProgress,
  KioskStatus,
  ModelCatalogItem,
  ModelCleanupReport,
  LocalEngineStatus,
  Settings,
  Skin,
  Theme,
  UpdateChannel,
} from '../types';
import { CustomServerPicker } from './CustomServerPicker';
import { Icon } from './Icons';
import { findLocalModel, folderId, LocalModelPicker, runnable } from './LocalModelPicker';
import { hasTiers, ProviderSwitch, TierPicker, TutorDownload } from './TierPicker';
import { IconButton, Modal, notify, Tabs } from './ui';
import { CustomInstructions } from './CustomInstructions';

const CHANNELS = [
  ['stable', 'localEngine.channelStable'],
  ['beta', 'localEngine.channelBeta'],
  ['nightly', 'localEngine.channelNightly'],
] as const;

const TABS: [string, MessageKey][] = [
  ['models', 'settings.models'],
  ['general', 'settings.general'],
  ['appearance', 'settings.appearance'],
  ['advanced', 'work.advanced'],
];

const THEMES = [
  ['light', 'localEngine.lightShort'],
  ['dark', 'localEngine.darkShort'],
] as const;

const SKINS = [
  ['classic', 'studio.skinClassic'],
  ['modern', 'studio.skinModern'],
  ['minimalist', 'studio.skinMinimalist'],
] as const;

const MCP_CLIENT_CONFIG = JSON.stringify(
  { mcpServers: { didactum: { command: '/Applications/Didactum.app/Contents/MacOS/didactum-mcp' } } },
  null,
  2,
);

async function copyMcpConfig() {
  try {
    await navigator.clipboard.writeText(MCP_CLIENT_CONFIG);
    notify(t('chat.copied'));
  } catch {
    notify(t('common.copyFailed'), 'bad');
  }
}

export function LocalEngineSetupModal(props: {
  status: LocalEngineStatus | null;
  engines?: Engines | null;
  progress: InstallProgress | null;
  theme: Theme;
  skin: Skin;
  onTheme: (theme: Theme) => void;
  onSkin: (skin: Skin) => void;
  onStatus: (status: LocalEngineStatus) => void;
  onEngines?: (next: Engines) => void;
  onClearProgress: () => void;
  /** The models on this Mac may have changed. */
  onModelsChanged?: () => void;
  /** Show the first steps again. */
  onReplay?: () => void;
  onClose: () => void;
}) {
  const { status, progress } = props;
  const [tab, setTab] = useState('models');
  const [models, setModels] = useState<ModelCatalogItem[] | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  /** What the running download is for, as the learner chose it. */
  const [downloading, setDownloading] = useState<string | null>(null);
  const [downloadingRepoId, setDownloadingRepoId] = useState<string | null>(null);
  const [deletingModelId, setDeletingModelId] = useState<string | null>(null);
  const [confirmDeleteAll, setConfirmDeleteAll] = useState(false);
  /** Bumped to take back a row's open remove confirm. */
  const [rowConfirmReset, setRowConfirmReset] = useState(0);
  const [error, setError] = useState<string | null>(null);
  /** The model that did not arrive or start, until it is tried again. */
  const [failure, setFailure] = useState<{ targetId: string; message: string; onRetry: () => void } | null>(null);
  const [path, setPath] = useState('');
  const [appUpdate, setAppUpdate] = useState<AppUpdateStatus | null>(null);
  const [updateSource, setUpdateSource] = useState('');
  const [apiKey, setApiKey] = useState('');
  const [apiKeySet, setApiKeySet] = useState(false);
  const [diagnostics, setDiagnostics] = useState(true);
  const [instructions, setInstructions] = useState<string | null>(null);
  const [awake, setAwake] = useState(true);
  const [kioskLocked, setKioskLocked] = useState(false);
  const cancellingRef = useRef(false);
  const activeOpRef = useRef(0);
  const mountedRef = useRef(true);
  const alertRef = useRef<HTMLParagraphElement>(null);

  useEffect(() => {
    if (error) {
      alertRef.current?.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
    }
  }, [error]);

  const effectiveOffline = status?.offlineMode ?? props.engines?.offlineMode ?? false;
  const effectiveEngines = props.engines ? { ...props.engines, offlineMode: effectiveOffline } : null;
  const cli = activeCli(effectiveEngines);
  const localShown = !cli || effectiveOffline;
  const activeId = localShown && effectiveEngines?.provider !== 'custom' ? servedModel(status) : null;

  const refresh = async () => {
    try {
      // The status probe identifies a connected server, which the model list depends on.
      const next = await call<LocalEngineStatus>('local_engine_status');
      if (!mountedRef.current) return;
      props.onStatus(next);
      const list = await call<ModelCatalogItem[]>('local_engine_models');
      if (!mountedRef.current) return;
      setModels(runnable(list));
    } catch (reason) {
      if (mountedRef.current) setError(errorText(reason));
    }
  };

  useEffect(() => {
    mountedRef.current = true;
    void refresh();
    call<Settings>('get_settings').then((s) => {
      if (!mountedRef.current) return;
      setUpdateSource(s.updateUrl ?? '');
      setApiKeySet(Boolean(s.localEngineApiKeySet));
      setDiagnostics(s.telemetryEnabled ?? true);
      setInstructions(s.customInstructions ?? '');
      setAwake(s.keepAwake ?? true);
    }, () => {});
    call<AppUpdateStatus>('app_update_status').then((st) => {
      if (mountedRef.current) setAppUpdate(st);
    }, () => {});
    call<KioskStatus>('kiosk_status').then((kiosk) => {
      if (mountedRef.current) setKioskLocked(Boolean(kiosk?.active));
    }, () => {});
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const run = async (key: string, work: () => Promise<unknown>, failed?: (message: string) => void) => {
    const op = ++activeOpRef.current;
    if (key === 'start') cancellingRef.current = false;
    setBusy(key);
    setError(null);
    props.onClearProgress();
    try {
      await work();
    } catch (reason) {
      if (key === 'model' && !isCancelledError(reason)) failed?.(errorText(reason));
      if (mountedRef.current) {
        if (key === 'start' && cancellingRef.current) {
          // User cancelled engine start.
        } else if (key === 'model' && isCancelledError(reason) && wasPaused()) {
          // Its bar stays, with the way to go on.
        } else if (key === 'model' && isCancelledError(reason)) {
          props.onClearProgress();
          announceCancelled();
        } else {
          setError(errorText(reason));
        }
      } else if (key === 'model' && !isCancelledError(reason)) {
        // The drawer was closed on a running download.
        notify(errorText(reason), 'bad');
      }
    } finally {
      if (mountedRef.current && activeOpRef.current === op) {
        setBusy(null);
        await refresh();
      }
    }
  };

  const command = (key: string, cmd: string, args: Record<string, unknown> = {}) =>
    run(key, async () => props.onStatus(await call<LocalEngineStatus>(cmd, args)));

  const cancelStart = () => {
    cancellingRef.current = true;
    void command('stop', 'local_engine_stop');
  };

  /** Goes on with the paused download. */
  const [paused, setPaused] = useState<(() => void) | null>(null);
  const { cancelling: cancellingDownload, cancel: cancelDownload } = useDownloadCancel({
    cancelled: props.onClearProgress,
    failed: (reason) => (mountedRef.current ? setError(errorText(reason)) : notify(errorText(reason), 'bad')),
  });

  /** Work that adds or removes models, wholly or only in part when it fails. */
  const changesModels = async <T,>(work: () => Promise<T>): Promise<T> => {
    try {
      return await work();
    } finally {
      props.onModelsChanged?.();
    }
  };

  const choose = (model: ModelCatalogItem, download: string) => {
    setPaused(null);
    setFailure(null);
    expectCancel();
    setDownloading(null);
    if (!model.installed) {
      setDownloading(download);
      setDownloadingRepoId(model.repoId);
    }
    const activate = () =>
      activateLocalModel({
        modelId: model.id,
        model,
        engines: props.engines,
        installed: status?.installed,
        onLocalEngine: props.onStatus,
        onEngines: props.onEngines,
      });
    void run(
      'model',
      () => (model.installed ? activate() : changesModels(activate)),
      (message) => mountedRef.current && setFailure({ targetId: model.id, message, onRetry: () => choose(model, download) }),
    ).finally(() => {
      if (!mountedRef.current) return;
      if (wasPaused()) {
        setPaused(() => () => choose(model, download));
      } else {
        setDownloading(null);
        setDownloadingRepoId(null);
      }
    });
  };

  const deleteModel = (model: ModelCatalogItem) => {
    setDeletingModelId(model.id);
    void run('delete-model', async () => {
      const report = await changesModels(() =>
        call<ModelCleanupReport>('local_engine_delete_model', { modelId: folderId(model) }),
      );
      const freed = gigabytes((report?.reclaimedBytes ?? 0) / 1e9);
      notify(t('model.removedToast', { name: model.displayName || model.shortName, size: freed }));
    }).finally(() => {
      if (mountedRef.current) setDeletingModelId(null);
    });
  };

  const deleteAllModels = () => {
    setConfirmDeleteAll(false);
    void run('delete-all-models', async () => {
      const report = await changesModels(() => call<ModelCleanupReport>('local_engine_delete_all_models'));
      const count = report?.removedCount ?? 0;
      const freed = gigabytes((report?.reclaimedBytes ?? 0) / 1e9);
      notify(tn('model.removedAllToast', count, { size: freed }));
    });
  };

  const select = (next: Selection) =>
    run('engine', async () => {
      if (props.engines) props.onEngines?.(await applySelection(props.engines, next));
    });

  const reread = () =>
    run('refresh', async () => {
      if (props.engines?.agy?.installed) await refreshAgyModels();
      const found = await fetchEngines();
      if (found) props.onEngines?.(found);
    });

  const setOffline = (offline: boolean) =>
    run('offline', async () => {
      props.onStatus(await call<LocalEngineStatus>('local_engine_set_offline_mode', { offline }));
      await call('update_settings', { offlineMode: offline });
      if (props.engines && props.onEngines) {
        props.onEngines({ ...props.engines, offlineMode: offline });
      }
      setAppUpdate(await call<AppUpdateStatus>('app_update_status'));
    });

  const channel = appUpdate?.channel ?? 'stable';
  const follow = (next: UpdateChannel) =>
    run('channel', async () => {
      try {
        const staged = await switchUpdateChannel(next);
        if (mountedRef.current) setAppUpdate(staged);
      } catch (reason) {
        // The choice is saved even when the new channel cannot be read yet.
        const current = await call<AppUpdateStatus>('app_update_status');
        if (mountedRef.current) setAppUpdate(current);
        throw reason;
      }
    });

  const hardware = status?.hardware;
  const managedExternally = isManagedExternally(status);
  const canManageModels = !managedExternally && !kioskLocked;
  useEffect(() => {
    if (busy !== null || !canManageModels) setConfirmDeleteAll(false);
  }, [busy, canManageModels]);
  const localInstalled = (models ?? []).filter((m) => m.installed && Boolean(m.localPath));
  const totalLocalGb = localInstalled.reduce((sum, m) => sum + (m.sizeGb || 0), 0);

  const headerSubtitle = (() => {
    if (cli && effectiveEngines) {
      const provider = effectiveEngines.provider === 'claude' ? t('engine.claude') : t('engine.agy');
      const model = cliLabel(effectiveEngines) ?? provider;
      return effectiveOffline ? `${model} · ${t('ai.offline')}` : t('localEngine.tutorVia', { model, provider });
    }
    const loaded = servedModel(status);
    if (status?.running && loaded) {
      const model = findLocalModel(models ?? [], loaded)?.displayName || status.servedModelName || loaded;
      return t('localEngine.tutorLocal', { model });
    }
    return aiStatus(status).label;
  })();

  const appUpdateLine = (u: AppUpdateStatus | null): string => {
    if (!u) return t('localEngine.notChecked');
    if (u.state === 'ready') return t('localEngine.appReadyShort', { version: u.latestVersion ?? u.currentVersion });
    if (u.state === 'available') return t('localEngine.appAvailableShort', { version: u.latestVersion ?? u.currentVersion });
    if (u.state === 'up_to_date') return t('localEngine.appUpToDateShort', { version: u.currentVersion });
    if (u.message) return u.message;
    return u.currentVersion ? t('localEngine.appUpdatesBody', { version: u.currentVersion }) : t('localEngine.notChecked');
  };

  return (
    <Modal label={t('localEngine.settings')} class="drawer" onClose={props.onClose}>
      <header class="drawer-head">
        <div>
          <h2>{t('localEngine.settings')}</h2>
          <p>{headerSubtitle}</p>
        </div>
        <IconButton icon="close" label={t('common.close')} onClick={props.onClose} />
      </header>

      <div class="drawer-body">
        {/* Closing the drawer does not stop a transfer: show it when the drawer comes back. */}
        {busy === null && paused === null && progress && !progress.done && (
          <TutorDownload
            label={t('localEngine.transfer')}
            progress={progress}
            onCancel={() => void cancelDownload()}
            cancelling={cancellingDownload}
          />
        )}
        {(error ?? status?.lastError) && (
          <p ref={alertRef} class="notice bad" role="alert">
            <Icon name="alert" />
            <span>{error ?? status?.lastError}</span>
          </p>
        )}

        <Tabs label={t('localEngine.settings')} tabs={TABS.map(([id, key]) => ({ id, label: t(key) }))} at={tab} onAt={setTab}>
          {tab === 'models' && (
            <section>
              {!effectiveOffline && (
                <ProviderSwitch
                  engines={props.engines ?? null}
                  offline={false}
                  busy={busy !== null}
                  onPick={(provider) => void select({ provider })}
                />
              )}
              {hardware && !hardware.isAppleSilicon && <p class="notice bad">{t('localEngine.needsAppleSilicon')}</p>}
              {localShown &&
                (models === null ? (
                  <p class="rail-hint">{t('localEngine.readingCatalog')}</p>
                ) : (
                  <>
                    {hasTiers(models) && (
                      <TierPicker
                        models={models}
                        selected={tierOf(findLocalModel(models, activeId))}
                        disabled={busy !== null}
                        onPick={(tier, model) => choose(model, t('tier.downloading', { tier: tierLabel(tier) }))}
                      />
                    )}
                    {downloading && (
                      <TutorDownload
                        label={downloading}
                        progress={progress}
                        paused={paused !== null}
                        onPause={() => void pauseDownload((reason) => setError(errorText(reason)), downloadingRepoId)}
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
                    <details
                      class="model-disclosure"
                      onToggle={(e) => {
                        if (e.currentTarget.open) return;
                        setConfirmDeleteAll(false);
                        setRowConfirmReset((n) => n + 1);
                      }}
                    >
                      <summary>{t('model.choose')}</summary>
                      <LocalModelPicker
                        models={models}
                        status={status}
                        activeId={activeId}
                        disabled={busy !== null}
                        onPick={(model) => choose(model, t('localEngine.downloadingModel', { name: model.displayName }))}
                        onDelete={canManageModels ? deleteModel : undefined}
                        onConfirmDelete={() => setConfirmDeleteAll(false)}
                        confirmReset={rowConfirmReset}
                        deletingId={deletingModelId}
                        failure={failure}
                      />
                      {canManageModels && localInstalled.length > 0 && (
                        <div class="model-storage-footer" data-testid="model-storage-footer">
                          <span class="model-storage-size">
                            {t('model.storageUsed', { size: gigabytes(totalLocalGb) })}
                          </span>
                          {confirmDeleteAll ? (
                            <span class="model-delete-confirm">
                              <button
                                type="button"
                                class="button small danger"
                                data-action="confirm-delete-all-models"
                                disabled={busy !== null}
                                onClick={deleteAllModels}
                              >
                                {t('model.deleteAllConfirm')}
                              </button>
                              <button
                                type="button"
                                class="button small ghost"
                                data-action="cancel-delete-all-models"
                                disabled={busy !== null}
                                onClick={() => setConfirmDeleteAll(false)}
                              >
                                {t('common.cancel')}
                              </button>
                            </span>
                          ) : (
                            <button
                              type="button"
                              class="button small ghost"
                              data-action="delete-all-models"
                              disabled={busy !== null}
                              onClick={() => {
                                setConfirmDeleteAll(true);
                                setRowConfirmReset((n) => n + 1);
                              }}
                            >
                              {t('model.cleanUpAll')}
                            </button>
                          )}
                        </div>
                      )}
                    </details>
                  </>
                ))}
            </section>
          )}
          {tab === 'general' && (
            <>
              <section>
                <label class="toggle">
                  <span>
                    <strong>{t('localEngine.strict')}</strong>
                    <small>{t('localEngine.strictBody')}</small>
                  </span>
                  <input
                    type="checkbox"
                    role="switch"
                    checked={status?.offlineMode ?? true}
                    disabled={busy !== null || kioskLocked}
                    onChange={(e) => void setOffline(e.currentTarget.checked)}
                  />
                </label>
                <label class="toggle">
                  <strong>{t('prefs.awake')}</strong>
                  <input
                    type="checkbox"
                    role="switch"
                    checked={awake}
                    disabled={busy !== null || kioskLocked}
                    onChange={(e) => {
                      const on = e.currentTarget.checked;
                      void run('awake', async () => {
                        await call('update_settings', { keepAwake: on });
                        setAwake(on);
                      });
                    }}
                  />
                </label>
                <label class="toggle">
                  <span>
                    <strong>{t('localEngine.diagnostics')}</strong>
                    <small>{t('localEngine.diagnosticsHint')}</small>
                  </span>
                  <input
                    type="checkbox"
                    role="switch"
                    checked={diagnostics}
                    disabled={busy !== null}
                    onChange={(e) => {
                      const enabled = e.currentTarget.checked;
                      void run('diagnostics', async () => {
                        await call('update_settings', { telemetryEnabled: enabled });
                        setDiagnostics(enabled);
                      });
                    }}
                  />
                </label>
              </section>
              {instructions !== null && !kioskLocked && (
                <section>
                  <CustomInstructions saved={instructions} />
                </section>
              )}
              <section>
                <h3>{t('localEngine.appUpdates')}</h3>
                <div class="engine">
                  <span>
                    <strong>{appUpdateLine(appUpdate)}</strong>
                  </span>
                  {appUpdate?.state === 'ready' ? (
                    <button
                      type="button"
                      class="button small primary"
                      disabled={busy !== null || kioskLocked}
                      onClick={() => void run('app-apply', async () => void (await call('app_update_apply')))}
                    >
                      {busy === 'app-apply' ? t('update.restarting') : t('update.restart')}
                    </button>
                  ) : appUpdate?.state === 'blocked' && appUpdate?.dmgPath ? (
                    <button
                      type="button"
                      class="button small primary"
                      disabled={busy !== null || kioskLocked}
                      onClick={() => void run('app-open-installer', async () => void (await call('app_update_open_installer')))}
                    >
                      {t('update.openInstaller')}
                    </button>
                  ) : appUpdate?.state === 'available' ? (
                    <button
                      type="button"
                      class="button small primary"
                      disabled={busy !== null}
                      onClick={() =>
                        void run('app-stage', async () => {
                          try {
                            setAppUpdate(await call<AppUpdateStatus>('app_update_stage'));
                          } catch (reason) {
                            const current = await call<AppUpdateStatus>('app_update_status').catch(() => null);
                            if (mountedRef.current && current) setAppUpdate(current);
                            throw reason;
                          }
                        })
                      }
                    >
                      {busy === 'app-stage' ? t('localEngine.downloading') : t('localEngine.updateShort')}
                    </button>
                  ) : (
                    <button
                      type="button"
                      class="button small"
                      disabled={busy !== null}
                      onClick={() =>
                        void run('app-check', async () => {
                          const checked = await call<AppUpdateStatus>('app_update_check');
                          if (mountedRef.current) setAppUpdate(checked);
                          if (checked.state === 'available') {
                            try {
                              const staged = await call<AppUpdateStatus>('app_update_stage');
                              if (mountedRef.current) setAppUpdate(staged);
                            } catch (reason) {
                              const current = await call<AppUpdateStatus>('app_update_status').catch(() => null);
                              if (mountedRef.current && current) setAppUpdate(current);
                              throw reason;
                            }
                          }
                        })
                      }
                    >
                      {busy === 'app-check' ? t('common.checking') : t('localEngine.checkShort')}
                    </button>
                  )}
                </div>
              </section>
              {props.onReplay && !kioskLocked && (
                <button type="button" class="link" onClick={props.onReplay}>
                  {t('tour.replay')}
                </button>
              )}
            </>
          )}
          {tab === 'appearance' && (
            <section>
              <div class="toggle">
                <strong>{t('studio.theme')}</strong>
                <div class="segmented" role="group" aria-label={t('studio.theme')}>
                  {THEMES.map(([id, label]) => (
                    <button key={id} type="button" aria-pressed={props.theme === id} onClick={() => props.onTheme(id)}>
                      {t(label)}
                    </button>
                  ))}
                </div>
              </div>
              <div class="toggle">
                <strong>{t('studio.skin')}</strong>
                <div class="segmented" role="group" aria-label={t('studio.skin')}>
                  {SKINS.map(([id, label]) => (
                    <button key={id} type="button" aria-pressed={props.skin === id} onClick={() => props.onSkin(id)}>
                      {t(label)}
                    </button>
                  ))}
                </div>
              </div>
            </section>
          )}
          {tab === 'advanced' && (
            <div class="disclosure-body">
              {props.engines?.custom && props.onEngines && (
                <CustomServerPicker custom={props.engines.custom} busy={busy !== null} onUse={(next) => void select(next)} />
              )}
              <div class="engine">
                <span>
                  <strong>{t('localEngine.engine')}</strong>
                  <small>
                    {status?.running
                      ? t(status.loading ? 'localEngine.engineLoading' : 'localEngine.runningShort')
                      : t('localEngine.stoppedShort')}
                    {status?.localEngineVersion && ` · ${versionLabel(status.localEngineVersion)}`}
                  </small>
                </span>
                <button type="button" class="button small" disabled={busy !== null} onClick={() => void reread()}>
                  {t('localEngine.refresh')}
                </button>
                {!status?.installed || managedExternally ? null : status.running ? (
                  <button
                    type="button"
                    class="button small"
                    disabled={busy !== null}
                    onClick={() => void command('stop', 'local_engine_stop')}
                  >
                    {t('localEngine.stopEngine')}
                  </button>
                ) : (
                  <button
                    type="button"
                    class="button small primary"
                    disabled={busy !== null && busy !== 'start'}
                    onClick={() => (busy === 'start' ? cancelStart() : void command('start', 'local_engine_start'))}
                  >
                    {busy === 'start' ? t('localEngine.cancelStart') : t('localEngine.startEngine')}
                  </button>
                )}
              </div>
              {managedExternally && (
                <form
                  class="import"
                  onSubmit={(e) => {
                    e.preventDefault();
                    void run('api-key', async () => {
                      const key = apiKey.trim();
                      props.onStatus(await call<LocalEngineStatus>('local_engine_set_api_key', { apiKey: key || null }));
                      setApiKey('');
                      setApiKeySet(Boolean(key));
                    });
                  }}
                >
                  <label>
                    {t('localEngine.apiKey')}
                    <input
                      type="password"
                      value={apiKey}
                      placeholder={apiKeySet ? '••••••••' : t('localEngine.apiKeyPlaceholder')}
                      autocomplete="off"
                      spellcheck={false}
                      onInput={(e) => setApiKey(e.currentTarget.value)}
                    />
                  </label>
                  <button type="submit" class="button" disabled={busy !== null || (!apiKey.trim() && !apiKeySet)}>
                    {apiKey.trim() || !apiKeySet ? t('common.save') : t('localEngine.apiKeyClear')}
                  </button>
                </form>
              )}
              {hardware && (
                <dl class="hardware">
                  <div>
                    <dt>{t('localEngine.ram')}</dt>
                    <dd>{gigabytes(hardware.totalRamGb)}</dd>
                  </div>
                  <div>
                    <dt>macOS</dt>
                    <dd>{hardware.macosVersion}</dd>
                  </div>
                  <div>
                    <dt>{t('localEngine.disk')}</dt>
                    <dd>{gigabytes(hardware.freeDiskGb)}</dd>
                  </div>
                  <div>
                    <dt>{t('localEngine.budget')}</dt>
                    <dd>{gigabytes(hardware.recommendedRamBudgetGb)}</dd>
                  </div>
                </dl>
              )}
              {status?.baseUrl && <p class="rail-hint">{t('localEngine.endpoint', { url: status.baseUrl })}</p>}

              {!managedExternally && (
                <form
                  class="import"
                  onSubmit={(e) => {
                    e.preventDefault();
                    if (!path.trim()) return;
                    void run('import', async () => {
                      const model = await changesModels(() =>
                        call<ModelCatalogItem>('local_engine_import_local_model', { path: path.trim() }),
                      );
                      setPath('');
                      notify(t('localEngine.imported', { name: model.displayName }));
                    });
                  }}
                >
                  <label>
                    {t('localEngine.importLabel')}
                    <input value={path} placeholder="/Volumes/Drive/model-folder" spellcheck={false} onInput={(e) => setPath(e.currentTarget.value)} />
                  </label>
                  <button type="submit" class="button" disabled={busy !== null || !path.trim()}>
                    {t('localEngine.import')}
                  </button>
                </form>
              )}

              <div class="toggle">
                <span>
                  <strong>{t('localEngine.channel')}</strong>
                  {kioskLocked && (
                    <small>
                      <Icon name="lock" size={12} /> {t('localEngine.kioskLocked')}
                    </small>
                  )}
                </span>
                <div class="segmented" role="group" aria-label={t('localEngine.channel')}>
                  {CHANNELS.map(([id, label]) => (
                    <button
                      key={id}
                      type="button"
                      aria-pressed={channel === id}
                      disabled={busy !== null || kioskLocked}
                      onClick={() => void (channel !== id && follow(id))}
                    >
                      {t(label)}
                    </button>
                  ))}
                </div>
              </div>
              {channel !== 'stable' && (
                <button type="button" class="link" disabled={busy !== null || kioskLocked} onClick={() => void follow('stable')}>
                  {t('localEngine.returnStable')}
                </button>
              )}
              <form
                class="import"
                onSubmit={(e) => {
                  e.preventDefault();
                  void run('app-source', async () => {
                    await call('app_update_set_source', { source: updateSource.trim() || null });
                    setAppUpdate(await call<AppUpdateStatus>('app_update_check'));
                  });
                }}
              >
                <label>
                  {t('localEngine.updateSource')}
                  <input
                    value={updateSource}
                    placeholder="/Volumes/Dist/didactum or http://host:8765/latest.json"
                    spellcheck={false}
                    onInput={(e) => setUpdateSource(e.currentTarget.value)}
                  />
                </label>
                <button type="submit" class="button" disabled={busy !== null || kioskLocked}>
                  {t('common.save')}
                </button>
              </form>
              <button
                type="button"
                class="button small ghost"
                data-action="copy-mcp"
                title={t('localEngine.copyMcpHint')}
                onClick={() => void copyMcpConfig()}
              >
                {t('localEngine.copyMcp')}
              </button>
            </div>
          )}
        </Tabs>
      </div>
    </Modal>
  );
}
