// First-run setup and the Local AI settings drawer. Nothing here is required to study:
// the library, search and review all work without a model.

import { useEffect, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { aiStatus, groupModelsByFamily, managedExternally as isManagedExternally, tutorDisplayName, versionLabel } from '../lib/format';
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
    });

  const hardware = status?.hardware;
  const installing = busy === 'install' || busy === 'uv';
  const appUpdateLine = (u: AppUpdateStatus | null): string | null => {
    if (!u) return null;
    if (u.state === 'ready') return `Didactum ${u.latestVersion} is ready. Restart from the banner to apply it.`;
    if (u.state === 'available') return `Didactum ${u.latestVersion} is available.`;
    if (u.state === 'up_to_date') return `Didactum ${u.currentVersion} is up to date.`;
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
    <Modal label="Local AI setup" class="drawer" onClose={props.onClose}>
      <header class="drawer-head">
        <div>
          <h2>{props.firstRun ? 'Set up your tutor' : 'Local AI settings'}</h2>
          <p>
            {props.firstRun
              ? `${tutorName === 'Tutor' ? 'Your tutor' : tutorName} runs entirely on this Mac. Nothing you study leaves it.`
              : aiStatus(status).label}
          </p>
        </div>
        <IconButton icon="close" label="Close" onClick={props.onClose} />
      </header>

      <div class="drawer-body">
        {props.firstRun && (
          <button type="button" class="button ghost wide" onClick={props.onClose}>
            <Icon name="library" />
            Explore Offline Library First
          </button>
        )}

        {hardware && (
          <dl class="hardware">
            <div>
              <dt>RAM</dt>
              <dd>{gigabytes(hardware.totalRamGb)}</dd>
            </div>
            <div>
              <dt>macOS</dt>
              <dd>{hardware.macosVersion}</dd>
            </div>
            <div>
              <dt>Free Disk</dt>
              <dd>{gigabytes(hardware.freeDiskGb)}</dd>
            </div>
            <div>
              <dt>Recommended Budget</dt>
              <dd>{gigabytes(hardware.recommendedRamBudgetGb)}</dd>
            </div>
          </dl>
        )}
        {hardware && !hardware.isAppleSilicon && (
          <p class="notice bad">Local inference needs an Apple Silicon Mac. The library and review still work.</p>
        )}
        {/* Closing the drawer does not stop a transfer: show it when the drawer comes back. */}
        {busy === null && progress && !progress.done && bar('Transfer in progress')}
        {(error ?? status?.lastError) && (
          <p class="notice bad" role="alert">
            <Icon name="alert" />
            <span>{error ?? status?.lastError}</span>
          </p>
        )}

        {managedExternally ? (
          <>
            <section>
              <h3>Connected engine</h3>
              <p class="found">
                <Icon name="check" />
                oMLX ready{status?.installSource ? ` · ${status.installSource}` : ''}
              </p>
              {status?.baseUrl && <p class="rail-hint">Endpoint: {status.baseUrl}</p>}
              <p class="rail-hint">
                Managed by this Mac&rsquo;s environment. Didactum uses it automatically without reinstalling oMLX or duplicating model weights.
              </p>
            </section>

            <section>
              <h3>Active model</h3>
              {models === null ? (
                <p class="rail-hint">Checking served models…</p>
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
                          {model.supportsVision && <span class="badge">Vision</span>}
                        </div>
                        <p class="model-meta">
                          <span>{model.id}</span>
                          <span>{model.fitLabel}</span>
                        </p>
                        <div class="model-actions">
                          {activeModel ? (
                            <span class="found">
                              <Icon name="check" />
                              In use
                            </span>
                          ) : (
                            <button
                              type="button"
                              class="button small primary"
                              disabled={busy !== null}
                              onClick={() => void command('model', 'omlx_set_active_model', { modelId: model.id })}
                            >
                              Use this model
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
                    ? `Serving ${status.activeModel}`
                    : 'Connected to oMLX. Waiting for a loaded model…'}
                </p>
              )}
              <div class="engine">
                <span>
                  <strong>{status?.running ? (status.loading ? 'Engine loading' : 'Engine connected') : 'Engine unreachable'}</strong>
                  {status?.activeModel && <small>{status.activeModel}</small>}
                </span>
                <button type="button" class="button" disabled={busy !== null} onClick={() => void run('refresh', async () => {})}>
                  Refresh
                </button>
              </div>
              <div class="toggle">
                <strong>Theme</strong>
                <div class="segmented" role="group" aria-label="Theme">
                  <button type="button" aria-pressed={props.theme === 'dark'} onClick={() => props.onTheme('dark')}>
                    Chalkboard Dark
                  </button>
                  <button type="button" aria-pressed={props.theme === 'light'} onClick={() => props.onTheme('light')}>
                    Parchment Light
                  </button>
                </div>
              </div>
            </section>
          </>
        ) : (
          <>
            <section>
              <h3>1. Install the engine</h3>
              {status?.installed ? (
                <>
                  <div class="version-row">
                    <p class="found">
                      <Icon name="check" />
                      oMLX {versionLabel(status.omlxVersion) || 'detected'}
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
                            if (!info.updateAvailable) notify('oMLX is up to date.');
                          })
                        }
                      >
                        {busy === 'check' ? 'Checking…' : 'Check for Update'}
                      </button>
                    )}
                  </div>
                  {status.offlineMode && <p class="rail-hint">Turn off Strict Offline Mode to check for updates</p>}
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
                            notify('oMLX is updated.');
                          })
                        }
                      >
                        <Icon name="download" size={14} />
                        Update oMLX to {versionLabel(update.latestVersion)}
                      </button>
                    ) : (
                      <p class="rail-hint">
                        oMLX {versionLabel(update.latestVersion)} is available. This copy was installed outside Didactum, so update it
                        where you installed it.
                      </p>
                    ))}
                  {updating && bar('Updating oMLX')}
                </>
              ) : (
                <div class="stack">
                  {/* The app image first (precompiled Metal kernels); a Python wheel via uv if no image fits. */}
                  <button type="button" class="button primary wide" disabled={busy !== null} onClick={() => void command('install', 'omlx_install')}>
                    <Icon name="download" size={14} />
                    Install Local AI Engine
                  </button>
                  <button type="button" class="link" disabled={busy !== null} onClick={() => void command('uv', 'omlx_install', { method: 'uv' })}>
                    Install the Python package with uv instead
                  </button>
                  <button type="button" class="link" disabled={busy !== null} onClick={() => void run('detect', async () => {})}>
                    I installed it myself: detect again
                  </button>
                </div>
              )}
              {installing && bar('Installing oMLX')}
            </section>

            <section>
              <h3>2. Choose a model</h3>
              {models === null && <p class="rail-hint">Reading the model catalog…</p>}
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
                            {model.recommendedForHost && <span class="badge due">Recommended for your Mac</span>}
                          </div>
                          <p class="model-meta">
                            <span>{gigabytes(model.sizeGb)}</span>
                            {model.minRamGb > 0 && <span class="badge">{model.minRamGb} GB RAM</span>}
                            {model.supportsVision && <span class="badge">Vision</span>}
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
                                Download
                              </button>
                            ) : activeModel ? (
                              <span class="found">
                                <Icon name="check" />
                                In use
                              </span>
                            ) : (
                              <button
                                type="button"
                                class="button small primary"
                                disabled={busy !== null}
                                onClick={() => void command('model', 'omlx_set_active_model', { modelId: model.id })}
                              >
                                Use this model
                              </button>
                            )}
                          </div>
                          {downloading && bar(`Downloading ${model.displayName}`)}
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
                    notify(`Imported ${model.displayName}`);
                  });
                }}
              >
                <label>
                  Import Local MLX Folder (no network needed)
                  <input value={path} placeholder="/Volumes/Drive/model-folder" spellcheck={false} onInput={(e) => setPath(e.currentTarget.value)} />
                </label>
                <button type="submit" class="button" disabled={busy !== null || !path.trim()}>
                  Import
                </button>
              </form>
            </section>

            <section>
              <h3>3. Run it</h3>
              <div class="engine">
                <span>
                  <strong>{status?.running ? (status.loading ? 'Engine loading' : 'Engine running') : 'Engine stopped'}</strong>
                  {status?.activeModel && <small>{status.activeModel}</small>}
                </span>
                {status?.running ? (
                  <button type="button" class="button" disabled={busy !== null} onClick={() => void command('stop', 'omlx_stop')}>
                    Stop Engine
                  </button>
                ) : (
                  <button
                    type="button"
                    class="button primary"
                    disabled={!status?.installed || (busy !== null && busy !== 'start')}
                    onClick={() => (busy === 'start' ? void command('stop', 'omlx_stop') : void command('start', 'omlx_start'))}
                  >
                    {busy === 'start' ? 'Cancel start' : 'Start Engine'}
                  </button>
                )}
              </div>
              <label class="toggle">
                <span>
                  <strong>Strict Offline Mode</strong>
                  <small>Sets HF_HUB_OFFLINE=1 for the engine. Downloads you start yourself still run.</small>
                </span>
                <input
                  type="checkbox"
                  role="switch"
                  checked={status?.offlineMode ?? true}
                  disabled={busy !== null}
                  onChange={(e) => void setOffline(e.currentTarget.checked)}
                />
              </label>
              <div class="toggle">
                <strong>Theme</strong>
                <div class="segmented" role="group" aria-label="Theme">
                  <button type="button" aria-pressed={props.theme === 'dark'} onClick={() => props.onTheme('dark')}>
                    Chalkboard Dark
                  </button>
                  <button type="button" aria-pressed={props.theme === 'light'} onClick={() => props.onTheme('light')}>
                    Parchment Light
                  </button>
                </div>
              </div>
            </section>
          </>
        )}

        <section>
          <h3>Privacy</h3>
          <label class="toggle">
            <span>
              <strong>Share anonymous hardware &amp; performance diagnostics — never prompts or personal files</strong>
              <small>Chip, memory, model speed and error kinds help us tune Didactum for every Mac. Nothing is sent in Strict Offline Mode.</small>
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
          <h3>App updates</h3>
          <p class="rail-hint">
            Didactum {appUpdate?.currentVersion ?? ''} installs newer builds by itself while you study. Point it at a
            distribution folder (a USB stick or shared drive works offline) or a URL.
          </p>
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
              Update source
              <input
                value={updateSource}
                placeholder="/Volumes/Dist/didactum or http://host:8765/latest.json"
                spellcheck={false}
                onInput={(e) => setUpdateSource(e.currentTarget.value)}
              />
            </label>
            <button type="submit" class="button" disabled={busy !== null}>
              Save
            </button>
          </form>
          <div class="engine">
            <span>
              <strong>{appUpdateLine(appUpdate) ?? 'Not checked yet'}</strong>
            </span>
            {appUpdate?.state === 'available' ? (
              <button
                type="button"
                class="button primary"
                disabled={busy !== null}
                onClick={() => void run('app-stage', async () => setAppUpdate(await call<AppUpdateStatus>('app_update_stage')))}
              >
                {busy === 'app-stage' ? 'Downloading…' : 'Download Update'}
              </button>
            ) : (
              <button
                type="button"
                class="button"
                disabled={busy !== null}
                onClick={() => void run('app-check', async () => setAppUpdate(await call<AppUpdateStatus>('app_update_check')))}
              >
                {busy === 'app-check' ? 'Checking…' : 'Check Now'}
              </button>
            )}
          </div>
        </section>
      </div>
    </Modal>
  );
}
