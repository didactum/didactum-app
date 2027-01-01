// The window of a build without study mode (`profile = "personal"`): Chat, Tasks and Code,
// nothing about learning. Chosen in `App` from brand.toml.

import { useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText, subscribeEvents } from './api';
import { BRAND, PRODUCT } from './brand.generated';
import { CodeView } from './components/CodeView';
import { FirstReply, FirstRunCard, Highlights } from './components/FirstRun';
import { BrandMark, Icon, type IconName } from './components/Icons';
import { LessonCard } from './components/LessonCard';
import { License } from './components/License';
import { findLocalModel, folderId, LocalModelPicker } from './components/LocalModelPicker';
import { type Made, MadePane } from './components/MadePane';
import { FastBadge, speedLine } from './components/ModelGrades';
import { SafeMode } from './components/SafeMode';
import { TasksView } from './components/TasksView';
import { notify, Toasts } from './components/ui';
import { CustomInstructions } from './components/CustomInstructions';
import { useAppUpdate, switchUpdateChannel } from './hooks/useAppUpdate';
import { useChat } from './hooks/useChat';
import { announceCancelled, expectCancel, nextProgress, pauseDownload, useDownloadCancel, wasPaused } from './hooks/useDownloadCancel';
import { useLessonBuilds } from './hooks/useLessonBuilds';
import { getLocale, LANGUAGES, type Locale, type MessageKey, setLocale, t, useLocale } from './i18n';
import { hardwareModel, isCancelledError, loadBootstrap, provisionTutor } from './lib/engines';
import { aiStatus, gigabytes } from './lib/format';
import { Markdown } from './lib/markdown';
import { applyTheme, storedTheme } from './lib/prefs';
import { OFFERS_VISUALS, useVisuals } from './lib/visuals';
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

type Mode = 'chat' | 'tasks' | 'code';
type View = Mode | 'settings';

const fail = (reason: unknown) => notify(errorText(reason), 'bad');

/** Downloads, installs and switches models; shared by the empty chat and Settings. */
function useModels(onFirstReady?: () => void) {
  const [status, setStatus] = useState<LocalEngineStatus | null>(null);
  const [models, setModels] = useState<ModelCatalogItem[] | null>(null);
  const [progress, setProgress] = useState<InstallProgress | null>(null);
  const [busy, setBusy] = useState(false);
  /** What the running or paused download brings. */
  const [target, setTarget] = useState<ModelCatalogItem | null>(null);
  const [paused, setPaused] = useState(false);
  const firstReadyRef = useRef(onFirstReady);
  firstReadyRef.current = onFirstReady;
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
      installProgress: (next) => setProgress((held) => nextProgress(held, next)),
      reconnected: () => void reload(),
    });
  }, []);

  /** False if it did not get as far as answering. */
  const use = async (model: ModelCatalogItem): Promise<boolean> => {
    if (busy) return false;
    const isFirstModel = !model.installed && !models?.some((m) => m.installed) && !status?.activeModel;
    expectCancel();
    setBusy(true);
    setTarget(model);
    setPaused(false);
    // A download goes on from what its bar already shows.
    if (!paused || model.id !== target?.id) setProgress(null);
    let ready = false;
    try {
      await provisionTutor({ model, installed: status?.installed === true, onLocalEngine: setStatus });
      ready = true;
    } catch (reason) {
      if (!isCancelledError(reason)) fail(reason);
      else if (wasPaused()) setPaused(true);
      else announceCancelled();
    }
    if (!wasPaused()) {
      setProgress(null);
      setTarget(null);
    }
    await reload();
    setBusy(false);
    if (ready && isFirstModel) firstReadyRef.current?.();
    return ready;
  };
  const pause = () => void pauseDownload(fail, target?.repoId);
  const drop = () => {
    const wasPausedNow = paused;
    void cancel(target?.repoId, { paused: wasPausedNow }).then((ok) => {
      if (ok && wasPausedNow) {
        setPaused(false);
        setTarget(null);
      }
    });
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

  return { status, models, active, progress, target, paused, busy, cancelling, cancel: drop, pause, reload, use, remove, fullSpeed };
}

/** The plan this Mac is on, for the settings and for what each model costs. */
function useLicense() {
  const [license, setLicense] = useState<LicenseStatus | null>(null);
  useEffect(() => void call<LicenseStatus>('license_status').then(setLicense, () => {}), []);
  return [license, setLicense] as const;
}

type Models = ReturnType<typeof useModels>;

/** Nothing on this Mac can answer yet. */
const modelMissing = ({ models, status }: Models) => models !== null && !models.some((m) => m.installed) && !status?.activeModel;

const priceOf = (model: ModelCatalogItem) => t(model.tier === 'smart' || model.tier === 'genius' ? 'work.paid' : 'work.noCost');

function ModelChoice({ models, license }: { models: Models; license: LicenseStatus | null }) {
  const { status, target, progress, paused } = models;
  const arriving = progress !== null && (paused || !progress.done);
  const inline =
    target && (models.busy || paused)
      ? {
          targetId: target.id,
          label: arriving ? t('localEngine.downloadingModel', { name: target.displayName }) : t('ai.loading'),
          progress: arriving ? progress : null,
          paused,
          onPause: models.pause,
          onResume: () => void models.use(target),
          onCancel: arriving ? models.cancel : undefined,
          cancelling: models.cancelling,
        }
      : null;
  const showPrice = PRODUCT.licenseEnabled && (!license || license.state === 'free' || license.state === 'trial');
  return (
    <LocalModelPicker
      models={models.models ?? []}
      status={status}
      activeId={status?.activeModel ?? null}
      disabled={models.busy}
      onPick={(model) => void models.use(model)}
      onDelete={(model) => void models.remove(model)}
      priceOf={showPrice ? priceOf : undefined}
      download={inline}
      figures
      hostFirst
    />
  );
}

/** Which model answers, how fast, and whether it can right now. */
function ActiveModel({ models, thinking, writing }: { models: Models; thinking: boolean; writing: boolean }) {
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
      <span class={state === 'loading' || thinking ? 'breathing' : undefined} role="status">
        {t(state === 'loading' ? 'ai.loading' : state !== 'ready' ? 'work.stopped' : thinking ? 'chat.thinking' : 'ai.ready')}
      </span>
      {active?.isFastBadge && <FastBadge live={thinking || writing} bare />}
      {(active?.decodeTokS ?? 0) > 0 && (
        <span class={writing ? 'throughput racing' : 'throughput'} title={speedLine(active!)} dir="ltr">
          {Math.round(active!.decodeTokS!)} tok/s
        </span>
      )}
    </div>
  );
}

function Chat({
  chat,
  models,
  license,
  firstReply,
  onFirstReply,
}: {
  chat: ReturnType<typeof useChat>;
  models: Models;
  license: LicenseStatus | null;
  firstReply: boolean;
  onFirstReply: (text: string | null) => void;
}) {
  const files = useRef<HTMLInputElement>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const end = useRef<HTMLDivElement>(null);
  const turn = chat.turn;
  const running = turn?.status === 'streaming' || turn?.status === 'stopping';
  const needsModel = modelMissing(models);
  const empty = chat.messages.length === 0 && !turn;
  const [visuals, toggleVisuals] = useVisuals(chat.activeId);
  const builds = useLessonBuilds(chat.activeId);
  const [page, setPage] = useState<string | null>(null);
  const autoOpened = useRef<string | null>(null);
  useEffect(() => {
    setPage(null);
    autoOpened.current = null;
  }, [chat.activeId]);
  // Auto-open newly built artifacts (`make` slideshows, cheatsheets, notebooks) beside the chat.
  useEffect(() => {
    const latest = [...chat.messages].reverse().find((m) => m.role === 'assistant');
    const created = latest?.toolCalls
      ?.map((tool) => (tool.build ? builds.byId[tool.build]?.explainerId : tool.ok ? tool.explainerId : null))
      .filter((id): id is string => Boolean(id))
      .at(-1);
    if (created && created !== autoOpened.current) {
      autoOpened.current = created;
      setPage(created);
    }
  }, [chat.messages, builds.byId]);
  const drawing = chat.liveStageOps?.length ? { ops: chat.liveStageOps, source: chat.liveStageSource ?? '' } : null;
  const made: Made | null = page ? { page } : drawing;
  const [welcomeDismissed, setWelcomeDismissed] = useState(false);
  const showWelcome = empty && !needsModel && (firstReply || (chat.conversations.length === 0 && !welcomeDismissed));

  /** The model to begin with, until the person would rather see them all. */
  const [all, setAll] = useState(false);
  const first = needsModel && !all ? (models.target ?? hardwareModel(models.models)) : null;

  useEffect(() => input.current?.focus(), [chat.activeId, chat.focusRequest]);
  useEffect(() => end.current?.scrollIntoView?.({ block: 'end' }), [chat.messages.length, turn?.text]);

  const send = () => {
    if (running || needsModel || (!chat.draft.trim() && !chat.attachments.length)) return;
    if (firstReply) onFirstReply(null);
    const text = chat.draft;
    chat.setDraft('');
    void chat.send(text, { fromComposer: true });
  };

  return (
    <section class="work-chat" data-made={made ? true : undefined} aria-label={t('work.chat')}>
      <ActiveModel models={models} thinking={running && !turn?.text} writing={running && Boolean(turn?.text)} />
      <div class="work-log">
        {empty && !first && !showWelcome && <h1>{PRODUCT.tagline}</h1>}
        {chat.messages.map((m) => (
          <article key={m.id} class={`work-message ${m.role}`} dir="auto">
            {m.role === 'user' ? <p>{m.content}</p> : <Markdown text={m.content} copyable />}
            {m.attachments?.map((a) => <small key={a.id}>{a.filename}</small>)}
            {m.toolCalls?.map((tool) => {
              const build = tool.build ? builds.byId[tool.build] : undefined;
              if (build) return <LessonCard key={tool.id} build={build} builds={builds} onStage={page !== null && page === build.explainerId} onOpen={setPage} />;
              const made = tool.ok ? tool.explainerId : null;
              return (
                made && (
                  <button key={tool.id} type="button" class="button small" aria-pressed={page === made} onClick={() => setPage(made)}>
                    <Icon name="board" size={14} /> {t('live.open')}
                  </button>
                )
              );
            })}
          </article>
        ))}
        {turn && (running || turn.error) && (
          <article class="work-message assistant" dir="auto">
            {turn.text ? <Markdown text={turn.text} streaming /> : running && <p class="work-thinking breathing">{t('chat.thinking')}</p>}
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
        {first ? (
          <div class="work-first">
            <FirstRunCard
              models={models.models ?? []}
              model={first}
              tier={null}
              onOther={() => setAll(true)}
              busy={models.busy}
              progress={models.progress}
              run={() => void models.use(first)}
              onPause={models.pause}
              onCancel={models.cancel}
              cancelling={models.cancelling}
              onTuned={() => void models.reload()}
            />
          </div>
        ) : (
          needsModel && <ModelChoice models={models} license={license} />
        )}
        {showWelcome && (
          <div class="work-welcome">
            <h1>{PRODUCT.tagline}</h1>
            <Highlights />
            <FirstReply
              onPick={(text) => {
                setWelcomeDismissed(true);
                onFirstReply(text);
              }}
              onSkip={() => {
                setWelcomeDismissed(true);
                onFirstReply(null);
              }}
            />
          </div>
        )}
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
        {OFFERS_VISUALS && (
          <button
            type="button"
            class="button small visuals"
            aria-label={t('work.visuals')}
            title={t('work.visuals')}
            aria-pressed={visuals}
            onClick={toggleVisuals}
          >
            <Icon name="board" size={14} />
            <span>{t('work.visuals')}</span>
          </button>
        )}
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
      {made && (
        <MadePane
          made={made}
          onClose={() => {
            setPage(null);
            if (!page) chat.dismissLiveStage?.();
          }}
        />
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

function Settings(props: { models: Models; license: LicenseStatus | null; setLicense: (next: LicenseStatus) => void; invite: string | null }) {
  const { models, license } = props;
  const [theme, setTheme] = useState<Theme>(storedTheme);
  const [app, setApp] = useState<AppUpdateStatus | null>(null);
  const [checking, setChecking] = useState(false);
  const [saved, setSaved] = useState<SavedSettings | null>(null);
  const [reports, setReports] = useState(false);
  const [awake, setAwake] = useState(true);
  const [mac, setMac] = useState<HardwareReport | null>(null);
  useEffect(() => {
    void call<HardwareReport>('hardware_bench').then(setMac, () => {});
    void call<AppUpdateStatus>('app_update_status').then(setApp, () => {});
    void call<SavedSettings>('get_settings').then((s) => {
      if (!s) return;
      setReports(s.telemetryEnabled === true);
      setAwake(s.keepAwake !== false);
      setSaved(s);
    }, () => {});
  }, []);

  /** A switch that shows its new place at once, and goes back if it could not be saved. */
  const change = (set: (on: boolean) => void, field: 'telemetryEnabled' | 'keepAwake') => (e: { currentTarget: HTMLInputElement }) => {
    const on = e.currentTarget.checked;
    set(on);
    call('update_settings', { [field]: on }).catch((reason) => {
      set(!on);
      fail(reason);
    });
  };

  return (
    <div class="work-settings">
      <section>
        <h2>{t('work.model')}</h2>
        <ModelChoice models={models} license={license} />
      </section>
      {saved && (
        <section>
          <CustomInstructions saved={saved.customInstructions ?? ''} />
        </section>
      )}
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
      {PRODUCT.licenseEnabled && <License license={license} setLicense={props.setLicense} invite={props.invite} />}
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
        {saved && (
          <label class="work-check">
            <input type="checkbox" checked={awake} onChange={change(setAwake, 'keepAwake')} />
            {t('prefs.awake')}
          </label>
        )}
        {saved && REPORTS && (
          <label class="work-check">
            <input type="checkbox" checked={reports} onChange={change(setReports, 'telemetryEnabled')} />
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

const MODES = (
  [
    ['chat', 'work.chat', 'chat'],
    ['tasks', 'mode.tasks', 'folder'],
    ['code', 'nav.code', 'tool'],
  ] as [Mode, MessageKey, IconName][]
).filter(([id]) => PRODUCT.modes.includes(id));

export function Workstation() {
  useLocale();
  const [view, setView] = useState<View>(MODES.find(([id]) => id === PRODUCT.defaultMode)?.[0] ?? 'chat');
  /** The first model has just arrived, and nothing was asked yet. */
  const [firstReply, setFirstReply] = useState(false);
  const models = useModels(() => setFirstReply(true));
  const [license, setLicense] = useLicense();
  const [invite, setInvite] = useState<string | null>(null);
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
        licenseInvite: ({ code, error }) => {
          setView('settings');
          setInvite(code);
          if (error) return notify(error, 'bad');
          if (code) return;
          notify(t('account.joined'));
          void call<LicenseStatus>('license_status').then(setLicense, () => {});
        },
        reconnected: () => void events.current.resync(),
      }),
    [],
  );
  const running = chat.turn?.status === 'streaming';
  // Each reply is measured: the list knows this Mac's real speed after it.
  const wasRunning = useRef(false);
  useEffect(() => {
    if (wasRunning.current && !running) void models.reload();
    wasRunning.current = running;
  }, [running]);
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
        {MODES.length > 1 && (
          <div class="segmented work-modes" role="group" aria-label={t('mode.label')}>
            {MODES.map(([id, key, icon]) => (
              <button key={id} type="button" aria-pressed={view === id} onClick={() => setView(id)}>
                <Icon name={icon} size={14} />
                <span>{t(key)}</span>
              </button>
            ))}
          </div>
        )}
        <div class="rail-scroll">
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
        <div class="rail-foot">
          {update && (
            <button type="button" class="button small" disabled={applying} onClick={() => void restart()}>
              {t('update.restart')}
            </button>
          )}
          {PRODUCT.licenseEnabled && license && license.state !== 'always_unlocked' && (
            <button
              type="button"
              class="rail-item rail-plan"
              onClick={() => setView('settings')}
            >
              <span>
                {license.state === 'trial'
                  ? t('work.trialShort', { n: license.daysLeft ?? 0 })
                  : license.state === 'licensed'
                    ? t('work.licensed')
                    : license.state === 'owned'
                      ? t('work.owned', { version: license.fallbackVersion ?? '' })
                      : t('work.freePlan')}
              </span>
              {(license.state === 'free' || license.state === 'trial') && <small>{t('work.upgrade')}</small>}
            </button>
          )}
          <button type="button" class="rail-item" aria-current={view === 'settings' ? 'page' : undefined} onClick={() => setView('settings')}>
            <Icon name="settings" />
            <span>{t('studio.openSettings')}</span>
          </button>
        </div>
      </nav>
      <main class="workspace">
        <SafeMode status={models.status} busy={models.busy} onFullSpeed={() => void models.fullSpeed()} />
        {view === 'chat' && (
          <Chat
            chat={chat}
            models={models}
            license={license}
            firstReply={firstReply}
            onFirstReply={(text) => {
              setFirstReply(false);
              if (text) void chat.send(text);
            }}
          />
        )}
        {view === 'tasks' && <TasksView needsModel={modelMissing(models)} onGetModel={() => setView('settings')} />}
        {view === 'code' && <CodeView onGetModel={() => setView('settings')} />}
        {view === 'settings' && <Settings models={models} license={license} setLicense={setLicense} invite={invite} />}
      </main>
      <Toasts />
    </div>
  );
}
