// The window of a build without study mode (`profile = "personal"`): Chat and Code, nothing
// about learning. Chosen in `App` from brand.toml.

import { useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText, subscribeEvents } from './api';
import { BRAND, PRODUCT } from './brand.generated';
import { CodeView } from './components/CodeView';
import { BrandMark, Icon, type IconName } from './components/Icons';
import { findLocalModel, folderId, LocalModelPicker } from './components/LocalModelPicker';
import { SafeMode } from './components/SafeMode';
import { notify, Toasts } from './components/ui';
import { useAppUpdate, switchUpdateChannel } from './hooks/useAppUpdate';
import { useChat } from './hooks/useChat';
import { announceCancelled, expectCancel, useDownloadCancel } from './hooks/useDownloadCancel';
import { getLocale, LANGUAGES, type Locale, type MessageKey, setLocale, t, useLocale } from './i18n';
import { isCancelledError, loadBootstrap, provisionTutor } from './lib/engines';
import { aiStatus, gigabytes } from './lib/format';
import { Markdown } from './lib/markdown';
import { applyTheme, storedTheme } from './lib/prefs';
import type {
  AppUpdateStatus,
  HardwareReport,
  InstallProgress,
  LicenseStatus,
  LocalEngineStatus,
  ModelCatalogItem,
  ModelCleanupReport,
  Settings as SavedSettings,
  Theme,
  UpdateChannel,
} from './types';

type View = 'chat' | 'code' | 'settings';

const fail = (reason: unknown) => notify(errorText(reason), 'bad');

/** Downloads, installs and switches models; shared by the empty chat and Settings. */
function useModels() {
  const [status, setStatus] = useState<LocalEngineStatus | null>(null);
  const [models, setModels] = useState<ModelCatalogItem[] | null>(null);
  const [progress, setProgress] = useState<InstallProgress | null>(null);
  const [busy, setBusy] = useState(false);
  const { cancelling, cancel } = useDownloadCancel({ cancelled: () => setProgress(null), failed: fail });

  /** What the server serves may be named differently from the model's own card. */
  const active = findLocalModel(models ?? [], status?.activeModel);

  const reload = () =>
    call<ModelCatalogItem[]>('local_engine_models').then((list) => Array.isArray(list) && setModels(list), () => {});
  useEffect(() => {
    void call<LocalEngineStatus>('local_engine_status').then(setStatus, () => {});
    void reload();
    return subscribeEvents({
      localEngineStatus: setStatus,
      installProgress: (next) => setProgress(next.stage === 'cancelled' ? null : next),
      reconnected: () => void reload(),
    });
  }, []);

  const use = async (model: ModelCatalogItem) => {
    if (busy) return;
    expectCancel();
    setBusy(true);
    setProgress(null);
    try {
      await provisionTutor({ model, installed: status?.installed === true, onLocalEngine: setStatus });
    } catch (reason) {
      if (isCancelledError(reason)) announceCancelled();
      else fail(reason);
    }
    setProgress(null);
    await reload();
    setBusy(false);
  };

  const remove = async (model: ModelCatalogItem) => {
    if (busy) return;
    setBusy(true);
    try {
      const { reclaimedBytes } = await call<ModelCleanupReport>('local_engine_delete_model', { modelId: folderId(model) });
      notify(t('model.removedToast', { name: model.displayName, size: gigabytes(reclaimedBytes / 1e9) }));
    } catch (reason) {
      fail(reason);
    }
    await reload();
    setBusy(false);
  };

  const fullSpeed = async () => {
    setBusy(true);
    await call<LocalEngineStatus>('local_engine_full_speed').then(setStatus, fail);
    setBusy(false);
  };

  return { status, models, active, progress, busy, cancelling, cancel, use, remove, fullSpeed };
}

/** The plan this Mac is on, for the settings and for what each model costs. */
function useLicense() {
  const [license, setLicense] = useState<LicenseStatus | null>(null);
  useEffect(() => void call<LicenseStatus>('license_status').then(setLicense, () => {}), []);
  return [license, setLicense] as const;
}

type Models = ReturnType<typeof useModels>;

const priceOf = (model: ModelCatalogItem) => t(model.tier === 'smart' || model.tier === 'genius' ? 'work.paid' : 'work.noCost');

function ModelChoice({ models, license }: { models: Models; license: LicenseStatus | null }) {
  const { status, progress } = models;
  return (
    <>
      <LocalModelPicker
        models={models.models ?? []}
        status={status}
        activeId={status?.activeModel ?? null}
        disabled={models.busy}
        onPick={(model) => void models.use(model)}
        onDelete={(model) => void models.remove(model)}
        priceOf={license?.state === 'free' ? priceOf : undefined}
        figures
      />
      {models.busy && (
        <p class="work-progress" role="status">
          <span>{progress?.message ?? t('chat.thinking')}</span>
          {progress && (
            <button type="button" class="button small ghost" disabled={models.cancelling} onClick={() => void models.cancel()}>
              {t('common.cancel')}
            </button>
          )}
        </p>
      )}
    </>
  );
}

/** Which model answers, and whether it can right now. */
function ActiveModel({ models }: { models: Models }) {
  const { status, active, busy } = models;
  const installed = (models.models ?? []).filter((m) => m.installed);
  if (!status || !installed.length) return null;
  const state = busy ? 'loading' : aiStatus(status).state;
  return (
    <div class="work-active">
      <select
        aria-label={t('work.model')}
        value={active?.id ?? ''}
        disabled={busy}
        onChange={(e) => {
          const next = installed.find((m) => m.id === e.currentTarget.value);
          if (next) void models.use(next);
        }}
      >
        {!active && <option value="">{t('work.model')}</option>}
        {installed.map((m) => (
          <option key={m.id} value={m.id}>
            {m.displayName}
          </option>
        ))}
      </select>
      <span role="status">{t(state === 'ready' ? 'ai.ready' : state === 'loading' ? 'ai.loading' : 'work.stopped')}</span>
    </div>
  );
}

function Chat({ chat, models, license }: { chat: ReturnType<typeof useChat>; models: Models; license: LicenseStatus | null }) {
  const files = useRef<HTMLInputElement>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const end = useRef<HTMLDivElement>(null);
  const turn = chat.turn;
  const running = turn?.status === 'streaming' || turn?.status === 'stopping';
  const needsModel = models.models !== null && !models.models.some((m) => m.installed) && !models.status?.activeModel;
  const empty = chat.messages.length === 0 && !turn;

  useEffect(() => input.current?.focus(), [chat.activeId, chat.focusRequest]);
  useEffect(() => end.current?.scrollIntoView?.({ block: 'end' }), [chat.messages.length, turn?.text]);

  const send = () => {
    if (running || needsModel || (!chat.draft.trim() && !chat.attachments.length)) return;
    const text = chat.draft;
    chat.setDraft('');
    void chat.send(text, { fromComposer: true });
  };

  return (
    <section class="work-chat" aria-label={t('work.chat')}>
      <ActiveModel models={models} />
      <div class="work-log">
        {empty && <h1>{PRODUCT.tagline}</h1>}
        {chat.messages.map((m) => (
          <article key={m.id} class={`work-message ${m.role}`} dir="auto">
            {m.role === 'user' ? <p>{m.content}</p> : <Markdown text={m.content} copyable />}
            {m.attachments?.map((a) => <small key={a.id}>{a.filename}</small>)}
          </article>
        ))}
        {turn && (running || turn.error) && (
          <article class="work-message assistant" dir="auto">
            {turn.text ? <Markdown text={turn.text} streaming /> : running && <p class="work-thinking">{t('chat.thinking')}</p>}
            {turn.error && (
              <p class="work-error" role="alert">
                {turn.error}{' '}
                <button type="button" class="button small" onClick={() => chat.retry()}>
                  {t('common.tryAgain')}
                </button>
              </p>
            )}
          </article>
        )}
        {needsModel && <ModelChoice models={models} license={license} />}
        <div ref={end} />
      </div>
      <form
        class="work-composer"
        onSubmit={(event) => {
          event.preventDefault();
          send();
        }}
      >
        {chat.attachments.length > 0 && (
          <ul class="work-files">
            {chat.attachments.map((a) => (
              <li key={a.key}>
                <span>{a.filename}</span>
                <button type="button" class="icon-button" aria-label={t('model.removeLabel', { name: a.filename })} onClick={() => chat.removeAttachment(a.key)}>
                  <Icon name="close" size={12} />
                </button>
              </li>
            ))}
          </ul>
        )}
        <button type="button" class="icon-button" aria-label={t('chat.attach')} title={t('chat.attach')} onClick={() => files.current?.click()}>
          <Icon name="attach" />
        </button>
        <input
          ref={files}
          type="file"
          multiple
          hidden
          onChange={(event) => {
            void chat.addFiles(Array.from(event.currentTarget.files ?? []));
            event.currentTarget.value = '';
          }}
        />
        <textarea
          ref={input}
          rows={2}
          dir="auto"
          aria-label={t('work.message')}
          placeholder={t('work.message')}
          value={chat.draft}
          onInput={(e) => chat.setDraft(e.currentTarget.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
              e.preventDefault();
              send();
            }
          }}
        />
        {running ? (
          <button type="button" class="button" onClick={() => void chat.stop()}>
            {t('chat.stop')}
          </button>
        ) : (
          <button type="submit" class="button primary" disabled={needsModel}>
            {t('chat.send')}
          </button>
        )}
      </form>
    </section>
  );
}

function License({ license, setLicense }: { license: LicenseStatus | null; setLicense: (next: LicenseStatus) => void }) {
  const [key, setKey] = useState('');
  /** Set while asking for a lost key: the address to send it to. */
  const [email, setEmail] = useState<string | null>(null);
  if (!license || license.state === 'always_unlocked') return null;

  const line =
    license.state === 'trial'
      ? t('work.trial', { n: license.daysLeft ?? 0 })
      : license.state === 'owned'
        ? t('work.owned', { version: license.fallbackVersion ?? '' })
        : license.state === 'licensed'
          ? [t('work.licensed'), license.expires].filter(Boolean).join(' · ')
          : t('work.free');

  return (
    <section>
      <h2>{t('work.license')}</h2>
      <p>{line}</p>
      {email !== null ? (
        <form
          class="work-row"
          onSubmit={(event) => {
            event.preventDefault();
            call('license_recover', { email }).then(() => {
              setEmail(null);
              notify(t('work.keySent'));
            }, fail);
          }}
        >
          <input
            type="email"
            required
            autoFocus
            autocomplete="email"
            aria-label={t('work.licenseEmail')}
            placeholder={t('work.licenseEmail')}
            value={email}
            onInput={(e) => setEmail(e.currentTarget.value)}
          />
          <button type="submit" class="button small" disabled={!email.trim()}>
            {t('work.sendKey')}
          </button>
          <button type="button" class="button small ghost" onClick={() => setEmail(null)}>
            {t('common.cancel')}
          </button>
        </form>
      ) : (
        <form
          class="work-row"
          onSubmit={(event) => {
            event.preventDefault();
            call<LicenseStatus>('license_activate', { key }).then((next) => {
              setLicense(next);
              setKey('');
              // It may open a newer release, which then announces itself.
              call('app_update_stage').catch(() => {});
            }, fail);
          }}
        >
          <input aria-label={t('work.licenseKey')} placeholder={t('work.licenseKey')} value={key} onInput={(e) => setKey(e.currentTarget.value)} />
          <button type="submit" class="button small" disabled={!key.trim()}>
            {t('work.activate')}
          </button>
          {license.plan && (
            <button type="button" class="button small ghost" onClick={() => call<LicenseStatus>('license_deactivate').then(setLicense, fail)}>
              {t('work.deactivate')}
            </button>
          )}
        </form>
      )}
      {PRODUCT.apiBase && !license.plan && email === null && (
        <button type="button" class="button small ghost" onClick={() => setEmail('')}>
          {t('work.lostKey')}
        </button>
      )}
    </section>
  );
}

const CHANNELS: [UpdateChannel, MessageKey][] = [
  ['stable', 'localEngine.channelStable'],
  ['beta', 'localEngine.channelBeta'],
  ['nightly', 'localEngine.channelNightly'],
];

/** Nothing to agree to in a build that has nowhere to send reports. */
const REPORTS = Boolean(PRODUCT.apiBase || PRODUCT.telemetryUrl);

const updateLine = ({ state, currentVersion: version }: AppUpdateStatus): string =>
  state === 'ready'
    ? t('localEngine.appReadyShort', { version })
    : state === 'available' || state === 'staging'
      ? t('localEngine.appAvailableShort', { version })
      : state === 'up_to_date'
        ? t('localEngine.appUpToDateShort', { version })
        : `${BRAND.DISPLAY} ${version}`;

function Settings(props: { models: Models; license: LicenseStatus | null; setLicense: (next: LicenseStatus) => void }) {
  const { models, license } = props;
  const [theme, setTheme] = useState<Theme>(storedTheme);
  const [app, setApp] = useState<AppUpdateStatus | null>(null);
  const [checking, setChecking] = useState(false);
  const [reports, setReports] = useState<boolean | null>(null);
  const [mac, setMac] = useState<HardwareReport | null>(null);
  useEffect(() => {
    void call<HardwareReport>('hardware_bench').then(setMac, () => {});
    void call<AppUpdateStatus>('app_update_status').then(setApp, () => {});
    if (REPORTS) void call<SavedSettings>('get_settings').then((s) => setReports(s?.telemetryEnabled === true), () => {});
  }, []);

  return (
    <div class="work-settings">
      <section>
        <h2>{t('work.model')}</h2>
        <ModelChoice models={models} license={license} />
      </section>
      {mac && (
        <section>
          <h2>{t('work.thisMac')}</h2>
          <p dir="ltr">
            {mac.chip} · {mac.ramGb} GB · macOS {mac.macosVersion}
          </p>
          {mac.measured && (
            <p dir="auto">
              {findLocalModel(models.models ?? [], mac.measured.activeModel)?.displayName ?? mac.measured.activeModel} ·{' '}
              {Math.round(mac.measured.decodeTokS)} {t('code.speed')}
            </p>
          )}
        </section>
      )}
      <License license={license} setLicense={props.setLicense} />
      <section class="work-prefs">
        <label>
          {t('studio.theme')}
          <select
            value={theme}
            onChange={(e) => {
              const next = e.currentTarget.value as Theme;
              setTheme(next);
              applyTheme(next);
              call('update_settings', { theme: next }).catch(fail);
            }}
          >
            <option value="dark">{t('localEngine.darkShort')}</option>
            <option value="light">{t('localEngine.lightShort')}</option>
          </select>
        </label>
        <label>
          {t('common.language')}
          <select value={getLocale()} onChange={(e) => setLocale(e.currentTarget.value as Locale)}>
            {LANGUAGES.map((l) => (
              <option key={l.code} value={l.code}>
                {l.native}
              </option>
            ))}
          </select>
        </label>
        <label class="work-check">
          <input
            type="checkbox"
            checked={models.status?.offlineMode ?? true}
            onChange={(e) => call('local_engine_set_offline_mode', { offline: e.currentTarget.checked }).catch(fail)}
          />
          {t('ai.offline')}
        </label>
        {reports !== null && (
          <label class="work-check">
            <input
              type="checkbox"
              checked={reports}
              onChange={(e) => {
                const on = e.currentTarget.checked;
                setReports(on);
                call('update_settings', { telemetryEnabled: on }).catch((reason) => {
                  setReports(!on);
                  fail(reason);
                });
              }}
            />
            {t('work.reports')}
          </label>
        )}
        {app?.currentVersion && (
          <div class="work-row">
            <span role="status">{app.message ?? updateLine(app)}</span>
            <button
              type="button"
              class="button small"
              disabled={checking}
              onClick={() => {
                setChecking(true);
                call<AppUpdateStatus>('app_update_check')
                  .then(setApp, fail)
                  .finally(() => setChecking(false));
              }}
            >
              {t('work.checkUpdates')}
            </button>
          </div>
        )}
        <details>
          <summary>{t('work.advanced')}</summary>
          <label>
            {t('work.channel')}
            <select
              value={app?.channel ?? 'stable'}
              onChange={(e) => {
                const next = e.currentTarget.value as UpdateChannel;
                if (app) setApp({ ...app, channel: next });
                switchUpdateChannel(next).then(setApp, fail);
              }}
            >
              {CHANNELS.map(([id, key]) => (
                <option key={id} value={id}>
                  {t(key)}
                </option>
              ))}
            </select>
          </label>
        </details>
      </section>
    </div>
  );
}

const NAV: [View, MessageKey, IconName][] = [
  ['chat', 'work.chat', 'chat'],
  ['code', 'nav.code', 'tool'],
  ['settings', 'studio.openSettings', 'settings'],
];

export function Workstation() {
  useLocale();
  const [view, setView] = useState<View>(PRODUCT.defaultMode === 'code' ? 'code' : 'chat');
  const models = useModels();
  const [license, setLicense] = useLicense();
  const ready = models.status === null || aiStatus(models.status).state === 'ready';
  const [seed] = useState(() => loadBootstrap([]).then((info) => info?.conversations));
  const chat = useChat(BRAND.DISPLAY, ready, seed);
  const events = useRef(chat);
  events.current = chat;
  useEffect(
    () =>
      subscribeEvents({
        tutorEvent: (raw) => void events.current.handleEvent(raw),
        menu: ({ action }) => {
          if (action !== 'new_chat') return;
          setView('chat');
          void events.current.select(null);
        },
        reconnected: () => void events.current.resync(),
      }),
    [],
  );
  const running = chat.turn?.status === 'streaming';
  const { update, applying, restart } = useAppUpdate({ isStreaming: running });

  // A message sent while the engine sleeps wakes it with the model already chosen.
  const wake = models.active?.installed ? models.active : undefined;
  useEffect(() => {
    if (chat.queued && !ready && wake && !models.busy) void models.use(wake);
  }, [chat.queued, ready, wake?.id]);

  const open = (next: View) => {
    setView(next);
    if (next === 'chat') void chat.select(null);
  };

  return (
    <div class="app workstation">
      <header class="titlebar" data-tauri-drag-region />
      <nav class="rail" aria-label={BRAND.DISPLAY}>
        <div class="rail-head">
          <div class="brand">
            <BrandMark />
            <span class="wordmark">{BRAND.DISPLAY}</span>
          </div>
          <button type="button" class="button primary rail-new" onClick={() => open('chat')}>
            <Icon name="plus" />
            <span>{t('nav.newChat')}</span>
          </button>
        </div>
        <div class="rail-scroll">
          <ul class="rail-list">
            {NAV.filter(([id]) => id === 'settings' || PRODUCT.modes.includes(id)).map(([id, key, icon]) => (
              <li key={id}>
                <button type="button" class="rail-item" aria-current={view === id ? 'page' : undefined} onClick={() => setView(id)}>
                  <Icon name={icon} />
                  <span>{t(key)}</span>
                </button>
              </li>
            ))}
          </ul>
          <ul class="rail-list work-recent">
            {chat.conversations.map((c) => (
              <li key={c.id} class="rail-row">
                <button
                  type="button"
                  class="rail-item"
                  title={c.title}
                  aria-current={view === 'chat' && c.id === chat.activeId ? 'true' : undefined}
                  onClick={() => {
                    setView('chat');
                    void chat.select(c.id);
                  }}
                >
                  <span class="ellipsis" dir="auto">{c.title}</span>
                </button>
                <button
                  type="button"
                  class="icon-button danger row-action"
                  aria-label={t('nav.deleteChat', { name: c.title })}
                  onClick={() => void chat.remove(c.id)}
                >
                  <Icon name="trash" size={14} />
                </button>
              </li>
            ))}
          </ul>
        </div>
        {update && (
          <div class="rail-foot">
            <button type="button" class="button small" disabled={applying} onClick={() => void restart()}>
              {t('update.restart')}
            </button>
          </div>
        )}
      </nav>
      <main class="workspace">
        <SafeMode status={models.status} busy={models.busy} onFullSpeed={() => void models.fullSpeed()} />
        {view === 'chat' && <Chat chat={chat} models={models} license={license} />}
        {view === 'code' && <CodeView onGetModel={() => setView('settings')} />}
        {view === 'settings' && <Settings models={models} license={license} setLicense={setLicense} />}
      </main>
      <Toasts />
    </div>
  );
}
