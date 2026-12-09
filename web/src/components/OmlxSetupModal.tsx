// First-run setup and the learner-first Settings drawer. Nothing here is required to study:
// the library, search and review all work without a model.

import { useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { switchUpdateChannel } from '../hooks/useAppUpdate';
import { t } from '../i18n';
import {
  activateLocalModel,
  activeCli,
  cliLabel,
  type Engines,
  tutorName as engineTutorName,
} from '../lib/engines';
import {
  aiStatus,
  groupModelsByFamily,
  isGenericTutor,
  managedExternally as isManagedExternally,
  modelShortName,
  servedModel,
  versionLabel,
} from '../lib/format';
import type {
  AppUpdateStatus,
  InstallProgress,
  KioskStatus,
  ModelCatalogItem,
  OmlxStatus,
  OmlxUpdateInfo,
  Settings,
  Theme,
  UpdateChannel,
} from '../types';
import { Icon } from './Icons';
import { IconButton, Modal, notify, Progress } from './ui';

const CHANNELS = [
  ['stable', 'omlx.channelStable'],
  ['beta', 'omlx.channelBeta'],
  ['nightly', 'omlx.channelNightly'],
] as const;

const gigabytes = (value: number) => `${value >= 100 ? Math.round(value) : Math.round(value * 10) / 10} GB`;

export function OmlxSetupModal(props: {
  firstRun: boolean;
  status: OmlxStatus | null;
  engines?: Engines | null;
  progress: InstallProgress | null;
  theme: Theme;
  onStatus: (status: OmlxStatus) => void;
  onEngines?: (next: Engines) => void;
  onTheme: (theme: Theme) => void;
  onClearProgress: () => void;
  onClose: () => void;
}) {
  const { status, progress } = props;
  const [models, setModels] = useState<ModelCatalogItem[] | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [path, setPath] = useState('');
  const [update, setUpdate] = useState<OmlxUpdateInfo | null>(null);
  const [appUpdate, setAppUpdate] = useState<AppUpdateStatus | null>(null);
  const [updateSource, setUpdateSource] = useState('');
  const [apiKey, setApiKey] = useState('');
  const [apiKeySet, setApiKeySet] = useState(false);
  const [diagnostics, setDiagnostics] = useState(true);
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
  // True only when Didactum itself is actually using local on-device AI (not agy or Claude).
  const localActive = cli === null;
  const tutorName = engineTutorName(effectiveEngines, status);

  const refresh = async () => {
    try {
      const [next, list] = await Promise.all([call<OmlxStatus>('omlx_status'), call<ModelCatalogItem[]>('omlx_models')]);
      if (!mountedRef.current) return;
      props.onStatus(next);
      setModels(list);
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
      setApiKeySet(Boolean(s.omlxApiKeySet));
      setDiagnostics(s.telemetryEnabled ?? true);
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

  const run = async (key: string, work: () => Promise<unknown>) => {
    const op = ++activeOpRef.current;
    if (key === 'start') cancellingRef.current = false;
    setBusy(key);
    setError(null);
    props.onClearProgress();
    try {
      await work();
    } catch (reason) {
      if (mountedRef.current && !(key === 'start' && cancellingRef.current)) {
        setError(errorText(reason));
      }
    } finally {
      if (mountedRef.current && activeOpRef.current === op) {
        setBusy(null);
        await refresh();
      }
    }
  };

  const command = (key: string, cmd: string, args: Record<string, unknown> = {}) =>
    run(key, async () => props.onStatus(await call<OmlxStatus>(cmd, args)));

  const cancelStart = () => {
    cancellingRef.current = true;
    void command('stop', 'omlx_stop');
  };

  const selectLocalModel = (model: ModelCatalogItem) =>
    run(model.installed ? `model:${model.id}` : `get:${model.repoId}`, () =>
      activateLocalModel({
        modelId: model.id,
        model,
        engines: props.engines,
        onOmlx: props.onStatus,
        onEngines: props.onEngines,
      }),
    );

  const setOffline = (offline: boolean) =>
    run('offline', async () => {
      props.onStatus(await call<OmlxStatus>('omlx_set_offline_mode', { offline }));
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
  const installing = busy === 'install' || busy === 'uv';
  const managedExternally = isManagedExternally(status);
  const updating = busy === 'update';
  const activeLocalId = servedModel(status);
  const installedModels = (models ?? [])
    .filter((m) => m.installed)
    .sort((a, b) => Number(b.id === activeLocalId) - Number(a.id === activeLocalId));
  const downloadableModels = (models ?? []).filter((m) => !m.installed);
  const allModels = [...installedModels, ...downloadableModels];
  const defaultSelectedId =
    (activeLocalId && allModels.some((m) => m.id === activeLocalId) ? activeLocalId : null) ??
    installedModels[0]?.id ??
    downloadableModels.find((m) => m.recommendedForHost)?.id ??
    downloadableModels[0]?.id ??
    '';
  const [pickedModelId, setPickedModelId] = useState<string>('');
  const selectedModelId = pickedModelId && allModels.some((m) => m.id === pickedModelId)
    ? pickedModelId
    : defaultSelectedId;
  const selectedModel = allModels.find((m) => m.id === selectedModelId) ?? null;
  const downloadingModel =
    busy?.startsWith('get:') ? allModels.find((m) => `get:${m.repoId}` === busy) ?? null : null;

  const optionLabel = (model: ModelCatalogItem) => {
    const parts = [model.displayName];
    if (model.sizeGb > 0) parts.push(gigabytes(model.sizeGb));
    if (model.recommendedForHost && installedModels.length === 0) parts.push(t('omlx.recommended'));
    return parts.join(' · ');
  };

  const headerSubtitle = (() => {
    if (props.firstRun) {
      return t('omlx.private', { tutor: isGenericTutor(tutorName) ? t('omlx.yourTutor') : tutorName });
    }
    if (cli && effectiveEngines) {
      const provider = effectiveEngines.provider === 'claude' ? t('engine.claude') : t('engine.agy');
      const model = cliLabel(effectiveEngines) ?? provider;
      return effectiveOffline ? `${model} · ${t('ai.offline')}` : t('omlx.tutorVia', { model, provider });
    }
    const loaded = servedModel(status);
    if (status?.running && loaded) {
      const model = models?.find((m) => m.id === loaded)?.displayName || modelShortName(loaded);
      return t('omlx.tutorLocal', { model });
    }
    return aiStatus(status).label;
  })();

  const appUpdateLine = (u: AppUpdateStatus | null): string => {
    if (!u) return t('omlx.notChecked');
    if (u.state === 'ready') return t('omlx.appReadyShort', { version: u.latestVersion ?? u.currentVersion });
    if (u.state === 'available') return t('omlx.appAvailableShort', { version: u.latestVersion ?? u.currentVersion });
    if (u.state === 'up_to_date') return t('omlx.appUpToDateShort', { version: u.currentVersion });
    if (u.message) return u.message;
    return u.currentVersion ? t('omlx.appUpdatesBody', { version: u.currentVersion }) : t('omlx.notChecked');
  };

  const bar = (label: string) =>
    progress && !progress.error ? (
      <div class="install-progress">
        <Progress value={progress.percent} label={label} />
        <p>{progress.message}</p>
      </div>
    ) : (
      <div class="install-progress">
        <Progress value={null} label={label} />
      </div>
    );

  return (
    <Modal label={t('omlx.label')} class="drawer" onClose={props.onClose}>
      <header class="drawer-head">
        <div>
          <h2>{t(props.firstRun ? 'omlx.setUp' : 'omlx.settings')}</h2>
          <p>{headerSubtitle}</p>
        </div>
        <IconButton icon="close" label={t('common.close')} onClick={props.onClose} />
      </header>

      <div class="drawer-body">
        {props.firstRun && (
          <button type="button" class="button ghost wide" onClick={props.onClose}>
            <Icon name="library" />
            {t('omlx.explore')}
          </button>
        )}

        {/* Closing the drawer does not stop a transfer: show it when the drawer comes back. */}
        {busy === null && progress && !progress.done && bar(t('omlx.transfer'))}
        {(error ?? status?.lastError) && (
          <p ref={alertRef} class="notice bad" role="alert">
            <Icon name="alert" />
            <span>{error ?? status?.lastError}</span>
          </p>
        )}

        <section>
          <h3>{t('omlx.appearance')}</h3>
          <div class="toggle">
            <strong>{t('omlx.theme')}</strong>
            <div class="segmented" role="group" aria-label={t('omlx.theme')}>
              <button type="button" aria-pressed={props.theme === 'dark'} onClick={() => props.onTheme('dark')}>
                {t('omlx.darkShort')}
              </button>
              <button type="button" aria-pressed={props.theme === 'light'} onClick={() => props.onTheme('light')}>
                {t('omlx.lightShort')}
              </button>
            </div>
          </div>
        </section>

        <section>
          <h3>{t('omlx.onDeviceAi')}</h3>
          {!status?.installed && !managedExternally && (
            <>
              <button
                type="button"
                class="button primary wide"
                disabled={busy !== null}
                onClick={() => void command('install', 'omlx_install')}
              >
                <Icon name="download" size={14} />
                {t('omlx.install')}
              </button>
              {installing && bar(t('omlx.installing'))}
            </>
          )}

          {models === null ? (
            <p class="rail-hint">{t(managedExternally ? 'omlx.checkingModels' : 'omlx.readingCatalog')}</p>
          ) : installedModels.length === 0 && downloadableModels.length === 0 ? (
            managedExternally ? (
              <p class="rail-hint">
                {status?.activeModel ? t('omlx.serving', { model: status.activeModel }) : t('omlx.waiting')}
              </p>
            ) : null
          ) : (
            <div class="model-picker">
              <div class="model-picker-row">
                <span class="studio-select model-picker-select">
                  <select
                    aria-label={t('engine.model')}
                    value={selectedModelId}
                    disabled={busy !== null}
                    onChange={(e) => {
                      const nextId = e.currentTarget.value;
                      setPickedModelId(nextId);
                      const chosen = allModels.find((m) => m.id === nextId);
                      if (chosen) void selectLocalModel(chosen);
                    }}
                  >
                    {installedModels.length > 0 && (
                      <optgroup label={t('omlx.modelReady')}>
                        {installedModels.map((m) => (
                          <option key={m.id} value={m.id}>
                            {optionLabel(m)}
                          </option>
                        ))}
                      </optgroup>
                    )}
                    {groupModelsByFamily(downloadableModels).map((group) => (
                      <optgroup key={group.family} label={group.label}>
                        {group.models.map((m) => (
                          <option key={m.id} value={m.id}>
                            {optionLabel(m)}
                          </option>
                        ))}
                      </optgroup>
                    ))}
                  </select>
                  <Icon name="down" size={13} />
                </span>
                {selectedModel && (localActive && activeLocalId === selectedModel.id ? (
                  <span class="found model-picker-status">
                    <Icon name="check" />
                    {t('omlx.inUse')}
                  </span>
                ) : (
                  <button
                    type="button"
                    class={`button small ${selectedModel.installed ? 'primary' : ''}`}
                    disabled={busy !== null}
                    onClick={() => void selectLocalModel(selectedModel)}
                  >
                    {t('omlx.useModel')}
                  </button>
                ))}
              </div>
              {downloadingModel && bar(t('omlx.downloadingModel', { name: downloadingModel.displayName }))}
            </div>
          )}

          {managedExternally && (
            <form
              class="import"
              onSubmit={(e) => {
                e.preventDefault();
                void run('api-key', async () => {
                  const key = apiKey.trim();
                  props.onStatus(await call<OmlxStatus>('omlx_set_api_key', { apiKey: key || null }));
                  setApiKey('');
                  setApiKeySet(Boolean(key));
                });
              }}
            >
              <label>
                {t('omlx.apiKey')}
                <input
                  type="password"
                  value={apiKey}
                  placeholder={apiKeySet ? '••••••••' : t('omlx.apiKeyPlaceholder')}
                  autocomplete="off"
                  spellcheck={false}
                  onInput={(e) => setApiKey(e.currentTarget.value)}
                />
              </label>
              <button type="submit" class="button" disabled={busy !== null || (!apiKey.trim() && !apiKeySet)}>
                {apiKey.trim() || !apiKeySet ? t('common.save') : t('omlx.apiKeyClear')}
              </button>
            </form>
          )}

          {(status?.installed || managedExternally) && (
            <div class="engine">
              <span>
                <strong>
                  {status?.running
                    ? t(status.loading ? 'omlx.engineLoading' : 'omlx.runningShort')
                    : t('omlx.stoppedShort')}
                </strong>
              </span>
              {managedExternally ? (
                <button
                  type="button"
                  class="button small"
                  disabled={busy !== null}
                  onClick={() => void run('refresh', async () => {})}
                >
                  {t('omlx.refresh')}
                </button>
              ) : status?.running ? (
                <button
                  type="button"
                  class="button small"
                  disabled={busy !== null}
                  onClick={() => void command('stop', 'omlx_stop')}
                >
                  {t('omlx.stopEngine')}
                </button>
              ) : (
                <button
                  type="button"
                  class="button small primary"
                  disabled={busy !== null && busy !== 'start'}
                  onClick={() => (busy === 'start' ? cancelStart() : void command('start', 'omlx_start'))}
                >
                  {busy === 'start' ? t('omlx.cancelStart') : t('omlx.startEngine')}
                </button>
              )}
            </div>
          )}
        </section>

        <section>
          <h3>{t('omlx.privacy')}</h3>
          <label class="toggle">
            <span>
              <strong>{t('omlx.strict')}</strong>
              <small>{t('omlx.strictBody')}</small>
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
            <span>
              <strong>{t('omlx.diagnostics')}</strong>
              <small>{t('omlx.diagnosticsHint')}</small>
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

        <section>
          <h3>{t('omlx.appUpdates')}</h3>
          <div class="toggle">
            <span>
              <strong>{t('omlx.channel')}</strong>{' '}
              {appUpdate?.currentVersion && <span class="badge">v{appUpdate.currentVersion}</span>}
              {kioskLocked && (
                <small>
                  <Icon name="lock" size={12} /> {t('omlx.kioskLocked')}
                </small>
              )}
            </span>
            <div class="segmented" role="group" aria-label={t('omlx.channel')}>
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
              {t('omlx.returnStable')}
            </button>
          )}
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
                {busy === 'app-stage' ? t('omlx.downloading') : t('omlx.updateShort')}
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
                {busy === 'app-check' ? t('common.checking') : t('omlx.checkShort')}
              </button>
            )}
          </div>
        </section>

        <details class="disclosure">
          <summary>{t('omlx.advanced')}</summary>
          <div class="disclosure-body">
            {hardware && (
              <dl class="hardware">
                <div>
                  <dt>{t('omlx.ram')}</dt>
                  <dd>{gigabytes(hardware.totalRamGb)}</dd>
                </div>
                <div>
                  <dt>macOS</dt>
                  <dd>{hardware.macosVersion}</dd>
                </div>
                <div>
                  <dt>{t('omlx.disk')}</dt>
                  <dd>{gigabytes(hardware.freeDiskGb)}</dd>
                </div>
                <div>
                  <dt>{t('omlx.budget')}</dt>
                  <dd>{gigabytes(hardware.recommendedRamBudgetGb)}</dd>
                </div>
              </dl>
            )}
            {hardware && !hardware.isAppleSilicon && (
              <p class="notice bad">{t('omlx.needsAppleSilicon')}</p>
            )}

            {status?.installed ? (
              <>
                <div class="version-row">
                  <p class="found">
                    <Icon name="check" />
                    oMLX {versionLabel(status.omlxVersion) || t('omlx.detected')}
                    {status.installSource ? ` (${status.installSource})` : ''}
                  </p>
                  {!managedExternally && !status.offlineMode && (
                    <button
                      type="button"
                      class="button small"
                      disabled={busy !== null}
                      onClick={() =>
                        void run('check', async () => {
                          const info = await call<OmlxUpdateInfo>('omlx_check_update');
                          setUpdate(info);
                          if (!info.updateAvailable) notify(t('omlx.upToDate'));
                        })
                      }
                    >
                      {busy === 'check' ? t('common.checking') : t('omlx.checkUpdate')}
                    </button>
                  )}
                </div>
                {status.baseUrl && <p class="rail-hint">{t('omlx.endpoint', { url: status.baseUrl })}</p>}
                {!managedExternally && status.offlineMode && <p class="rail-hint">{t('omlx.offlineNoCheck')}</p>}
                {update?.updateAvailable &&
                  (update.managedByDidactum ? (
                    <button
                      type="button"
                      class="button primary wide"
                      disabled={busy !== null}
                      onClick={() =>
                        void run('update', async () => {
                          props.onStatus(await call<OmlxStatus>('omlx_update'));
                          setUpdate(null);
                          notify(t('omlx.updated'));
                        })
                      }
                    >
                      <Icon name="download" size={14} />
                      {t('omlx.updateTo', { version: versionLabel(update.latestVersion) })}
                    </button>
                  ) : (
                    <p class="rail-hint">{t('omlx.updateElsewhere', { version: versionLabel(update.latestVersion) })}</p>
                  ))}
                {updating && bar(t('omlx.updating'))}
              </>
            ) : (
              <div class="stack">
                {/* The app image first (precompiled Metal kernels); a Python wheel via uv if no image fits. */}
                <button
                  type="button"
                  class="link"
                  disabled={busy !== null}
                  onClick={() => void command('uv', 'omlx_install', { method: 'uv' })}
                >
                  {t('omlx.installUv')}
                </button>
                <button
                  type="button"
                  class="link"
                  disabled={busy !== null}
                  onClick={() => void run('detect', async () => {})}
                >
                  {t('omlx.detectAgain')}
                </button>
              </div>
            )}

            {!managedExternally && (
              <form
                class="import"
                onSubmit={(e) => {
                  e.preventDefault();
                  if (!path.trim()) return;
                  void run('import', async () => {
                    const model = await call<ModelCatalogItem>('omlx_import_local_model', { path: path.trim() });
                    setPath('');
                    notify(t('omlx.imported', { name: model.displayName }));
                  });
                }}
              >
                <label>
                  {t('omlx.importLabel')}
                  <input value={path} placeholder="/Volumes/Drive/model-folder" spellcheck={false} onInput={(e) => setPath(e.currentTarget.value)} />
                </label>
                <button type="submit" class="button" disabled={busy !== null || !path.trim()}>
                  {t('omlx.import')}
                </button>
              </form>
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
                {t('omlx.updateSource')}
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
          </div>
        </details>
      </div>
    </Modal>
  );
}
