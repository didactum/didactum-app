// First-run setup and the Local AI settings drawer. Nothing here is required to study:
// the library, search and review all work without a model.

import { useEffect, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { t } from '../i18n';
import {
  aiStatus,
  groupModelsByFamily,
  isGenericTutor,
  managedExternally as isManagedExternally,
  tutorDisplayName,
  versionLabel,
} from '../lib/format';
import type { AppUpdateStatus, InstallProgress, ModelCatalogItem, OmlxStatus, OmlxUpdateInfo, Settings, Theme } from '../types';
import { Icon } from './Icons';
import { IconButton, Modal, notify, Progress } from './ui';

const gigabytes = (value: number) => `${value >= 100 ? Math.round(value) : Math.round(value * 10) / 10} GB`;

export function OmlxSetupModal(props: {
  firstRun: boolean;
  status: OmlxStatus | null;
  progress: InstallProgress | null;
  theme: Theme;
  onStatus: (status: OmlxStatus) => void;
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
  const [diagnostics, setDiagnostics] = useState(true);
  const tutorName = tutorDisplayName(status);

  const refresh = async () => {
    try {
      const [next, list] = await Promise.all([call<OmlxStatus>('omlx_status'), call<ModelCatalogItem[]>('omlx_models')]);
      props.onStatus(next);
      setModels(list);
    } catch (reason) {
      setError(errorText(reason));
    }
  };

  useEffect(() => {
    void refresh();
    call<Settings>('get_settings').then((s) => {
      setUpdateSource(s.updateUrl ?? '');
      setDiagnostics(s.telemetryEnabled ?? true);
    }, () => {});
    call<AppUpdateStatus>('app_update_status').then(setAppUpdate, () => {});
  }, []);

  const run = async (key: string, work: () => Promise<unknown>) => {
    setBusy(key);
    setError(null);
    props.onClearProgress();
    try {
      await work();
    } catch (reason) {
      setError(errorText(reason));
    } finally {
      setBusy(null);
      await refresh();
    }
  };

  const command = (key: string, cmd: string, args: Record<string, unknown> = {}) =>
    run(key, async () => props.onStatus(await call<OmlxStatus>(cmd, args)));

  const setOffline = (offline: boolean) =>
    run('offline', async () => {
      props.onStatus(await call<OmlxStatus>('omlx_set_offline_mode', { offline }));
      await call('update_settings', { offlineMode: offline });
      setAppUpdate(await call<AppUpdateStatus>('app_update_status'));
    });

  const hardware = status?.hardware;
  const installing = busy === 'install' || busy === 'uv';
  const appUpdateLine = (u: AppUpdateStatus | null): string | null => {
    if (!u) return null;
    if (u.state === 'ready') return t('omlx.appReady', { version: u.latestVersion ?? '' });
    if (u.state === 'available') return t('omlx.appAvailable', { version: u.latestVersion ?? '' });
    if (u.state === 'up_to_date') return t('omlx.appUpToDate', { version: u.currentVersion });
    return u.message ?? null;
  };
  const managedExternally = isManagedExternally(status);
  const updating = busy === 'update';
  const servedModels = (models ?? []).filter((m) => m.installed);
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
          <p>
            {props.firstRun
              ? t('omlx.private', { tutor: isGenericTutor(tutorName) ? t('omlx.yourTutor') : tutorName })
              : aiStatus(status).label}
          </p>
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
        {/* Closing the drawer does not stop a transfer: show it when the drawer comes back. */}
        {busy === null && progress && !progress.done && bar(t('omlx.transfer'))}
        {(error ?? status?.lastError) && (
          <p class="notice bad" role="alert">
            <Icon name="alert" />
            <span>{error ?? status?.lastError}</span>
          </p>
        )}

        {managedExternally ? (
          <>
            <section>
              <h3>{t('omlx.connected')}</h3>
              <p class="found">
                <Icon name="check" />
                {t('omlx.ready')}
                {status?.installSource ? ` · ${status.installSource}` : ''}
              </p>
              {status?.baseUrl && <p class="rail-hint">{t('omlx.endpoint', { url: status.baseUrl })}</p>}
              <p class="rail-hint">{t('omlx.managed')}</p>
            </section>

            <section>
              <h3>{t('omlx.activeModel')}</h3>
              {models === null ? (
                <p class="rail-hint">{t('omlx.checkingModels')}</p>
              ) : servedModels.length > 0 ? (
                <ul class="models">
                  {servedModels.map((model) => {
                    const activeModel =
                      status?.activeModel === model.id ||
                      (!status?.activeModel && status?.loadedModels?.[0] === model.id);
                    return (
                      <li key={model.id} class={activeModel ? 'active' : ''}>
                        <div class="model-name">
                          <strong>{model.displayName}</strong>
                          {model.supportsVision && <span class="badge">{t('omlx.vision')}</span>}
                        </div>
                        <p class="model-meta">
                          <span>{model.id}</span>
                          <span>{model.fitLabel}</span>
                        </p>
                        <div class="model-actions">
                          {activeModel ? (
                            <span class="found">
                              <Icon name="check" />
                              {t('omlx.inUse')}
                            </span>
                          ) : (
                            <button
                              type="button"
                              class="button small primary"
                              disabled={busy !== null}
                              onClick={() => void command('model', 'omlx_set_active_model', { modelId: model.id })}
                            >
                              {t('omlx.useModel')}
                            </button>
                          )}
                        </div>
                      </li>
                    );
                  })}
                </ul>
              ) : (
                <p class="rail-hint">
                  {status?.activeModel
                    ? t('omlx.serving', { model: status.activeModel })
                    : t('omlx.waiting')}
                </p>
              )}
              <div class="engine">
                <span>
                  <strong>{t(status?.running ? (status.loading ? 'omlx.engineLoading' : 'omlx.engineConnected') : 'omlx.engineUnreachable')}</strong>
                  {status?.activeModel && <small>{status.activeModel}</small>}
                </span>
                <button type="button" class="button" disabled={busy !== null} onClick={() => void run('refresh', async () => {})}>
                  {t('omlx.refresh')}
                </button>
              </div>
              <div class="toggle">
                <strong>{t('omlx.theme')}</strong>
                <div class="segmented" role="group" aria-label={t('omlx.theme')}>
                  <button type="button" aria-pressed={props.theme === 'dark'} onClick={() => props.onTheme('dark')}>
                    {t('omlx.dark')}
                  </button>
                  <button type="button" aria-pressed={props.theme === 'light'} onClick={() => props.onTheme('light')}>
                    {t('omlx.light')}
                  </button>
                </div>
              </div>
            </section>
          </>
        ) : (
          <>
            <section>
              <h3>{t('omlx.step1')}</h3>
              {status?.installed ? (
                <>
                  <div class="version-row">
                    <p class="found">
                      <Icon name="check" />
                      oMLX {versionLabel(status.omlxVersion) || t('omlx.detected')}
                      {status.installSource ? ` (${status.installSource})` : ''}
                    </p>
                    {!status.offlineMode && (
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
                  {status.offlineMode && <p class="rail-hint">{t('omlx.offlineNoCheck')}</p>}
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
                  <button type="button" class="button primary wide" disabled={busy !== null} onClick={() => void command('install', 'omlx_install')}>
                    <Icon name="download" size={14} />
                    {t('omlx.install')}
                  </button>
                  <button type="button" class="link" disabled={busy !== null} onClick={() => void command('uv', 'omlx_install', { method: 'uv' })}>
                    {t('omlx.installUv')}
                  </button>
                  <button type="button" class="link" disabled={busy !== null} onClick={() => void run('detect', async () => {})}>
                    {t('omlx.detectAgain')}
                  </button>
                </div>
              )}
              {installing && bar(t('omlx.installing'))}
            </section>

            <section>
              <h3>{t('omlx.step2')}</h3>
              {models === null && <p class="rail-hint">{t('omlx.readingCatalog')}</p>}
              {groupModelsByFamily(models ?? []).map((group) => (
                <div class="model-group" key={group.family}>
                  <h4>{group.label}</h4>
                  <ul class="models">
                    {group.models.map((model) => {
                      const activeModel = status?.activeModel === model.id;
                      const downloading = busy === `get:${model.repoId}`;
                      return (
                        <li key={model.id} class={activeModel ? 'active' : ''}>
                          <div class="model-name">
                            <strong>{model.displayName}</strong>
                            {model.recommendedForHost && <span class="badge due">{t('omlx.recommended')}</span>}
                          </div>
                          <p class="model-meta">
                            <span>{gigabytes(model.sizeGb)}</span>
                            {model.minRamGb > 0 && <span class="badge">{t('omlx.ramBadge', { n: model.minRamGb })}</span>}
                            {model.supportsVision && <span class="badge">{t('omlx.vision')}</span>}
                            <span>{model.fitLabel}</span>
                          </p>
                          <div class="model-actions">
                            {!model.installed ? (
                              <button
                                type="button"
                                class={`button small ${model.recommendedForHost ? 'primary' : ''}`}
                                disabled={busy !== null}
                                onClick={() => void run(`get:${model.repoId}`, () => call('omlx_download_model', { repoId: model.repoId }))}
                              >
                                <Icon name="download" size={13} />
                                {t('omlx.download')}
                              </button>
                            ) : activeModel ? (
                              <span class="found">
                                <Icon name="check" />
                                {t('omlx.inUse')}
                              </span>
                            ) : (
                              <button
                                type="button"
                                class="button small primary"
                                disabled={busy !== null}
                                onClick={() => void command('model', 'omlx_set_active_model', { modelId: model.id })}
                              >
                                {t('omlx.useModel')}
                              </button>
                            )}
                          </div>
                          {downloading && bar(t('omlx.downloadingModel', { name: model.displayName }))}
                        </li>
                      );
                    })}
                  </ul>
                </div>
              ))}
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
            </section>

            <section>
              <h3>{t('omlx.step3')}</h3>
              <div class="engine">
                <span>
                  <strong>{status?.running ? t(status.loading ? 'omlx.engineLoading' : 'omlx.engineRunning') : t('ai.stopped')}</strong>
                  {status?.activeModel && <small>{status.activeModel}</small>}
                </span>
                {status?.running ? (
                  <button type="button" class="button" disabled={busy !== null} onClick={() => void command('stop', 'omlx_stop')}>
                    {t('omlx.stopEngine')}
                  </button>
                ) : (
                  <button
                    type="button"
                    class="button primary"
                    disabled={!status?.installed || (busy !== null && busy !== 'start')}
                    onClick={() => (busy === 'start' ? void command('stop', 'omlx_stop') : void command('start', 'omlx_start'))}
                  >
                    {busy === 'start' ? t('omlx.cancelStart') : t('omlx.startEngine')}
                  </button>
                )}
              </div>
              <div class="toggle">
                <strong>{t('omlx.theme')}</strong>
                <div class="segmented" role="group" aria-label={t('omlx.theme')}>
                  <button type="button" aria-pressed={props.theme === 'dark'} onClick={() => props.onTheme('dark')}>
                    {t('omlx.dark')}
                  </button>
                  <button type="button" aria-pressed={props.theme === 'light'} onClick={() => props.onTheme('light')}>
                    {t('omlx.light')}
                  </button>
                </div>
              </div>
            </section>
          </>
        )}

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
              disabled={busy !== null}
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
          <p class="rail-hint">{t('omlx.appUpdatesBody', { version: appUpdate?.currentVersion ?? '' })}</p>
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
            <button type="submit" class="button" disabled={busy !== null}>
              {t('common.save')}
            </button>
          </form>
          <div class="engine">
            <span>
              <strong>{appUpdateLine(appUpdate) ?? t('omlx.notChecked')}</strong>
            </span>
            {appUpdate?.state === 'ready' ? (
              <button
                type="button"
                class="button"
                disabled={busy !== null}
                onClick={() => void run('app-apply', async () => void (await call('app_update_apply')))}
              >
                {busy === 'app-apply' ? t('update.restarting') : t('update.restart')}
              </button>
            ) : appUpdate?.state === 'available' ? (
              <button
                type="button"
                class="button primary"
                disabled={busy !== null}
                onClick={() => void run('app-stage', async () => setAppUpdate(await call<AppUpdateStatus>('app_update_stage')))}
              >
                {busy === 'app-stage' ? t('omlx.downloading') : t('omlx.downloadUpdate')}
              </button>
            ) : (
              <button
                type="button"
                class="button"
                disabled={busy !== null}
                onClick={() => void run('app-check', async () => setAppUpdate(await call<AppUpdateStatus>('app_update_check')))}
              >
                {busy === 'app-check' ? t('common.checking') : t('omlx.checkNow')}
              </button>
            )}
          </div>
        </section>
      </div>
    </Modal>
  );
}
