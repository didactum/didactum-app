import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { call, errorText, exportSheetMp4, getCastStatus, setCastSight, startCast, stopCast, subscribeEvents } from './api';
import { askedByClick, type Shortcut, type StageContext } from './channel';
import { AirDropToast } from './components/AirDropToast';
import { CastStage } from './components/CastStage';
import { ChatPane } from './components/ChatPane';
import { useWalkthrough } from './components/FirstRun';
import { ConceptGraph, type GraphMemory } from './components/ConceptGraph';
import { ControlPresence } from './components/ControlPresence';
import { ExplainerStage, LiveStageView, type StageTarget } from './components/ExplainerStage';
import { Icon } from './components/Icons';
import { KioskModal } from './components/KioskModal';
import { LearnerProfileModal } from './components/LearnerProfileModal';
import { LibraryView } from './components/LibraryView';
import { LivingSheet } from './components/LivingSheet';
import { findLocalModel, runnable } from './components/LocalModelPicker';
import { type LibraryFilter, NavRail } from './components/NavRail';
import { LocalEngineSetupModal } from './components/LocalEngineSetupModal';
import { type CraftingCanvasProps, CraftingLayer, craftStep } from './components/CraftingCanvas';
import { deriveWork, itemsKeyOf, PaneLine } from './components/PaneLine';
import { SafeMode } from './components/SafeMode';
import { SyllabusModal } from './components/SyllabusModal';
import { DECK_STARTER_SLUG, FLAGSHIP_STARTER_SLUG, GAME_STARTER_SLUG, LAB_STARTER_SLUG, SOLVE_STARTER_SLUG } from './lib/starters';
import { ProfileSwitcher } from './components/ProfileSwitcher';
import { type MasteryUpdate, type ReviewScope, ReviewDeck, restoredReviewScope, reviewLeft, useReviewSession } from './components/ReviewDeck';
import { routeHit, SearchPalette } from './components/SearchPalette';
import { SourceWorkbench } from './components/SourceWorkbench';
import { StudioMenu } from './components/StudioMenu';
import { TrailBar } from './components/TrailBar';
import { IconButton, notify, Toasts } from './components/ui';
import { loadCheckpoints, takeRestored, useCheckpoint } from './lib/checkpoint';
import { adaptLiveStageOps, buildPinnedExplainerArtifact } from './lib/livingSheetAdapter';
import { consumeHotReloadState, useAppUpdate, useHotUpdateReload } from './hooks/useAppUpdate';
import { announceCancelled, expectCancel, nextProgress, pauseDownload, useDownloadCancel, wasPaused } from './hooks/useDownloadCancel';
import { buildOpen, useLessonBuilds } from './hooks/useLessonBuilds';
import { useChat } from './hooks/useChat';
import { PRODUCT } from './brand.generated';
import { CodeView } from './components/CodeView';
import { Workstation } from './Workstation';
import { useControl } from './hooks/useControl';
import { useTrail } from './hooks/useTrail';
import { detectLocale, hasChosenLocale, isRtl, type Locale, matchLocale, setLocale, t, tn, useLocale } from './i18n';
import {
  activeCli,
  applySelection,
  type Bootstrap,
  cliThinking,
  customReady,
  detectUnified,
  type Engines,
  fetchEngines,
  hardwareModel,
  isCancelledError,
  loadBootstrap,
  normalizeEngines,
  provisionTutor,
  tutorName as engineTutorName,
} from './lib/engines';
import { canAnswer, tierOf, tierPick } from './lib/format';
import { type Arrival, decideHandover, type PaneFacts } from './lib/handover';
import { applySkin, applyTheme, parseSkin, readPref, storedSkin, storedTheme, writePref } from './lib/prefs';
import { setPendingSourceInk, type SourcePage } from './lib/stageFocus';
import { stewardHint } from './lib/stewardHint';
import { installErrorReporting } from './lib/telemetry';
import { turnActive } from './lib/stream';
import type {
  AgyEffort,
  ArtifactOriginChat,
  AirDropArrival,
  CastStatus,
  ExplainerDetail,
  Flashcard,
  InstallProgress,
  KioskStatus,
  LearnerProfile,
  LibraryChanged,
  ModelCatalogItem,
  ModelTier,
  LocalEngineStatus,
  PhoneDropAttachedEvent,
  ProfilesState,
  SearchHit,
  Settings,
  Skin,
  StudyStats,
  Subject,
  Theme,
  Topic,
} from './types';

type Mode = 'studio' | 'review' | 'graph' | 'code';

const OFFLINE_LESSON_SLUGS = [LAB_STARTER_SLUG, GAME_STARTER_SLUG, DECK_STARTER_SLUG, SOLVE_STARTER_SLUG];

/** The Stage was busy when the build was asked for: its canvas waits until the learner asks. */
const KEEP_STAGE = Symbol('keep-stage');

const CHAT_MIN = 300;
const CHAT_MAX = 640;
function formatStageEvidence(ctx?: StageContext): string {
  const stage = ctx?.stage ?? '';
  const huntMatch = /\bhunt\s+(found|revealed)=([^\s]+)/.exec(stage);
  if (huntMatch) {
    const base = `${huntMatch[1] === 'revealed' ? 'revealed' : 'found'} ${huntMatch[2]}`;
    return ctx?.missedConcepts?.length ? `${base}, missed: ${ctx.missedConcepts.join(', ')}` : base;
  }
  const waitMatch = /\bwait:[^\s=]+=([^\s]+)/.exec(stage);
  if (waitMatch) return `prediction ${waitMatch[1]}`;
  return 'gate passed';
}

const clampChat = (width: number) => Math.min(CHAT_MAX, Math.max(CHAT_MIN, Math.round(width)));

const byOrderThenName = <T extends { sortOrder: number; name: string }>(a: T, b: T) =>
  a.sortOrder - b.sortOrder || a.name.toLowerCase().localeCompare(b.name.toLowerCase());

function mergeSubject(list: Subject[], next: Subject): Subject[] {
  const idx = list.findIndex((s) => s.id === next.id);
  const merged = idx >= 0 ? list.map((s, i) => (i === idx ? next : s)) : [...list, next];
  return [...merged].sort(byOrderThenName);
}

function mergeTopic(list: Subject[], subjectId: string, next: Topic): Subject[] {
  return list.map((s) => {
    if (s.id !== subjectId) return s;
    const idx = s.topics.findIndex((topic) => topic.id === next.id);
    const topics = idx >= 0 ? s.topics.map((topic, i) => (i === idx ? next : topic)) : [...s.topics, next];
    return { ...s, topics: [...topics].sort(byOrderThenName) };
  });
}

/** Keys that open the WebView inspector. */
const inspectorKey = (event: KeyboardEvent) =>
  event.key === 'F12' || (event.metaKey && (event.altKey || event.shiftKey) && event.key.toLowerCase() === 'i');

const typing = (target: EventTarget | null) =>
  target instanceof HTMLElement && (target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName));

/**
 * One learner's studio at a time. A switch remounts the whole studio, so nothing of the last
 * learner (an open chat, a lesson on stage, a half-typed message) survives into the next one.
 */
export function App() {
  // Fixed by brand.toml at build time, so the hooks below never change order.
  return PRODUCT.modes.includes('study') ? <StudyApp /> : <Workstation />;
}

function StudyApp() {
  const [profiles, setProfiles] = useState<ProfilesState | null>(null);
  const [epoch, setEpoch] = useState(0);
  const activeId = useRef<string | null>(null);
  // The lock is machine-wide: the next studio starts from the last known status, never unlocked.
  const kiosk = useRef<KioskStatus | null>(null);
  // Asked for during the first render, once per studio.
  const boot = useRef<Promise<Bootstrap | null>>();
  boot.current ??= loadBootstrap(OFFLINE_LESSON_SLUGS);

  const applyProfiles = useCallback((next: ProfilesState) => {
    const previous = activeId.current;
    activeId.current = next.activeProfileId;
    if (previous !== null && previous !== next.activeProfileId) {
      boot.current = undefined;
      setEpoch((n) => n + 1);
    }
    setProfiles({ activeProfileId: next.activeProfileId, profiles: next.profiles });
  }, []);

  const rememberKiosk = useCallback((status: KioskStatus) => {
    kiosk.current = status;
  }, []);

  // Uncaught errors in this window go out as scrubbed diagnostics; detached on unmount.
  useEffect(() => installErrorReporting(), []);

  useEffect(() => {
    const reload = () => call<ProfilesState>('profiles_list').then(applyProfiles, () => {});
    void boot.current?.then((info) => {
      // A switch that already answered is newer than the snapshot.
      if (activeId.current !== null) return;
      if (info?.profiles) applyProfiles(info.profiles);
      else void reload();
    });
    return subscribeEvents({ profileSwitched: reload, reconnected: reload });
  }, [applyProfiles]);

  return (
    <Studio
      key={epoch}
      boot={boot.current}
      profiles={profiles}
      onProfiles={applyProfiles}
      kioskSeed={kiosk.current}
      onKiosk={rememberKiosk}
    />
  );
}

/** Where this learner was on this Mac, so a cold launch opens there. */
interface LastSession {
  conversationId?: string | null;
  explainerId?: string | null;
  draft?: string;
}

function readLastSession(profileId: string): LastSession {
  try {
    return (JSON.parse(readPref(`session:${profileId}`) ?? 'null') as LastSession | null) ?? {};
  } catch {
    return {};
  }
}

interface StudioProps {
  boot: Promise<Bootstrap | null>;
  profiles: ProfilesState | null;
  onProfiles: (next: ProfilesState) => void;
  kioskSeed: KioskStatus | null;
  onKiosk: (status: KioskStatus) => void;
}

function Studio(props: StudioProps) {
  // Re-renders the whole tree in the new language; `t` reads the same locale.
  const locale = useLocale();
  const rtl = isRtl(locale);
  const [status, setStatus] = useState<LocalEngineStatus | null>(null);
  const [engines, setEngines] = useState<Engines | null>(null);
  const offlineMode = status?.offlineMode ?? engines?.offlineMode ?? true;
  // A cloud CLI (agy or Claude) answers instead of the local model.
  const cliActive = activeCli(engines) !== null;
  const customActive = customReady(engines);
  const tutorName = engineTutorName(engines && { ...engines, offlineMode }, status);
  const aiUp = customActive || (cliActive ? !offlineMode : canAnswer(status));
  const [seed] = useState(() => props.boot.then((info) => info?.conversations));
  const chat = useChat(tutorName, aiUp, seed);
  const chatResyncRef = useRef(chat.resync);
  chatResyncRef.current = chat.resync;
  const [speeding, setSpeeding] = useState(false);
  const fullSpeed = async () => {
    setSpeeding(true);
    await call<LocalEngineStatus>('local_engine_full_speed').then(setStatus, (e) => notify(errorText(e), 'bad'));
    setSpeeding(false);
  };
  const [theme, setTheme] = useState<Theme>(storedTheme);
  const [skin, setSkin] = useState<Skin>(storedSkin);
  const [thinking, setThinking] = useState(false);
  const [subjects, setSubjects] = useState<Subject[]>([]);
  const [libraryReady, setLibraryReady] = useState(false);
  const [stats, setStats] = useState<StudyStats | null>(null);
  const [revision, setRevision] = useState(0);
  const trail = useTrail(chat.activeId, revision);
  const [refreshNonce, setRefreshNonce] = useState(0);
  const [progress, setProgress] = useState<InstallProgress | null>(null);
  const [mode, setMode] = useState<Mode>(PRODUCT.defaultMode === 'code' ? 'code' : 'studio');
  const [filter, setFilter] = useState<LibraryFilter>({ view: 'all' });
  const [reviewScope, setReviewScope] = useState<ReviewScope | null>(null);
  // The learner's place in a review lives here, so asking the tutor or opening a lesson never loses it.
  const reviewSession = useReviewSession(reviewScope ?? {}, reviewScope !== null, true);
  /** A second review started while one is paused, so the paused queue is left alone. */
  const [sideScope, setSideScope] = useState<ReviewScope | null>(null);
  const sideSession = useReviewSession(sideScope ?? {}, sideScope !== null);
  /** Where ending a review lands. */
  const reviewReturn = useRef<Mode>('studio');
  const [fromGraph, setFromGraph] = useState(false);
  const fromGraphRef = useRef(fromGraph);
  fromGraphRef.current = fromGraph;
  const graphMemory = useRef<GraphMemory | null>(null);
  const [paneArrivals, setPaneArrivals] = useState<Arrival[]>([]);
  // After a prediction on a board: what comes next, offered once the board has finished explaining.
  const [afterBet, setAfterBet] = useState<{ conversationId: string; revealed: boolean; next?: Arrival } | null>(null);
  const afterBetRef = useRef(afterBet);
  afterBetRef.current = afterBet;
  // The saved id of the board drawn live, known once its turn has stored it.
  const liveBoardRef = useRef<{ head: Record<string, unknown> | undefined; id: string } | null>(null);
  const liveOpsRef = useRef(chat.liveStageOps);
  liveOpsRef.current = chat.liveStageOps;
  const boardRevealed = useCallback(() => setAfterBet((prev) => prev && { ...prev, revealed: true }), []);
  const [paneSaid, setPaneSaid] = useState<{ text: string; seq: number }>({ text: '', seq: 0 });
  const announcePane = useCallback((text: string) => {
    setPaneSaid((prev) => ({ text, seq: prev.seq + 1 }));
  }, []);
  const [target, setTarget] = useState<StageTarget | null>(null);
  const [explainer, setExplainer] = useState<ExplainerDetail | null>(null);
  /** A learner's file on the Stage; never beside a lesson. */
  const [source, setSource] = useState<{ attachmentId: string; page?: number } | null>(null);
  const [craftingDismissed, setCraftingDismissed] = useState(false);
  /** The build whose page the learner left. It outlives later turns; a turn's own draft does not. */
  const [dismissedBuild, setDismissedBuild] = useState<string | null>(null);
  /** The build whose page the learner asked for from inside another lesson. */
  const [watchedBuild, setWatchedBuild] = useState<string | null>(null);
  /** Finished lessons waiting in chats that are not on screen: chat id to lesson id. */
  const [readyChats, setReadyChats] = useState<ReadonlyMap<string, string>>(new Map());
  const [focus, setFocus] = useState(false);
  const [railCollapsed, setRailCollapsed] = useState(() => readPref('rail') === 'collapsed');
  const [chatWidth, setChatWidth] = useState(() => clampChat(Number(readPref('chatWidth')) || 400));
  const [searching, setSearching] = useState(false);
  const [setup, setSetup] = useState(false);
  const [syllabusOpen, setSyllabusOpen] = useState(false);
  const [offlineLessons, setOfflineLessons] = useState<string[]>([]);
  const [kiosk, setKiosk] = useState<KioskStatus | null>(props.kioskSeed);
  const [kioskDialog, setKioskDialog] = useState<'unlock' | 'setup' | null>(null);
  const [profileOpen, setProfileOpen] = useState(false);
  const [learnersOpen, setLearnersOpen] = useState(false);
  const [arrivals, setArrivals] = useState<AirDropArrival[]>([]);
  const [allowAirdrop, setAllowAirdrop] = useState(true);
  const [phoneDropCloseSeq, setPhoneDropCloseSeq] = useState(0);
  const [voiceToggleSeq, setVoiceToggleSeq] = useState(0);
  const [voiceListening, setVoiceListening] = useState(false);
  const [viewingLegacyOverLive, setViewingLegacyOverLive] = useState(false);
  const [stagePulse, setStagePulse] = useState<{ kind: string; intensity?: number; nonce: number } | null>(null);
  const stagePulseTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const studioMountedRef = useRef(true);
  const activeSheetBranchRef = useRef('main');
  const prevLiveStageCountRef = useRef(0);
  const prevLiveStageSourceRef = useRef('');
  const [cast, setCast] = useState<CastStatus | null>(null);
  const [castStageOpen, setCastStageOpen] = useState(false);
  const [castFrameTick, setCastFrameTick] = useState(0);
  const [unreadCoachNotes, setUnreadCoachNotes] = useState(0);
  const [lastMastery, setLastMastery] = useState<MasteryUpdate | null>(null);
  const castWasConnectedRef = useRef(false);
  const lastCoachNoteKeyRef = useRef<string | null>(null);
  const locked = kiosk?.active === true;
  const { onKiosk } = props;
  useEffect(() => {
    if (kiosk) onKiosk(kiosk);
  }, [kiosk, onKiosk]);
  const lockedRef = useRef(locked);
  lockedRef.current = locked;
  const modeRef = useRef(mode);
  modeRef.current = mode;
  const targetRef = useRef(target);
  targetRef.current = target;
  const explainerRef = useRef(explainer);
  explainerRef.current = explainer;
  const sourceRef = useRef(source);
  sourceRef.current = source;
  const castStageOpenRef = useRef(castStageOpen);
  castStageOpenRef.current = castStageOpen;
  const isStreaming = turnActive(chat.turn);
  const activeTurnRef = useRef(false);
  activeTurnRef.current = isStreaming;
  const lessonBuilds = useLessonBuilds(chat.activeId);
  const activeBuild = lessonBuilds.active;
  const activeBuildRef = useRef<string | null>(null);
  const dismissedBuildRef = useRef<string | null>(null);
  dismissedBuildRef.current = dismissedBuild;
  activeBuildRef.current = activeBuild?.id ?? null;
  const dismissCrafting = useCallback(() => {
    setCraftingDismissed(true);
    setWatchedBuild(null);
    if (activeBuildRef.current) setDismissedBuild(activeBuildRef.current);
  }, []);
  // The build's age on the clock the elapsed timer reads, fixed once per build.
  const buildSince = useMemo(
    () => (activeBuild?.startedMs ? performance.now() - Math.max(0, Date.now() - activeBuild.startedMs) : 0),
    [activeBuild?.id, activeBuild?.startedMs],
  );
  const stageUsedRef = useRef(false);
  // What was on the Stage when each build was asked for. Its canvas may cover that lesson if it is
  // untouched, never one that opened later.
  const coversRef = useRef(new Map<string, string | null | typeof KEEP_STAGE>());
  for (const build of lessonBuilds.current) {
    if (!buildOpen(build) || coversRef.current.has(build.id)) continue;
    const busy = stageUsedRef.current || (isStreaming && craftingDismissed);
    coversRef.current.set(build.id, busy ? KEEP_STAGE : (target?.idOrSlug ?? null));
  }
  const followedInTurnRef = useRef<string | null>(null);
  const castRunningRef = useRef(false);
  castRunningRef.current = cast?.running === true;
  const showLivingSheetRef = useRef(false);
  const viewingCastStageRef = useRef(false);
  const draftViewRef = useRef(false);
  const turnStartedAt = useRef(0);
  const prevTurnKeyRef = useRef<string | null>(null);
  const activeTurnKey = isStreaming ? (chat.activeId ?? '__active__') : null;
  if (activeTurnKey !== prevTurnKeyRef.current) {
    turnStartedAt.current = activeTurnKey ? performance.now() : 0;
    prevTurnKeyRef.current = activeTurnKey;
  }
  const prevStreamingRef = useRef(false);
  useEffect(() => {
    if (isStreaming && !prevStreamingRef.current) {
      setCraftingDismissed(false);
    }
    if (!isStreaming) {
      followedInTurnRef.current = null;
    }
    prevStreamingRef.current = isStreaming;
  }, [isStreaming]);
  /** The stored profile: a language change must not mark an unanswered profile configured. */
  const profileRef = useRef<LearnerProfile | null>(null);

  /** One language for the app, the tutor's replies and new lessons: the profile stores it. */
  const changeLanguage = useCallback((next: Locale) => {
    setLocale(next);
    call<LearnerProfile>('update_learner_profile', {
      language: next,
      configured: profileRef.current?.configured ?? false,
    }).then(
      (stored) => (profileRef.current = stored),
      (reason) => notify(errorText(reason), 'bad'),
    );
  }, []);

  const timer = useRef<ReturnType<typeof setTimeout>>();
  const librarySeq = useRef(0);
  const pendingLibraryReload = useRef(false);
  /** When the app itself last took a click or key. Input inside the explainer frame never lands here. */
  const ownInput = useRef(-Infinity);

  useEffect(() => {
    const mark = () => (ownInput.current = performance.now());
    document.addEventListener('pointerdown', mark, true);
    document.addEventListener('keydown', mark, true);
    return () => {
      document.removeEventListener('pointerdown', mark, true);
      document.removeEventListener('keydown', mark, true);
    };
  }, []);

  /** The engine was asked what it runs and did not say. */
  const [engineSilent, setEngineSilent] = useState(false);
  const engineUnknown = status === null && !engineSilent;
  const refreshStatus = useCallback(() => {
    call<LocalEngineStatus | null>('local_engine_status').then((now) => (now ? setStatus(now) : setEngineSilent(true)), () => setEngineSilent(true));
  }, []);

  const libraryAsked = useRef(false);
  const loadLibrary = useCallback(() => {
    libraryAsked.current = true;
    const seq = ++librarySeq.current;
    Promise.all([call<Subject[]>('list_subjects_tree'), call<StudyStats>('get_study_stats')]).then(
      ([tree, numbers]) => {
        if (seq !== librarySeq.current) return;
        setSubjects(tree);
        setStats(numbers);
        setLibraryReady(true);
      },
      (reason) => notify(errorText(reason), 'bad'),
    );
  }, []);

  /** Immediate library + category tree refresh (zero debounce). */
  const reloadLibraryNow = useCallback(() => {
    clearTimeout(timer.current);
    timer.current = undefined;
    pendingLibraryReload.current = false;
    setRevision((n) => n + 1);
    loadLibrary();
  }, [loadLibrary]);

  /** Leading + trailing coalesce: first event refreshes immediately, rapid bursts fold into one trailing read. */
  const scheduleLibraryReload = useCallback(() => {
    if (!timer.current) {
      setRevision((n) => n + 1);
      loadLibrary();
      timer.current = setTimeout(() => {
        timer.current = undefined;
        if (pendingLibraryReload.current) {
          pendingLibraryReload.current = false;
          setRevision((n) => n + 1);
          loadLibrary();
        }
      }, 120);
    } else {
      pendingLibraryReload.current = true;
    }
  }, [loadLibrary]);

  useEffect(() => () => clearTimeout(timer.current), []);

  const openExplainer = useCallback(
    (idOrSlug: string, version?: number) => {
      if (modeRef.current === 'review' && reviewReturn.current === 'graph') {
        setFromGraph(true);
      }
      setMode('studio');
      modeRef.current = 'studio';
      setCastStageOpen(false);
      castStageOpenRef.current = false;
      setSource(null);
      setViewingLegacyOverLive(true);
      chat.releaseSettledStage?.();
      setTarget((current) => {
        if (current && current.idOrSlug === idOrSlug && current.version === version) return current;
        const next: StageTarget = version === undefined ? { idOrSlug } : { idOrSlug, version };
        targetRef.current = next;
        return next;
      });
    },
    [chat.releaseSettledStage],
  );

  const openArrival = useCallback(
    (a: Arrival) => {
      openExplainer(a.id, a.version);
      setPaneArrivals((prev) => prev.filter((item) => item.id !== a.id));
    },
    [openExplainer],
  );

  // Opening the lesson, or its chat, answers the mark beside it.
  useEffect(() => {
    setReadyChats((prev) => {
      const left = [...prev].filter(([chatId, id]) => chatId !== chat.activeId && id !== target?.idOrSlug);
      return left.length === prev.size ? prev : new Map(left);
    });
  }, [chat.activeId, target?.idOrSlug]);

  useEffect(() => {
    if (!target) return;
    setPaneArrivals((prev) =>
      prev.filter((a) => {
        const matches = a.id === target.idOrSlug || (a.slug !== undefined && a.slug === target.idOrSlug);
        if (!matches) return true;
        return target.version !== undefined && a.version > target.version;
      }),
    );
  }, [target]);

  const autoOpenExplainer = useCallback(
    (a: Arrival) => {
      // The saved copy of the board on screen: swapping to it would drop the learner's answer.
      if (a.kind === 'board' && !a.background && showLivingSheetRef.current && (!a.conversationId || a.conversationId === chatIdRef.current)) {
        liveBoardRef.current = { head: liveOpsRef.current?.[0], id: a.id };
        return;
      }
      const currentTarget = targetRef.current;
      const loaded = explainerRef.current;
      const matchesCurrent =
        currentTarget !== null &&
        (currentTarget.idOrSlug === a.id ||
          (a.slug !== undefined && currentTarget.idOrSlug === a.slug) ||
          (loaded !== null && (loaded.id === a.id || (a.slug !== undefined && loaded.slug === a.slug))));
      if (matchesCurrent && modeRef.current === 'studio' && !sourceRef.current && !showLivingSheetRef.current) {
        const shownVersion = currentTarget.version ?? loaded?.currentVersion;
        if (shownVersion !== undefined && a.version <= shownVersion) {
          return;
        }
      }
      const view: PaneFacts['view'] =
        modeRef.current === 'review'
          ? 'review'
          : modeRef.current === 'graph'
            ? 'graph'
            : sourceRef.current !== null
              ? 'source'
              : draftViewRef.current
                ? 'draft'
                : showLivingSheetRef.current
                ? 'sheet'
                : currentTarget !== null
                  ? 'stage'
                  : viewingCastStageRef.current
                    ? 'cast'
                    : 'library';
      const active = document.activeElement;
      const typing =
        active instanceof HTMLElement &&
        Boolean(active.closest('.stage-col')) &&
        active.matches('input, textarea, [contenteditable]:not([contenteditable="false"])');
      const openId = currentTarget ? (loaded?.id ?? currentTarget.idOrSlug) : null;
      const decision = decideHandover(
        {
          view,
          openId,
          openSlug: currentTarget ? (loaded?.slug ?? currentTarget.idOrSlug) : null,
          // “Stay on …” is an answer: the finished lesson then waits beside it.
          inUse: stageUsedRef.current || (a.buildId !== undefined && a.buildId === dismissedBuildRef.current),
          board: loaded?.kind === 'board',
          casting: castRunningRef.current,
          typing,
          followedInTurn: followedInTurnRef.current,
          conversationId: chatIdRef.current,
        },
        a,
      );
      const title = a.title || a.slug || a.id;
      if (decision === 'follow') {
        if (a.background) {
          setAfterBet(null);
          chat.dismissLiveStage?.();
        }
        if (modeRef.current === 'graph') {
          setFromGraph(true);
        }
        openExplainer(a.id, a.version);
        if (a.fromTurn) {
          followedInTurnRef.current = a.id;
        }
        announcePane(t('live.opened', { title }));
        return;
      }
      announcePane(t(a.id === openId ? 'live.newVersion' : 'live.ready', { title }));
      setPaneArrivals((prev) => [a, ...prev.filter((item) => item.id !== a.id)].slice(0, 6));
      if (a.background && a.conversationId && a.conversationId !== chatIdRef.current) {
        const chatId = a.conversationId;
        setReadyChats((prev) => new Map(prev).set(chatId, a.id));
      }
      const bet = afterBetRef.current;
      if (bet && a.background && a.kind !== 'board' && a.conversationId === bet.conversationId) {
        setAfterBet((prev) => prev && { ...prev, next: a });
      }
    },
    [announcePane, chat.dismissLiveStage, openExplainer],
  );

  const handleFrameVersion = useCallback((id: string, slug: string, loadedVersion: number) => {
    setPaneArrivals((prev) =>
      prev.filter((a) => {
        const matches = a.id === id || (a.slug !== undefined && a.slug === slug);
        return !matches || a.version > loadedVersion;
      }),
    );
  }, []);

  const [shareOpen, setShareOpen] = useState(false);

  const closeExplainer = useCallback(() => {
    setShareOpen(false);
    setViewingLegacyOverLive(false);
    targetRef.current = null;
    explainerRef.current = null;
    setTarget(null);
    setExplainer(null);
    setSource(null);
    setFocus(false);
    setFromGraph(false);
  }, []);

  const openSource = useCallback(
    (attachmentId: string, page?: number) => {
      setMode('studio');
      modeRef.current = 'studio';
      setCastStageOpen(false);
      castStageOpenRef.current = false;
      // The lesson stays where it is, under the file.
      setFocus(false);
      const next = page && page >= 1 ? { attachmentId, page } : { attachmentId };
      setSource(next);
      sourceRef.current = next;
    },
    [],
  );

  const handleExplainerLoaded = useCallback((next: ExplainerDetail) => {
    explainerRef.current = next;
    setExplainer(next);
    if (fromGraphRef.current) {
      graphMemory.current = {
        selected: next.id,
        view: graphMemory.current?.view ?? { zoom: 1, x: 0, y: 0 },
      };
    }
  }, []);

  const handleSubjectUpserted = useCallback((created: Subject) => {
    setSubjects((prev) => mergeSubject(prev, created));
  }, []);

  const handleTopicUpserted = useCallback((subjectId: string, created: Topic) => {
    setSubjects((prev) => mergeTopic(prev, subjectId, created));
  }, []);

  const applyCastStatus = useCallback((next: CastStatus | null) => {
    setCast(next);
    if (!next?.running) {
      setShareOpen(false);
      setCastStageOpen(false);
      castStageOpenRef.current = false;
      castWasConnectedRef.current = false;
      setCastFrameTick(0);
      setUnreadCoachNotes(0);
      setFocus(false);
    } else if (!next.connectedDevice) {
      castWasConnectedRef.current = false;
      setCastFrameTick(0);
    }
  }, []);

  const openCastStage = useCallback(() => {
    setMode('studio');
    modeRef.current = 'studio';
    closeExplainer();
    setCastStageOpen(true);
    castStageOpenRef.current = true;
    setUnreadCoachNotes(0);
  }, [closeExplainer]);

  const closeCastStage = useCallback(() => {
    setCastStageOpen(false);
    castStageOpenRef.current = false;
    setFocus(false);
  }, []);

  const startReviewRef = useRef<(scope: ReviewScope) => void>(() => {});
  startReviewRef.current = (scope) => {
    if (modeRef.current !== 'review') reviewReturn.current = modeRef.current;
    const paused = reviewScope !== null && reviewLeft(reviewSession) > 0;
    const same =
      reviewScope !== null &&
      scope.subjectSlug === reviewScope.subjectSlug &&
      scope.topicId === reviewScope.topicId &&
      scope.explainerId === reviewScope.explainerId &&
      !scope.exam === !reviewScope.exam &&
      !scope.practice === !reviewScope.practice &&
      !scope.sprint === !reviewScope.sprint;
    if (!paused) {
      setSideScope(null);
      setReviewScope(scope);
      // The same scope again still means a fresh read.
      reviewSession.setAttempt((n) => n + 1);
    } else if (same && !scope.trap && !scope.practice && !scope.sprint) {
      setSideScope(null);
    } else {
      setSideScope(scope);
      sideSession.setAttempt((n) => n + 1);
    }
    setCastStageOpen(false);
    castStageOpenRef.current = false;
    setMode('review');
    modeRef.current = 'review';
  };
  const startReview = useCallback((scope: ReviewScope) => startReviewRef.current(scope), []);

  /** Fast, Kiosk-safe full live refresh of the active view (Ctrl+R / Cmd+R / View -> Refresh View). */
  const refreshView = useCallback(() => {
    reloadLibraryNow();
    setRefreshNonce((n) => n + 1);
    void chat.refresh();
    refreshStatus();
    fetchEngines().then((found) => found && setEngines(found), () => {});
    getCastStatus().then((st) => {
      if (!st) return;
      applyCastStatus(st);
      if (st.running && st.connectedDevice && castStageOpenRef.current) {
        setCastFrameTick((n) => n + 1);
      }
    }, () => {});
  }, [applyCastStatus, chat.refresh, refreshStatus, reloadLibraryNow]);

  const changeTheme = useCallback((next: Theme) => {
    setTheme(next);
    call('update_settings', { theme: next }).catch((reason) => notify(errorText(reason), 'bad'));
  }, []);

  const changeSkin = useCallback((next: Skin) => {
    setSkin(next);
    call('update_settings', { skin: next }).catch((reason) => notify(errorText(reason), 'bad'));
  }, []);

  const changeThinking = useCallback((next: boolean) => {
    setThinking(next);
    call('update_settings', { thinkingEnabled: next }).catch((reason) => {
      setThinking(!next);
      notify(errorText(reason), 'bad');
    });
  }, []);

  useEffect(() => applyTheme(theme), [theme]);
  useEffect(() => applySkin(skin), [skin]);
  useEffect(() => writePref('rail', railCollapsed ? 'collapsed' : 'open'), [railCollapsed]);
  useEffect(() => writePref('chatWidth', String(chatWidth)), [chatWidth]);

  const applyKiosk = useCallback((next: KioskStatus) => {
    setKiosk(next);
    // Whatever was open for configuring the lock, or the AI engine, must not outlive the lock.
    if (next.active) setSetup(false);
    setKioskDialog((open) => (open === 'unlock' && !next.active ? null : open === 'setup' && next.active ? null : open));
  }, []);

  /** Locked: ask for the password. Unlocked: offer to lock. */
  const toggleKiosk = useCallback(() => {
    if (!kiosk) return;
    setKioskDialog(kiosk.active ? 'unlock' : 'setup');
  }, [kiosk]);

  const openSetup = useCallback(() => {
    if (!lockedRef.current) setSetup(true);
  }, []);

  // What this Mac can run, read while no tutor is running: it either starts one or offers one.
  const [localModels, setLocalModels] = useState<ModelCatalogItem[] | null>(null);
  /** Bumped so a list already being read is dropped too. */
  const [modelsEpoch, setModelsEpoch] = useState(0);
  const [chosenTier, setChosenTier] = useState<ModelTier | null>(null);
  const [provisioning, setProvisioning] = useState(false);
  /** The first tutor has just arrived, and nothing was asked yet. */
  const [firstReply, setFirstReply] = useState(false);
  const readLocalModels = () => {
    let off = false;
    call<ModelCatalogItem[]>('local_engine_models').then((list) => !off && Array.isArray(list) && setLocalModels(runnable(list)), () => {});
    return () => {
      off = true;
    };
  };
  useEffect(() => {
    if (engineUnknown || aiUp || cliActive || localModels) return;
    return readLocalModels();
  }, [engineUnknown, aiUp, cliActive, localModels, modelsEpoch]);
  const matched = (chosenTier && tierPick(localModels ?? [], chosenTier)) || hardwareModel(localModels);
  const lastUsed = findLocalModel(localModels ?? [], status?.activeModel);
  const toWake = lastUsed?.installed ? lastUsed : matched?.installed ? matched : (localModels?.find((m) => m.installed) ?? null);
  const tour = useWalkthrough();
  /** Why the chosen tutor did not arrive, until it is tried again. */
  const [setupError, setSetupError] = useState<string | null>(null);
  const setUpTutor = async (model: ModelCatalogItem) => {
    if (provisioning) return;
    expectCancel();
    setProvisioning(true);
    setSetupError(null);
    setProgress(null);
    try {
      await provisionTutor({ model, installed: status?.installed ?? model.installed, engines, onLocalEngine: setStatus, onEngines: setEngines });
      if (!model.installed) setFirstReply(true);
      setLocalModels(null);
    } catch (reason) {
      if (isCancelledError(reason) && wasPaused()) {
        // Its bar stays, with the way to go on.
      } else if (isCancelledError(reason)) {
        setProgress(null);
        announceCancelled();
      } else {
        setProgress(null);
        setSetupError(errorText(reason));
        notify(errorText(reason), 'bad');
        // A tutor that is here and will not start needs its settings; one that did not arrive is asked for again.
        if (model.installed) openSetup();
      }
    } finally {
      setProvisioning(false);
    }
  };
  const { cancelling: cancellingDownload, cancel: cancelDownload } = useDownloadCancel({
    cancelled: () => setProgress(null),
    failed: (reason) => notify(errorText(reason), 'bad'),
  });
  // A question asked while the engine is asleep wakes it, once: a failed start is the learner's to retry.
  // Asking anything ends the first steps, whichever way it was asked.
  useEffect(() => void (chat.turn && tour.finish()), [chat.turn?.turnId]);
  const wokenFor = useRef<string | null>(null);
  const waiting = chat.anyQueuedTurnId;
  const modelsChanged = () => {
    setLocalModels(null);
    setModelsEpoch((n) => n + 1);
    wokenFor.current = null;
  };
  // Waking a model before the engine has said what it runs could take another's place.
  useEffect(() => {
    if (waiting && engineUnknown) refreshStatus();
  }, [waiting, engineUnknown, refreshStatus]);
  useEffect(() => {
    if (!waiting || wokenFor.current === waiting || engineUnknown || aiUp || cliActive || status?.loading || provisioning || !toWake) return;
    wokenFor.current = waiting;
    void setUpTutor(toWake);
  }, [waiting, engineUnknown, aiUp, cliActive, status?.loading, provisioning, toWake]);

  const cliThink = cliThinking(engines);
  const thinkOnCli = (effort: AgyEffort) => {
    if (!engines || engines.provider === 'local_engine' || engines.provider === 'custom') return;
    applySelection(engines, { provider: engines.provider, effort }).then(setEngines, (reason) => notify(errorText(reason), 'bad'));
  };

  useEffect(() => {
    let cancelled = false;
    const start = async () => {
      const info = await props.boot;
      if (cancelled) return;
      // A reload that has already started is newer than the snapshot.
      if (!info) loadLibrary();
      else if (!libraryAsked.current) {
        setSubjects(info.subjects);
        setStats(info.studyStats);
        setLibraryReady(true);
      }
      // A reloaded WebView must come back locked, so the lock is read with everything else.
      const [settings, localEngine, lock, profile, initialCast] = info
        ? ([info.settings, info.localEngineStatus, info.kioskStatus, info.learnerProfile, info.castStatus] as const)
        : await Promise.all([
            call<Settings>('get_settings'),
            call<LocalEngineStatus>('local_engine_status'),
            call<KioskStatus>('kiosk_status').catch(() => null),
            call<LearnerProfile>('get_learner_profile').catch(() => null),
            getCastStatus().catch(() => null),
          ]);
      if (cancelled) return;
      if (initialCast) applyCastStatus(initialCast);
      if (profile) {
        profileRef.current = profile;
        const stored = matchLocale(profile.language) ?? 'en';
        const system = detectLocale();
        // First boot on this Mac: a profile still on the default follows the system language.
        if (!hasChosenLocale() && stored === 'en' && system !== 'en') changeLanguage(system);
        else setLocale(stored);
      }
      setStatus(localEngine);
      if (info?.localEnginePending) refreshStatus();
      if (lock) setKiosk(lock);
      setAllowAirdrop(settings.kioskAllowAirdrop !== false);
      if (settings.theme === 'light' || settings.theme === 'dark') setTheme(settings.theme);
      const parsedSkin = parseSkin(settings.skin);
      if (parsedSkin) setSkin(parsedSkin);
      setThinking(settings.thinkingEnabled === true);
      tour.begin(settings);
      // First boot lands in a lesson; setting up a tutor waits until the learner asks. A deleted starter is skipped.
      if (!settings.onboardingCompleted && !lock?.active) {
        call('update_settings', { onboardingCompleted: true }).catch(() => {});
        call('get_explainer', { idOrSlug: FLAGSHIP_STARTER_SLUG }).then(
          () => {
            // Never over something the learner has already opened.
            if (!cancelled && targetRef.current === null && !sourceRef.current && modeRef.current === 'studio') openExplainer(FLAGSHIP_STARTER_SLUG);
          },
          () => {},
        );
      }
      // Settings say which engine API the backend speaks; only then is it asked.
      detectUnified(settings);
      const found = info?.engines ? normalizeEngines(info.engines) : await fetchEngines().catch(() => null);
      if (cancelled) return;
      if (found) setEngines(found);
      const bootCli = activeCli(found ?? null) !== null;
      const bootOffline = localEngine?.offlineMode ?? found?.offlineMode ?? true;
      const bootReady = customReady(found ?? null) || (bootCli ? !bootOffline : canAnswer(localEngine));
      const pending = Array.isArray(info?.pendingArrivals) ? info.pendingArrivals : [];
      const latePending = await call<AirDropArrival[]>('list_pending_arrivals').catch(() => []);
      if (cancelled) return;
      const seen = new Set<string>();
      for (const arrival of [...pending, ...(Array.isArray(latePending) ? latePending : [])]) {
        if (!arrival?.id || seen.has(arrival.id)) continue;
        seen.add(arrival.id);
        handleAirDropRef.current(arrival, bootReady);
      }
    };
    start().catch((reason) => {
      if (!cancelled) notify(errorText(reason), 'bad');
    });
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    let stale = false;
    const ask = () =>
      Promise.all(
        OFFLINE_LESSON_SLUGS.map((slug) =>
          call('get_explainer', { idOrSlug: slug }).then(
            () => slug,
            () => null,
          ),
        ),
      ).then((found) => found.filter((slug): slug is string => slug !== null));
    const found = revision === 0 ? props.boot.then((info) => info?.foundSlugs ?? ask()) : ask();
    void found.then((slugs) => !stale && setOfflineLessons(slugs));
    return () => {
      stale = true;
    };
  }, [revision]);

  useEffect(() => {
    studioMountedRef.current = true;
    return () => {
      studioMountedRef.current = false;
      if (stagePulseTimerRef.current) {
        clearTimeout(stagePulseTimerRef.current);
        stagePulseTimerRef.current = null;
      }
    };
  }, []);

  const triggerStagePulse = useCallback((ev: { kind: string; intensity?: number; durationMs?: number }) => {
    if (!studioMountedRef.current || !ev?.kind) return;
    const reducedMotion =
      typeof window !== 'undefined' &&
      typeof window.matchMedia === 'function' &&
      window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    if (reducedMotion) return;
    if (stagePulseTimerRef.current) {
      clearTimeout(stagePulseTimerRef.current);
      stagePulseTimerRef.current = null;
    }
    const duration = Math.min(600, Math.max(80, typeof ev.durationMs === 'number' && Number.isFinite(ev.durationMs) ? ev.durationMs : 180));
    setStagePulse((prev) => ({
      kind: ev.kind,
      intensity: ev.intensity,
      nonce: (prev?.nonce ?? 0) + 1,
    }));
    stagePulseTimerRef.current = setTimeout(() => {
      stagePulseTimerRef.current = null;
      if (studioMountedRef.current) setStagePulse(null);
    }, duration);
  }, []);

  // Any newly arriving live stage ops surface the Living Sheet immediately — never hidden behind a legacy explainer.
  useEffect(() => {
    const count = chat.liveStageOps?.length ?? 0;
    const src = chat.liveStageSource ?? '';
    if (count > 0 && (count > prevLiveStageCountRef.current || src !== prevLiveStageSourceRef.current)) {
      setViewingLegacyOverLive(false);
    }
    prevLiveStageCountRef.current = count;
    prevLiveStageSourceRef.current = src;
  }, [chat.liveStageOps, chat.liveStageSource]);

  const handlers = useRef({
    tutor: chat.handleEvent,
    stageRpcOps: chat.handleStageRpcOps,
    stagePulse: triggerStagePulse,
    menu: (_action: string, _explainerId?: string) => {},
    phoneDrop: (_ev: PhoneDropAttachedEvent) => {},
  });
  handlers.current.tutor = chat.handleEvent;
  handlers.current.stageRpcOps = chat.handleStageRpcOps;
  handlers.current.stagePulse = triggerStagePulse;
  useEffect(
    () =>
      subscribeEvents({
        tutorEvent: (raw) => {
          const event = handlers.current.tutor(raw);
          if (!event) return;
          if (event.type === 'tool_finished') {
            if (event.record.ok && event.record.name === 'log_mastery' && event.record.explainerId) {
              setLastMastery((prev) => ({
                explainerId: event.record.explainerId!,
                summary: event.record.summary,
                nonce: (prev?.nonce ?? 0) + 1,
              }));
              scheduleLibraryReload();
            }
          } else if (event.type === 'explainer_updated') {
            scheduleLibraryReload();
          } else if (event.type === 'library_changed') {
            scheduleLibraryReload();
          } else if (event.type === 'done' || event.type === 'error') {
            scheduleLibraryReload();
          }
        },
        installProgress: (next) => setProgress((held) => nextProgress(held, next)),
        libraryChanged: (payload?: LibraryChanged) => {
          scheduleLibraryReload();
          const idOrSlug = payload?.explainerId || payload?.slug;
          if (idOrSlug && payload?.castRecap) {
            notify(t('cast.recapSaved'), 'note', [
              { label: t('cast.recapOpen'), run: () => openExplainer(idOrSlug) },
              { label: t('app.review'), run: () => startReview({ explainerId: idOrSlug }) },
            ]);
          }
          if (payload && idOrSlug) {
            if (payload.fresh) {
              autoOpenExplainer({
                id: payload.explainerId ?? idOrSlug,
                slug: payload.slug,
                version: payload.version ?? 1,
                title: payload.title,
                kind: payload.kind,
                fromTurn: !payload.buildId && activeTurnRef.current,
                background: Boolean(payload.buildId),
                buildId: payload.buildId ?? undefined,
                conversationId: payload.conversationId,
              });
            }
          }
        },
        localEngineStatus: (next) => {
          setStatus(next);
          setEngines((prev) => (prev ? { ...prev, offlineMode: next.offlineMode } : prev));
        },
        kioskStatus: applyKiosk,
        kioskUnlockRequested: () => {
          if (lockedRef.current) setKioskDialog('unlock');
        },
        menu: (event) => handlers.current.menu(event.action, event.explainerId),
        airdropReceived: (arrival) => handleAirDropRef.current(arrival),
        airdropWarning: ({ message }) => notify(message, 'bad'),
        phoneDropAttached: (ev) => handlers.current.phoneDrop(ev),
        stageRpcOps: (ev) => handlers.current.stageRpcOps(ev),
        stagePulse: (ev) => handlers.current.stagePulse(ev),
        castStatus: applyCastStatus,
        castFrame: () => {
          setCastFrameTick((n) => n + 1);
          // Focus-safe: never hijack an active ExplainerStage, ReviewDeck, or ConceptGraph.
          // Only auto-open CastStage on the initial idle -> connected transition when idle in Studio.
          const isInitialConnect = !castWasConnectedRef.current;
          castWasConnectedRef.current = true;
          if (isInitialConnect && modeRef.current === 'studio' && targetRef.current === null && !sourceRef.current) {
            setCastStageOpen(true);
            setUnreadCoachNotes(0);
          }
        },
        castSightUpdate: (next) => {
          const fb = next.currentFeedback;
          if (!fb) return;
          const key = `${fb.seq}:${fb.analyzedAt}`;
          if (lastCoachNoteKeyRef.current === key) return;
          lastCoachNoteKeyRef.current = key;
          const viewingCast =
            modeRef.current === 'studio' && targetRef.current === null && castStageOpenRef.current;
          if (!viewingCast) {
            setUnreadCoachNotes((n) => n + 1);
          }
        },
        languageChanged: ({ locale: next }) => {
          const matched = matchLocale(next);
          if (matched) setLocale(matched);
          call<LearnerProfile>('get_learner_profile').then((p) => (profileRef.current = p), () => {});
        },
        reconnected: () => {
          void chatResyncRef.current();
          scheduleLibraryReload();
          refreshStatus();
          fetchEngines().then((found) => found && setEngines(found), () => {});
          call<KioskStatus>('kiosk_status').then(applyKiosk, () => {});
          getCastStatus().then((st) => {
            if (st) applyCastStatus(st);
          }, () => {});
        },
      }),
    [applyCastStatus, autoOpenExplainer, openExplainer, scheduleLibraryReload, refreshStatus, applyKiosk],
  );

  // Loading finishes without an event, so poll while it lasts.
  useEffect(() => {
    if (!status?.loading) return;
    const poll = setInterval(refreshStatus, 2000);
    return () => clearInterval(poll);
  }, [status?.loading, refreshStatus]);

  // Reset the "Back to Library" crafting dismissal once a turn finishes or chats switch.
  useEffect(() => {
    if (!isStreaming) setCraftingDismissed(false);
  }, [isStreaming, chat.activeId]);
  useEffect(() => {
    setDismissedBuild(null);
    setWatchedBuild(null);
  }, [chat.activeId]);

  // Polite 15-minute background update check + zero-intervention live hot-update apply when idle.
  useAppUpdate({ isStreaming: isStreaming || lessonBuilds.anyOpen });

  // Seamless in-place WebView reload after a live hot update (waits for streaming turns to finish).
  useHotUpdateReload({
    isStreaming: isStreaming || lessonBuilds.anyOpen,
    conversationId: chat.activeId,
    activeExplainerId: target?.idOrSlug ?? null,
    mode: mode === 'code' ? 'studio' : mode,
    filter,
    castStageOpen,
    focus,
    draft: chat.draft,
  });

  const [checkpointing, setCheckpointing] = useState(false);
  // The window and the half-written message are kept as they change, so a crash resumes like an update does.
  useCheckpoint(
    'shell',
    '',
    checkpointing
      ? { conversationId: chat.activeId, activeExplainerId: target?.idOrSlug ?? null, mode, filter, castStageOpen, focus, draft: '' }
      : null,
  );
  useCheckpoint('chat_draft', '', checkpointing && chat.draft.trim() !== '' ? { text: chat.draft } : null);

  // Restore the study session after a live hot reload, a silent native relaunch or a crash:
  // one path, from the checkpoints the last run left in the database.
  const resumed = useRef<{ hot: Promise<{ had: boolean; conversationId: string | null }>; conversation: Promise<boolean> }>();
  useEffect(() => {
    const hot = consumeHotReloadState().then(async (hotState) => {
      await loadCheckpoints();
      const review = restoredReviewScope();
      const typed = takeRestored<{ text?: string }>('chat_draft')?.text;
      if (hotState) {
        if (hotState.conversationId) void chat.select(hotState.conversationId);
        setFilter(hotState.filter);
        if (hotState.activeExplainerId) {
          openExplainer(hotState.activeExplainerId);
          if (hotState.focus) setFocus(true);
        } else if (hotState.castStageOpen) {
          setCastStageOpen(true);
          if (hotState.focus) setFocus(true);
        }
      }
      if (review) setReviewScope(review);
      if (hotState?.mode === 'review') setReviewScope((scope) => scope ?? review ?? {});
      if (hotState && hotState.mode !== 'studio') setMode(hotState.mode);
      // A crash can land before the window state was ever written: the unfinished review is still the place.
      else if (!hotState && review) setMode('review');
      const draft = hotState?.draft || typed;
      if (draft) chat.setDraft(draft);
      if (hotState?.reloaded) {
        notify(
          hotState.updatedVersion
            ? t('update.liveApplied', { version: hotState.updatedVersion })
            : t('update.liveAppliedGeneric'),
        );
      }
      setCheckpointing(true);
      return { had: Boolean(hotState), conversationId: hotState?.conversationId ?? null };
    });
    const conversation = call<{ conversationId: string | null }>('app_update_resume').then(
      async ({ conversationId }) => {
        const hotState = await hot;
        if (conversationId && !hotState.conversationId) void chat.select(conversationId);
        return Boolean(conversationId);
      },
      () => false,
    );
    resumed.current = { hot, conversation };
  }, [chat.select, chat.setDraft, openExplainer]);

  // A normal cold launch reopens the last chat and lesson. Anything the learner opened first wins,
  // and nothing is written until the old place has been read.
  const profileId = props.profiles?.activeProfileId;
  const [sessionProfile, setSessionProfile] = useState<string | null>(null);
  const chatIdRef = useRef(chat.activeId);
  chatIdRef.current = chat.activeId;
  const draftRef = useRef(chat.draft);
  draftRef.current = chat.draft;
  /** Switching chats drops attachments, so a message being written stays where it is. */
  const composingRef = useRef(false);
  composingRef.current = chat.draft !== '' || chat.attachments.length > 0;
  useEffect(() => {
    if (!profileId) return;
    let stale = false;
    const saved = readLastSession(profileId);
    const restore = async () => {
      const boot = resumed.current;
      if (!boot || (await boot.hot).had) return;
      const relaunched = await boot.conversation;
      if (saved.conversationId && !relaunched) {
        const list = await call<{ id: string }[]>('list_conversations').catch(() => []);
        if (!stale && !chatIdRef.current && !composingRef.current && list?.some((c) => c.id === saved.conversationId)) {
          void chat.select(saved.conversationId);
        }
      }
      if (saved.explainerId) {
        const found = await call('get_explainer', { idOrSlug: saved.explainerId }).then(Boolean, () => false);
        if (!stale && found && !serviceLaunchedRef.current && !targetRef.current && !sourceRef.current && modeRef.current === 'studio') openExplainer(saved.explainerId);
      }
      if (!stale && saved.draft && !draftRef.current) chat.setDraft(saved.draft);
    };
    void restore().then(() => !stale && setSessionProfile(profileId));
    return () => {
      stale = true;
    };
  }, [profileId, chat.select, chat.setDraft, openExplainer]);

  useEffect(() => {
    if (!sessionProfile) return;
    const session: LastSession = {
      conversationId: chat.activeId,
      explainerId: target?.idOrSlug ?? null,
      draft: chat.draft,
    };
    writePref(`session:${sessionProfile}`, JSON.stringify(session));
  }, [sessionProfile, chat.activeId, target?.idOrSlug, chat.draft]);

  const newChat = useCallback(() => {
    setMode('studio');
    modeRef.current = 'studio';
    setFocus(false);
    void chat.select(null);
  }, [chat.select]);

  handlers.current.menu = (action, explainerId) => {
    if (action === 'kiosk_toggle') toggleKiosk();
    else if (action === 'dock_review') startReview({});
    else if (action === 'dock_continue' && explainerId) openExplainer(explainerId);
    else if (action === 'new_chat') newChat();
    else if (action === 'search_library') setSearching((open) => !open);
    else if (action === 'toggle_sidebar') setRailCollapsed((c) => !c);
    else if (action === 'refresh_view') refreshView();
  };

  const showView = useCallback(
    (nextMode: Mode) => {
      setFocus(false);
      setFromGraph(false);
      if (nextMode === 'review') {
        startReview({});
        setFilter({ view: 'due' });
      } else if (nextMode === 'graph') {
        setMode('graph');
        modeRef.current = 'graph';
        setFilter((prev) => ({ view: 'graph', subjectId: prev.subjectId }));
      } else {
        setMode('studio');
        modeRef.current = 'studio';
      }
    },
    [startReview],
  );

  const control = useControl({
    mode: mode === 'code' ? 'studio' : mode,
    setMode: showView,
    target,
    source,
    locked,
    openExplainer,
    autoOpenExplainer,
    openChat: (id, explainerId, lessonToo) => openChat(id, explainerId, lessonToo),
    openSource,
    conversationId: chat.activeId,
    conversationTitle: chat.conversations.find((c) => c.id === chat.activeId)?.title ?? null,
    explainer,
    busy: isStreaming,
  });

  /** Shortcuts typed inside a lesson's frame arrive here; the window's own keys are handled below. */
  const shortcutRef = useRef<(shortcut: Shortcut) => void>(() => {});

  // While locked there is no inspector and no context menu to escape through.
  useEffect(() => {
    if (!locked) return;
    const block = (event: Event) => event.preventDefault();
    const blockKey = (event: KeyboardEvent) => inspectorKey(event) && event.preventDefault();
    document.addEventListener('contextmenu', block);
    document.addEventListener('keydown', blockKey, true);
    return () => {
      document.removeEventListener('contextmenu', block);
      document.removeEventListener('keydown', blockKey, true);
    };
  }, [locked]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const command = event.metaKey || event.ctrlKey;
      const key = event.key.toLowerCase();
      if (command && event.shiftKey && key === 'l') {
        event.preventDefault();
        toggleKiosk();
      } else if (command && !event.altKey && !event.shiftKey && key === 'r') {
        event.preventDefault();
        refreshView();
      } else if (command && event.shiftKey && key === 'f') {
        event.preventDefault();
        shortcutRef.current('focus');
      } else if (command && key === 'k') {
        event.preventDefault();
        setSearching((open) => !open);
      } else if (command && key === 'n') {
        event.preventDefault();
        newChat();
      } else if (command && key === '\\') {
        event.preventDefault();
        setRailCollapsed((c) => !c);
      } else if (command && !event.altKey && (key === '[' || key === ']' || key === 'tab')) {
        event.preventDefault();
        shortcutRef.current(key === '[' || (key === 'tab' && event.shiftKey) ? 'trailBack' : 'trailNext');
      } else if (event.key === '/' && !command && !typing(event.target) && !document.querySelector('dialog[open]')) {
        event.preventDefault();
        setSearching(true);
      } else if (event.key === 'Escape' && !event.defaultPrevented && !document.querySelector('dialog[open]')) {
        setFocus(false);
      }
    };
    // A file dropped outside the chat must not navigate the window away.
    const swallow = (event: DragEvent) => event.preventDefault();
    document.addEventListener('keydown', onKey);
    window.addEventListener('dragover', swallow);
    window.addEventListener('drop', swallow);
    return () => {
      document.removeEventListener('keydown', onKey);
      window.removeEventListener('dragover', swallow);
      window.removeEventListener('drop', swallow);
    };
  }, [newChat, refreshView, toggleKiosk]);

  const sideLeft = sideScope ? reviewLeft(sideSession) : 0;
  const sideLeftRef = useRef(sideLeft);
  sideLeftRef.current = sideLeft;

  const applyFilter = useCallback(
    (next: LibraryFilter, forceLibrary = false) => {
      setFocus(false);
      setFromGraph(false);
      if (next.view === 'due') {
        reviewReturn.current = 'studio';
        if (!sideLeftRef.current) setSideScope(null);
        setReviewScope((scope) => scope ?? {});
        setMode('review');
        modeRef.current = 'review';
      } else if (next.view === 'graph') {
        const wasGraph = modeRef.current === 'graph';
        setMode('graph');
        modeRef.current = 'graph';
        setFilter((prev) => {
          if (next.subjectId !== undefined) return next;
          // Entering the graph from a subject shelf keeps that subject focused; clicking Graph again shows all subjects.
          if (!wasGraph && prev.subjectId) return { view: 'graph', subjectId: prev.subjectId };
          return { view: 'graph' };
        });
        return;
      } else if (!forceLibrary && modeRef.current === 'graph' && next.view === 'all' && next.subjectId) {
        // A subject picked in the rail narrows the map instead of leaving it.
        setFilter({ ...next, view: 'graph' });
        return;
      } else {
        setMode('studio');
        modeRef.current = 'studio';
        chat.dismissLiveStage?.();
        closeExplainer();
        if (activeTurnRef.current || activeBuildRef.current) dismissCrafting();
      }
      setFilter(next);
    },
    [chat.dismissLiveStage, closeExplainer, dismissCrafting],
  );

  const jumpToImportedDeck = useCallback(
    (detail: ExplainerDetail) => {
      reloadLibraryNow();
      if (detail.dueCards > 0) {
        startReview({ explainerId: detail.id });
      } else {
        applyFilter({
          view: 'flashcards',
          subjectId: detail.subjectId ?? undefined,
          topicId: detail.topicId ?? undefined,
        });
      }
    },
    [applyFilter, reloadLibraryNow, startReview],
  );

  /**
   * Opens a past chat on the lesson it was about, so the composer's "Asking about" line is the
   * truth and the next message does not quietly re-point the chat. A lesson that is gone is skipped.
   */
  const openChat = (conversationId: string, explainerId?: string | null, lessonToo = true) => {
    setMode('studio');
    modeRef.current = 'studio';
    setFocus(false);
    setFromGraph(false);
    void chat.select(conversationId);
    const lesson = explainerId ?? chat.conversations.find((c) => c.id === conversationId)?.activeExplainerId;
    if (lesson && lessonToo) call('get_explainer', { idOrSlug: lesson }).then(() => openExplainer(lesson), () => {});
  };

  const pick = (hit: SearchHit) => {
    setSearching(false);
    setFromGraph(false);
    const route = routeHit(hit);
    if (route?.to === 'source') {
      if (route.conversationId) openChat(route.conversationId, null, false);
      return openSource(route.attachmentId);
    }
    if (route?.to === 'chat') return openChat(route.conversationId, route.explainerId);
    if (route) return openExplainer(route.id);
    notify(t('app.fileGone'));
  };

  const askFromSearch = (query: string) => {
    setSearching(false);
    setMode('studio');
    modeRef.current = 'studio';
    setFocus(false);
    sendOrPrefill(`${t('app.teachMe')}${query}`);
  };

  const askAboutCard = (card: Flashcard, customPrompt?: string) => {
    sendOrPrefill(customPrompt ?? t('review.askPrompt', { front: card.front }), {
      activeExplainerId: card.explainerId,
    });
  };

  const askAboutNode = (node: { id: string; title: string }) => {
    sendOrPrefill(t('graph.askPrompt', { title: node.title }), { activeExplainerId: node.id });
  };

  const askTutor = (prompt: string, source: ExplainerDetail) => {
    setFocus(false);
    // Anything short of a click inside the explainer leaves the prompt waiting in the composer.
    const clicked = askedByClick(navigator.userActivation?.isActive, performance.now() - ownInput.current);
    const busy = turnActive(chat.turn);
    if (clicked && !busy && aiUp) {
      void chat.send(prompt, { activeExplainerId: source.id });
    } else {
      chat.prefill(prompt);
    }
  };

  // A continuation that found the learner mid-turn or mid-sentence gets one more try.
  const pendingContinueRef = useRef<{ conversationId: string; sent: number } | null>(null);
  const sentCount = chat.messages.filter((m) => m.role === 'user').length;
  const sentCountRef = useRef(sentCount);
  sentCountRef.current = sentCount;

  const continueArc = useCallback(
    (conversationId: string) => {
      const busy = activeTurnRef.current;
      const stageOpen =
        modeRef.current === 'studio' &&
        !sourceRef.current &&
        !castStageOpenRef.current &&
        (targetRef.current !== null || showLivingSheetRef.current);
      if (!aiUp || chatIdRef.current !== conversationId || !stageOpen) {
        return;
      }
      if (busy || draftRef.current.trim() !== '') {
        pendingContinueRef.current = { conversationId, sent: sentCountRef.current };
        return;
      }
      const openArtifactId = explainerRef.current?.id ?? targetRef.current?.idOrSlug ?? null;
      void chat.continueArc?.(conversationId, openArtifactId);
    },
    [chat.continueArc, aiUp],
  );
  const continueArcRef = useRef(continueArc);
  continueArcRef.current = continueArc;

  useEffect(() => {
    const pending = pendingContinueRef.current;
    if (!pending) return;
    // Switching chats or sending something else replaces it.
    if (pending.conversationId !== chat.activeId || pending.sent !== sentCount) {
      pendingContinueRef.current = null;
      return;
    }
    if (isStreaming || chat.draft.trim() !== '') return;
    pendingContinueRef.current = null;
    continueArcRef.current(pending.conversationId);
  }, [chat.activeId, chat.draft, isStreaming, sentCount]);

  const submitBoardEvidence = useCallback((summary: string, explainerId?: string) => {
    const cid = chatIdRef.current;
    if (!cid) return;
    setAfterBet((prev) => ({ conversationId: cid, revealed: false, next: prev?.conversationId === cid ? prev.next : undefined }));
    void call<{ arc?: { conversationId?: string; continue?: boolean; open?: string | null } }>('arc_evidence', {
      conversationId: cid,
      summary,
      ...(explainerId ? { explainerId } : {}),
    })
      .then((res) => {
        const open = res?.arc?.open;
        if (open) {
          // Already made: offered after the last sentence, with no model call.
          return call<ExplainerDetail>('get_explainer', { idOrSlug: open }).then((made) => {
            const next = { id: made.id, slug: made.slug, version: made.currentVersion, title: made.title, kind: made.kind, fromTurn: false };
            setAfterBet((prev) => (prev?.conversationId === cid ? { ...prev, next } : prev));
          });
        }
        if (res?.arc?.continue && res.arc.conversationId) {
          continueArcRef.current(res.arc.conversationId);
        }
      })
      .catch(() => {});
  }, []);

  const askAboutSource = (prompt: string, sourcePage: SourcePage, ink?: string) => {
    setFocus(false);
    const busy = turnActive(chat.turn);
    const engineReady = cliActive ? !offlineMode : canAnswer(status);
    // Waiting in the composer, the next send still carries the page (and ink) on the Stage.
    if (!busy && engineReady) {
      setPendingSourceInk(sourcePage.attachmentId, sourcePage.page, undefined);
      void chat.send(prompt, { sourcePage, ink });
    } else {
      setPendingSourceInk(sourcePage.attachmentId, sourcePage.page, ink);
      chat.prefill(prompt);
    }
  };

  const shareApp = () => {
    notify(t('app.preparingAirdrop'));
    call('share_app_via_airdrop').catch((reason) => notify(errorText(reason), 'bad'));
  };

  const stopCastSession = useCallback(async (): Promise<void> => {
    const next = await stopCast();
    applyCastStatus(next ?? null);
  }, [applyCastStatus]);

  const handleCastStop = useCallback(async (): Promise<void> => {
    try {
      await stopCastSession();
    } catch (reason) {
      notify(errorText(reason), 'bad');
      throw reason;
    }
  }, [stopCastSession]);

  const toggleCast = useCallback(() => {
    if (cast?.running) {
      openCastStage();
    } else {
      startCast().then(
        (next) => {
          applyCastStatus(next);
          openCastStage();
        },
        (reason) => notify(errorText(reason), 'bad'),
      );
    }
  }, [applyCastStatus, cast?.running, openCastStage]);

  const updateCastSight = useCallback((enabled: boolean, intervalSecs?: number) => {
    setCastSight(enabled, intervalSecs).then(
      (next) => applyCastStatus(next),
      (reason) => notify(errorText(reason), 'bad'),
    );
  }, [applyCastStatus]);

  const sendOrPrefill = useCallback(
    (prompt: string, options?: { castDeckMode?: boolean; activeExplainerId?: string; diagnostic?: string }) => {
      const busy = turnActive(chat.turn);
      if (!busy && aiUp) {
        void chat.send(prompt, options);
      } else {
        chat.prefill(prompt);
      }
    },
    [chat, aiUp],
  );

  const changeAllowAirdrop = (allow: boolean) => {
    setAllowAirdrop(allow);
    call('update_settings', { kioskAllowAirdrop: allow }).catch((reason) => {
      setAllowAirdrop(!allow);
      notify(errorText(reason), 'bad');
    });
  };

  const readyRef = useRef(aiUp);
  readyRef.current = status !== null && aiUp;
  const handledServicesRef = useRef(new Set<string>());
  const handlingServicesRef = useRef(new Set<string>());
  const serviceLaunchedRef = useRef(false);
  const handleAirDropRef = useRef<(arrival: AirDropArrival, readyOverride?: boolean) => void>(() => {});
  const arrived = useRef(new Set<string>());
  // With no tutor running there is nothing to send a new file to: it opens to be worked on.
  handleAirDropRef.current = (arrival: AirDropArrival, readyOverride?: boolean) => {
    if (!arrival.serviceAction) {
      setArrivals((all) => (all.some((a) => a.id === arrival.id) ? all : [...all, arrival]));
      return;
    }
    if (handledServicesRef.current.has(arrival.id) || handlingServicesRef.current.has(arrival.id)) {
      return;
    }
    handlingServicesRef.current.add(arrival.id);
    serviceLaunchedRef.current = true;
    void (async () => {
      try {
        if (
          typeof arrival.originalChars === 'number' &&
          typeof arrival.keptChars === 'number' &&
          arrival.originalChars > arrival.keptChars
        ) {
          notify(
            t('airdrop.truncated', {
              kept: arrival.keptChars.toLocaleString(),
              total: arrival.originalChars.toLocaleString(),
            }),
            'note',
          );
        }
        const record = await chat.ingestAirDrop(arrival.path);
        handledServicesRef.current.add(arrival.id);
        reloadLibraryNow();
        if (arrival.serviceAction === 'flashcards') {
          arrived.current.add(record.id);
          const drafted = await call<{ explainerId: string; cardCount: number } | null>(
            'draft_flashcards_from_attachment',
            { attachmentId: record.id },
          );
          reloadLibraryNow();
          setMode('studio');
          setFocus(false);
          chat.appendAttachment?.(record);
          if (drafted?.explainerId) {
            openExplainer(drafted.explainerId);
          } else {
            openSource(record.id);
          }
        } else {
          setMode('studio');
          setFocus(false);
          const prompt = arrival.sourceApp
            ? t('service.askFromAppPrompt', { app: arrival.sourceApp })
            : t('service.askPrompt');
          const canSendNow = readyOverride ?? readyRef.current;
          if (!activeTurnRef.current && canSendNow) {
            void chat.send(prompt, { attach: [record], serviceGuided: true });
          } else {
            arrived.current.add(record.id);
            chat.appendAttachment?.(record);
            chat.prefill(prompt);
            openSource(record.id);
          }
        }
      } catch (reason) {
        notify(errorText(reason), 'bad');
      } finally {
        handlingServicesRef.current.delete(arrival.id);
      }
    })();
  };

  useEffect(() => {
    const fresh = chat.attachments.flatMap((a) => (a.record && !arrived.current.has(a.record.id) ? [a.record.id] : []));
    for (const id of fresh) arrived.current.add(id);
    if (fresh[0] && status !== null && !aiUp) openSource(fresh[0]);
  }, [chat.attachments]);
  handlers.current.phoneDrop = (ev) => {
    const sameChat = !ev.conversationId || ev.conversationId === chat.activeId;
    if (!sameChat) return;
    const busy = turnActive(chat.turn);
    if (!busy && aiUp && chat.draft.trim() === '') {
      setPhoneDropCloseSeq((n) => n + 1);
      setMode('studio');
      setFocus(false);
      void chat.send('', {
        conversationId: ev.conversationId ?? undefined,
        attach: [ev.attachment],
      });
    } else {
      chat.appendAttachment?.(ev.attachment);
    }
  };
  // `explainer` is whatever loaded last. While another one loads, or when it fails to open, the
  // chat must not keep pointing the tutor at the previous one.
  const onStage =
    mode === 'studio' && !source && target && explainer && (explainer.id === target.idOrSlug || explainer.slug === target.idOrSlug) ? explainer : null;

  useEffect(() => {
    if (onStage) trail.markSeen(onStage.id);
  }, [onStage?.id, trail.markSeen]);

  // A detour to the chat that made the open lesson. `at` is that chat: leaving it ends the detour.
  const [returnChat, setReturnChat] = useState<{ id: string | null; title: string; at: string } | null>(null);
  const [jumpTo, setJumpTo] = useState<{ conversationId: string; messageId: string } | null>(null);
  useEffect(() => {
    if (returnChat && chat.activeId !== returnChat.at) setReturnChat(null);
    if (jumpTo && chat.activeId !== jumpTo.conversationId) setJumpTo(null);
  }, [chat.activeId]);

  const openOriginalChat = (origin: ArtifactOriginChat) => {
    const from = chat.activeId;
    const title = chat.conversations.find((c) => c.id === from)?.title ?? t('nav.newChat');
    void call('list_messages', { conversationId: origin.conversationId }).then(
      () => {
        setFocus(false);
        setReturnChat({ id: from, title, at: origin.conversationId });
        setJumpTo(origin.messageId ? { conversationId: origin.conversationId, messageId: origin.messageId } : null);
        void chat.select(origin.conversationId);
      },
      () => notify(t('stage.originGone'), 'bad'),
    );
  };

  const openFromTrail = (id: string) => {
    openExplainer(id);
    if (chat.activeId) void Promise.resolve(call('trail_visit', { conversationId: chat.activeId, explainerId: id })).catch(() => {});
  };

  const trailCurrentId = onStage?.id ?? null;
  const trailVisible = mode === 'studio' && trail.items.some((item) => item.explainerId !== trailCurrentId);

  shortcutRef.current = (shortcut) => {
    if (shortcut === 'search') setSearching((open) => !open);
    else if (shortcut === 'newChat') newChat();
    else if (shortcut === 'sidebar') setRailCollapsed((c) => !c);
    else if (shortcut === 'focus') setFocus((f) => !f);
    else if (shortcut === 'trailBack' || shortcut === 'trailNext') {
      const id = trail.step(onStage?.id ?? null, shortcut === 'trailBack' ? -1 : 1);
      if (id) openFromTrail(id);
    } else if (!document.querySelector('dialog[open]')) setFocus(false);
  };

  const hasLiveSheetOps = (chat.liveStageOps?.length ?? 0) > 0;
  const adaptedSheet = useMemo(
    () => adaptLiveStageOps(chat.liveStageOps ?? [], { title: onStage?.title ?? t('sheet.name') }),
    [chat.liveStageOps, onStage?.title],
  );
  const pinnedArtifacts = useMemo(() => buildPinnedExplainerArtifact(onStage, target), [onStage, target]);
  const showLivingSheet = hasLiveSheetOps && (!target || !viewingLegacyOverLive);
  const openId = target ? (explainer?.id ?? target.idOrSlug) : null;
  const nextStep =
    afterBet?.revealed && afterBet.next && afterBet.conversationId === chat.activeId && afterBet.next.id !== openId
      ? afterBet.next
      : null;
  const shownArrivals = nextStep
    ? [{ ...nextStep, next: true }, ...paneArrivals.filter((a) => a.id !== nextStep.id)]
    : paneArrivals;

  const openKcMap = useCallback(() => {
    setFocus(false);
    setMode('graph');
    modeRef.current = 'graph';
    setFilter((f) => ({ view: 'graph', subjectId: f.subjectId }));
  }, []);

  const startTeachBackOnCurrent = useCallback(() => {
    setFocus(false);
    setMode('studio');
    modeRef.current = 'studio';
    const currentTitle = hasLiveSheetOps ? adaptedSheet.title : onStage?.title;
    chat.prefill(currentTitle ? t('teachBack.stagePrompt', { title: currentTitle }) : t('app.teachMe'));
  }, [adaptedSheet.title, chat.prefill, hasLiveSheetOps, onStage?.title]);

  const handleExportSheetMp4 = useCallback(() => {
    const sheetId = hasLiveSheetOps ? adaptedSheet.sheetId : (onStage?.id ?? target?.idOrSlug ?? 'living-sheet');
    const title = hasLiveSheetOps ? adaptedSheet.title : (onStage?.title ?? t('sheet.name'));
    void exportSheetMp4<{ path?: string; filename?: string }>({
      sheetId,
      title,
      branchId: activeSheetBranchRef.current,
      durationMs: adaptedSheet.durationMs,
      maxBeat: adaptedSheet.maxBeat,
      liveOps: adaptedSheet.liveOps,
      fields: adaptedSheet.fields,
    }).then(
      (res) => {
        const label = res?.filename || res?.path || `${sheetId}.mp4`;
        notify(t('stage.exported', { file: label }));
      },
      (reason) => notify(errorText(reason), 'bad'),
    );
  }, [adaptedSheet, hasLiveSheetOps, onStage?.id, onStage?.title, target?.idOrSlug]);

  const viewingCastStage = mode === 'studio' && target === null && source === null && !hasLiveSheetOps && castStageOpen && cast?.running === true;
  const focused = focus && mode === 'studio' && (target !== null || source !== null || viewingCastStage || hasLiveSheetOps);
  const work = deriveWork({
    turn: chat.turn ?? null,
    chatHidden: focused,
    since: turnStartedAt.current,
    build: activeBuild,
    buildSince,
  });
  const stageFree = mode === 'studio' && !source && !viewingCastStage;
  const covers = activeBuild ? coversRef.current.get(activeBuild.id) : undefined;
  const showBuild =
    stageFree &&
    activeBuild !== null &&
    (watchedBuild === activeBuild.id ||
      (activeBuild.id !== dismissedBuild && !showLivingSheet && (target ? covers === target.idOrSlug : covers !== KEEP_STAGE)));
  const draft = chat.turn?.draft;
  const showDraft = stageFree && Boolean(work && draft) && !craftingDismissed && !target && !showLivingSheet;
  const leaveCanvas = () => {
    dismissCrafting();
    setFocus(false);
  };
  const crafting: CraftingCanvasProps | null =
    showBuild && activeBuild
      ? {
          kind: activeBuild.kind,
          title: activeBuild.title,
          step: craftStep(activeBuild),
          outline: activeBuild.outline,
          items: activeBuild.items,
          itemsKey: itemsKeyOf(activeBuild.kind),
          since: buildSince,
          stay: showLivingSheet
            ? { title: adaptedSheet.title, run: leaveCanvas }
            : target
              ? { title: onStage?.title ?? target.idOrSlug, run: leaveCanvas }
              : undefined,
          onCancel: activeBuild.state === 'saving' ? undefined : () => lessonBuilds.cancel(activeBuild.id),
          onBrowseLibrary: target || showLivingSheet ? () => applyFilter({ view: 'all' }) : leaveCanvas,
        }
      : showDraft && draft && work
        ? {
            kind: draft.kind ?? 'lesson',
            title: draft.title ?? '',
            step: 2,
            outline: draft.outline,
            items: draft.items,
            itemsKey: work.itemsKey,
            since: work.since,
            onBrowseLibrary: leaveCanvas,
          }
        : null;
  showLivingSheetRef.current = showLivingSheet;
  viewingCastStageRef.current = viewingCastStage;
  draftViewRef.current = crafting !== null;

  useEffect(() => {
    if (viewingCastStage && unreadCoachNotes > 0) {
      setUnreadCoachNotes(0);
    }
  }, [viewingCastStage, unreadCoachNotes]);

  // With a lesson on the Stage and a live share, the pill opens the share beside it.
  const sharePill = mode === 'studio' && target !== null && source === null && Boolean(cast?.study);
  const studyFollowers = cast?.study?.followers ?? 0;
  const studyLost = cast?.study?.pulse?.lost ?? 0;
  const studyMissed = cast?.study?.pulse?.missedConcepts?.length ?? 0;
  const studyHasGap = Boolean(cast?.study) && (studyLost > 0 || studyMissed > 0);
  const studyPillText =
    studyLost > 0
      ? tn('cast.presenceGap', studyLost)
      : studyFollowers > 0
        ? tn('cast.presenceFollowers', studyFollowers)
        : null;

  const resumeLeft = sideLeft || (reviewScope ? reviewLeft(reviewSession) : 0);
  const resumeReview = () => {
    if (!sideLeft) setSideScope(null);
    setFocus(false);
    setMode('review');
    modeRef.current = 'review';
  };
  const reviewing = sideScope ?? reviewScope;
  const reviewSubject = reviewing?.subjectSlug
    ? subjects.find((s) => s.slug === reviewing.subjectSlug)
    : reviewing?.topicId
      ? subjects.find((s) => s.topics.some((t) => t.id === reviewing.topicId))
      : undefined;
  const reviewTopic = reviewing?.topicId
    ? subjects.flatMap((s) => s.topics).find((t) => t.id === reviewing.topicId)
    : undefined;
  const reviewLessonTitle =
    reviewing?.explainerId && explainer?.id === reviewing.explainerId ? explainer.title : undefined;
  const endReview = () => {
    if (sideScope) setSideScope(null);
    else setReviewScope(null);
    setMode(reviewReturn.current);
    modeRef.current = reviewReturn.current;
    // Back where the learner was: only the review pseudo-views have nowhere to land.
    if (reviewReturn.current !== 'graph') {
      setFilter((f) => (f.view === 'due' || f.view === 'graph' ? { view: 'all' } : f));
    }
    reloadLibraryNow();
  };
  /** A card scheduled in one review is no longer due in the paused one. */
  const rated = (cardId?: string) => {
    const other = sideScope ? reviewSession : sideSession;
    if (cardId) other.setQueue((q) => q && q.filter((c) => c.id !== cardId));
    reloadLibraryNow();
  };

  return (
    <div
      class={`app ${railCollapsed ? 'rail-collapsed' : ''} ${focused ? 'focused' : ''} ${locked ? 'kiosk' : ''}`}
      data-stage-pulse={stagePulse?.kind ?? undefined}
    >
      <header class="titlebar" data-tauri-drag-region>
        <IconButton icon="sidebar" label={t('app.toggleSidebar')} onClick={() => setRailCollapsed(!railCollapsed)} />
        <p class="titlebar-title" data-tauri-drag-region dir="auto">
          {mode === 'code' && !locked ? t('nav.code') : mode === 'review' ? t('app.review') : mode === 'graph' ? t('app.conceptGraph') : target && !source ? null : t('app.studio')}
        </p>
        {cast?.running && !viewingCastStage && (
          <button
            type="button"
            class={`cast-presence-pill ${unreadCoachNotes > 0 ? 'has-notes' : ''} ${studyHasGap ? 'has-gap' : ''}`}
            onClick={sharePill ? () => setShareOpen((open) => !open) : openCastStage}
            aria-expanded={sharePill ? shareOpen : undefined}
            title={sharePill ? t('stage.shareLive') : t('cast.openStage')}
          >
            <span class="cast-dot" />
            <span>
              {unreadCoachNotes > 0
                ? tn('cast.presenceNotes', unreadCoachNotes)
                : studyPillText ?? t('cast.presenceLive')}
            </span>
          </button>
        )}
        <ControlPresence control={control} />
        {locked && (
          <button type="button" class="kiosk-pill" onClick={toggleKiosk} title={t('app.kioskUnlockTitle')}>
            <Icon name="lock" size={12} />
            <span>{t('app.kioskLocked')}</span>
          </button>
        )}
      </header>

      <NavRail
        collapsed={railCollapsed}
        filter={filter}
        codeActive={mode === 'code' && !locked}
        onCode={
          PRODUCT.modes.includes('code') && !locked
            ? () => {
                setMode('code');
                modeRef.current = 'code';
              }
            : undefined
        }
        libraryActive={mode === 'code' ? false : mode === 'studio' ? target === null && source === null : mode === 'graph' ? filter.view === 'graph' : filter.view === 'due'}
        dueCount={stats?.dueFlashcards ?? 0}
        subjects={subjects}
        conversations={chat.conversations}
        readyChats={new Set(readyChats.keys())}
        activeConversationId={chat.activeId}
        onFilter={applyFilter}
        onSearch={() => setSearching(true)}
        onNewChat={newChat}
        onSelectChat={(id) => {
          setMode('studio');
          modeRef.current = 'studio';
          openChat(id);
        }}
        onDeleteChat={(id) => void chat.remove(id)}
        onLibraryChanged={reloadLibraryNow}
        libraryReady={libraryReady}
        onSubjectUpserted={handleSubjectUpserted}
        onTopicUpserted={handleTopicUpserted}
        footer={
          <StudioMenu
            profiles={props.profiles}
            engines={engines}
            localEngine={status}
            progress={progress}
            theme={theme}
            locked={locked}
            kioskAvailable={kiosk !== null}
            collapsed={railCollapsed}
            onEngines={setEngines}
            onLocalEngine={setStatus}
            onClearProgress={() => setProgress(null)}
            onTheme={changeTheme}
            onLanguage={changeLanguage}
            onSwitchLearner={() => setLearnersOpen(true)}
            onLearningProfile={() => setProfileOpen(true)}
            onToggleKiosk={toggleKiosk}
            cast={cast}
            onToggleCast={!locked || allowAirdrop ? toggleCast : undefined}
            onOpenCastStage={!locked || allowAirdrop ? openCastStage : undefined}
            onShare={!locked || allowAirdrop ? shareApp : undefined}
            onOpenSettings={openSetup}
          />
        }
      />

      <main class="workspace">
          {!locked && <SafeMode status={status} busy={speeding} onFullSpeed={() => void fullSpeed()} />}
          {mode === 'code' && !locked && <CodeView onGetModel={openSetup} />}
          <div class="studio" style={{ '--chat-width': `${chatWidth}px` }} inert={mode === 'code' && !locked}>
            <ChatPane
              lessonBuilds={lessonBuilds}
              predictionOnStage={showLivingSheet && mode === 'studio' && !source}
              chat={chat}
              aiReady={status === null || aiUp}
              tutorName={tutorName}
              mode={mode === 'code' ? 'studio' : mode}
              activeExplainer={
                onStage && {
                  id: onStage.id,
                  title: onStage.title,
                  hint: stewardHint(onStage.store),
                  originChatId: onStage.originChat?.conversationId,
                }
              }
              jumpToMessageId={jumpTo && jumpTo.conversationId === chat.activeId ? jumpTo.messageId : undefined}
              onJumped={() => setJumpTo(null)}
              returnTo={
                returnChat
                  ? {
                      title: returnChat.title,
                      onBack: () => {
                        setReturnChat(null);
                        void chat.select(returnChat.id);
                      },
                      onDismiss: () => setReturnChat(null),
                    }
                  : undefined
              }
              fallbackExplainerId={mode === 'review' ? (sideScope ? sideSession : reviewSession).queue?.[0]?.explainerId : undefined}
              trail={trail.entries}
              onOpenExplainer={openExplainer}
              onOpenAttachment={openSource}
              onSetupAi={locked ? undefined : openSetup}
              firstRun={
                localModels && matched && !toWake && !cliActive
                  ? {
                      models: localModels,
                      model: matched,
                      tier: chosenTier ?? tierOf(matched),
                      onTier: setChosenTier,
                      busy: provisioning,
                      progress,
                      run: () => void setUpTutor(matched),
                      onPause: () => void pauseDownload((reason) => notify(errorText(reason), 'bad'), matched.repoId),
                      onCancel: () => void cancelDownload(matched.repoId, { paused: progress?.stage === 'paused' }),
                      cancelling: cancellingDownload,
                      onTuned: readLocalModels,
                      onSkip: tour.pending && chat.messages.length === 0 ? tour.finish : undefined,
                      error: setupError,
                    }
                  : undefined
              }
              onFirstReply={
                (firstReply || tour.replaying || (tour.pending && chat.conversations.length === 0)) && !locked
                  ? (text) => {
                      setFirstReply(false);
                      tour.finish();
                      if (text) void chat.send(text);
                    }
                  : undefined
              }
              tutorArrived={firstReply}
              tourModel={lastUsed ?? matched ?? null}
              wake={
                toWake && !cliActive
                  ? { busy: provisioning || status?.loading === true, run: () => void setUpTutor(toWake) }
                  : undefined
              }
              thinking={cliActive ? cliThink?.on === true : thinking}
              onThinking={!cliActive ? changeThinking : cliThink ? () => thinkOnCli(cliThink.next) : undefined}
              agyOfflineBlocked={cliActive && offlineMode}
              castActive={cast?.running === true}
              castDevice={cast?.connectedDevice}
              libraryEmpty={stats?.totalExplainers === 0}
              dueCount={stats?.dueFlashcards}
              onReview={() => applyFilter({ view: 'due' })}
              onSyllabus={() => setSyllabusOpen(true)}
              offlineLessons={offlineLessons}
              phoneAttachAllowed={!(locked && !allowAirdrop)}
              phoneDropCloseSeq={phoneDropCloseSeq}
              voiceToggleSeq={voiceToggleSeq}
              onVoiceListeningChange={setVoiceListening}
              onImportedDeck={jumpToImportedDeck}
            />
            <div
              class="splitter"
              role="separator"
              aria-orientation="vertical"
              aria-label={t('app.resizeChat')}
              aria-valuemin={CHAT_MIN}
              aria-valuemax={CHAT_MAX}
              aria-valuenow={chatWidth}
              tabIndex={0}
              onKeyDown={(e) => {
                if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return;
                e.preventDefault();
                // The arrow moves the divider: toward the chat's own edge shrinks it.
                const shrink = rtl ? 'ArrowRight' : 'ArrowLeft';
                setChatWidth((w) => clampChat(w + (e.key === shrink ? -24 : 24)));
              }}
              onPointerDown={(e) => e.currentTarget.setPointerCapture(e.pointerId)}
              onPointerMove={(e) => {
                const el = e.currentTarget;
                if (!el.hasPointerCapture(e.pointerId)) return;
                // The chat sits at the inline start: the left edge, or the right one in RTL.
                const rect = el.parentElement!.getBoundingClientRect();
                setChatWidth(clampChat(rtl ? rect.right - e.clientX : e.clientX - rect.left));
              }}
            />
            <div class="stage-col">
              <div class={trailVisible ? 'stage-bar' : 'stage-bar-absent'}>
                {trailVisible && (
                  <TrailBar
                    items={trail.items}
                    currentId={trailCurrentId}
                    rtl={rtl}
                    onOpen={openFromTrail}
                  />
                )}
                <PaneLine
                  inline={trailVisible}
                  arrivals={shownArrivals}
                  openId={openId}
                  said={paneSaid.text}
                  saidSeq={paneSaid.seq}
                  work={work}
                  hideWork={crafting !== null}
                  onWatch={stageFree && activeBuild ? () => {
                    setDismissedBuild(null);
                    setWatchedBuild(activeBuild.id);
                  } : undefined}
                  onOpen={(a) => {
                    if (a.next) setAfterBet(null);
                    openArrival(a);
                  }}
                  onDismiss={(a) => {
                    if (a.next) setAfterBet(null);
                    setPaneArrivals((prev) => prev.filter((item) => item.id !== a.id));
                  }}
                />
              </div>
              <div class="stage-view">
              <div class="stage-under" inert={crafting !== null}>
              {mode === 'review' ? (
              <ReviewDeck
                key={sideScope ? 'side' : 'main'}
                {...(reviewing ?? {})}
                session={sideScope ? sideSession : reviewSession}
                tutorName={tutorName}
                subjectName={reviewSubject?.name}
                topicName={reviewTopic?.name}
                explainerTitle={reviewLessonTitle}
                revision={revision}
                lastMastery={lastMastery}
                onExit={endReview}
                onOpenExplainer={openExplainer}
                onAskTutor={askAboutCard}
                onStartLesson={
                  (cliActive ? !offlineMode : canAnswer(status))
                    ? (prompt) => {
                        endReview();
                        sendOrPrefill(prompt);
                      }
                    : undefined
                }
                onRated={rated}
              />
            ) : mode === 'graph' ? (
              <ConceptGraph
                revision={revision}
                subjectId={filter.view === 'graph' ? filter.subjectId : undefined}
                subjectName={filter.view === 'graph' && filter.subjectId ? subjects.find((s) => s.id === filter.subjectId)?.name : undefined}
                onClearSubject={filter.view === 'graph' && filter.subjectId ? () => setFilter({ view: 'graph' }) : undefined}
                onOpenLibrary={() => applyFilter({ view: 'all', subjectId: filter.view === 'graph' ? filter.subjectId : undefined }, true)}
                onOpen={(id) => {
                  setFromGraph(true);
                  openExplainer(id);
                }}
                onReview={(explainerId, trap) => startReview({ explainerId, trap })}
                memory={graphMemory}
                onAskTutor={askAboutNode}
                onStudyUnit={(prompt) => sendOrPrefill(prompt)}
              onStartLesson={() => {
                const subject = filter.view === 'graph' ? subjects.find((s) => s.id === filter.subjectId) : undefined;
                chat.prefill(subject ? t('app.teachSubject', { subject: subject.name }) : t('app.teachMe'));
              }}
                tutorName={tutorName}
              />
            ) : source ? (
              <SourceWorkbench
                key={source.attachmentId}
                attachmentId={source.attachmentId}
                initialPage={source.page}
                profileId={profileId ?? undefined}
                libraryRevision={revision}
                tutorName={tutorName}
                focus={focused}
                onToggleFocus={() => setFocus((f) => !f)}
                onAsk={askAboutSource}
                onOpenExplainer={openExplainer}
                onClose={closeExplainer}
                onReturn={target ? () => setSource(null) : undefined}
              />
            ) : showLivingSheet && adaptedSheet.fields.length === 0 ? (
              <LiveStageView
                deltas={chat.liveStageOps!}
                sourceKey={chat.liveStageSource}
                title={adaptedSheet.title}
                focus={focused}
                onToggleFocus={() => setFocus((f) => !f)}
                onClose={() => {
                  setFocus(false);
                  chat.dismissLiveStage?.();
                }}
                onBetCommit={(ctx) => {
                  chat.revealBetGate?.();
                  const board = liveBoardRef.current;
                  submitBoardEvidence(formatStageEvidence(ctx), board && board.head === chat.liveStageOps?.[0] ? board.id : undefined);
                }}
                onRevealDone={boardRevealed}
                pinned={target && onStage ? { title: onStage.title, onOpen: () => setViewingLegacyOverLive(true) } : undefined}
              />
            ) : showLivingSheet ? (
              <LivingSheet
                sheetId={adaptedSheet.sheetId}
                title={adaptedSheet.title}
                liveOps={adaptedSheet.liveOps}
                controlOps={adaptedSheet.controlOps}
                fields={adaptedSheet.fields}
                pinnedArtifacts={pinnedArtifacts}
                durationMs={adaptedSheet.durationMs}
                maxBeat={adaptedSheet.maxBeat}
                hasTimeline={adaptedSheet.hasTimeline}
                expanded={focused}
                pulseKind={stagePulse?.kind ?? null}
                onOpenKcMap={openKcMap}
                onTeachBack={startTeachBackOnCurrent}
                onForkBranch={(dag) => {
                  activeSheetBranchRef.current = dag.branchId;
                }}
                onControlChange={(ev) => {
                  if (ev.commit || ev.betReveal) {
                    chat.revealBetGate?.();
                    void call('stage_pulse', { kind: ev.betReveal ? 'snap' : 'tick' }).catch(() => {});
                    const summary = ev.betReveal
                      ? `prediction ${ev.betReveal.learnerValue}, truth ${ev.betReveal.truthValue}`
                      : 'gate passed';
                    submitBoardEvidence(summary);
                  }
                }}
                onToggleExpand={(next) => setFocus(next)}
                onClose={() => {
                  setFocus(false);
                  chat.dismissLiveStage?.();
                }}
                onOpenPinnedArtifact={target ? () => setViewingLegacyOverLive(true) : undefined}
              />
            ) : target ? (
              <ExplainerStage
                key={target.idOrSlug}
                target={target}
                theme={theme}
                skin={skin}
                subjects={subjects}
                libraryRevision={revision}
                refreshNonce={refreshNonce}
                focus={focused}
                tutorName={tutorName}
                liveStageOps={chat.liveStageOps}
                liveStageSource={chat.liveStageSource}
                onBetCommit={(ctx) => {
                  chat.revealBetGate?.();
                  submitBoardEvidence(formatStageEvidence(ctx), explainer?.kind === 'board' ? explainer.id : undefined);
                }}
                onRevealDone={boardRevealed}
                onArcStepDone={continueArc}
                onReturnToLivingSheet={hasLiveSheetOps ? () => setViewingLegacyOverLive(false) : undefined}
                onToggleFocus={() => setFocus((f) => !f)}
                onClose={closeExplainer}
                conversationId={chat.activeId}
                onOpenOriginalChat={openOriginalChat}
                onLoaded={handleExplainerLoaded}
                onFrameVersion={handleFrameVersion}
                onUse={(used) => (stageUsedRef.current = used)}
                onFilter={(subjectId, topicId) => applyFilter({ view: 'all', subjectId, topicId })}
                onLibraryChanged={reloadLibraryNow}
                onAskTutor={askTutor}
                onRepair={(prompt, source, diagnostic) => {
                  setFocus(false);
                  sendOrPrefill(prompt, {
                    activeExplainerId: source.id,
                    ...(diagnostic ? { diagnostic } : {}),
                  });
                }}
                onOpenLink={openExplainer}
                onOpenSource={openSource}
                onReview={(explainerId, trap) => startReview({ explainerId, trap })}
                resume={resumeLeft > 0 ? { left: resumeLeft, run: resumeReview } : undefined}
                onBackToGraph={
                  fromGraph
                    ? () => {
                        setFocus(false);
                        setFromGraph(false);
                        setMode('graph');
                        modeRef.current = 'graph';
                        setFilter((f) => ({ view: 'graph', subjectId: f.subjectId }));
                      }
                    : undefined
                }
                onShortcut={(shortcut) => shortcutRef.current(shortcut)}
                study={cast?.running ? cast.study : null}
                shareOpen={shareOpen}
                onShareOpen={setShareOpen}
                onShared={applyCastStatus}
              />
            ) : castStageOpen && cast?.running ? (
              <CastStage
                status={cast}
                frameTick={castFrameTick}
                tutorName={tutorName}
                focus={focused}
                onToggleFocus={() => setFocus((f) => !f)}
                onClose={closeCastStage}
                onStop={handleCastStop}
                onOpenLesson={openExplainer}
                onToggleSight={updateCastSight}
                onAskAboutScreen={(prompt?: string) => {
                  setFocus(false);
                  sendOrPrefill(prompt ?? t('cast.askPrompt'));
                }}
                onBuildDeck={() => {
                  setFocus(false);
                  sendOrPrefill(t('cast.deckPrompt'), { castDeckMode: true });
                }}
              />
            ) : crafting ? null : (
              <LibraryView
                filter={filter.view === 'due' || filter.view === 'graph' ? { view: 'all' } : filter}
                subjects={subjects}
                revision={revision}
                onFilter={applyFilter}
                onOpen={openExplainer}
                onOpenSource={openSource}
                onReview={startReview}
                onSyllabus={() => setSyllabusOpen(true)}
                onStartLesson={chat.prefill}
                onLibraryChanged={reloadLibraryNow}
                onConversationsChanged={() => void chat.refreshConversations()}
                tutorName={tutorName}
              />
              )}
              </div>
              <CraftingLayer canvas={crafting} />
              </div>
            </div>
          </div>
      </main>

      {searching && (
        <SearchPalette
          subjects={subjects}
          tutorName={tutorName}
          onClose={() => setSearching(false)}
          onPick={pick}
          onAsk={askFromSearch}
          voiceListening={voiceListening}
          onToggleVoice={() => setVoiceToggleSeq((n) => n + 1)}
          onOpenKcMap={openKcMap}
          onTeachBack={startTeachBackOnCurrent}
          onExportMp4={showLivingSheet ? handleExportSheetMp4 : undefined}
          onOpenEngines={!locked ? openSetup : undefined}
          onOpenProfile={() => setProfileOpen(true)}
          onOpenKiosk={kiosk !== null ? toggleKiosk : undefined}
        />
      )}
      {setup && !locked && (
        <LocalEngineSetupModal
          status={status}
          engines={engines}
          progress={progress}
          theme={theme}
          skin={skin}
          onTheme={changeTheme}
          onSkin={changeSkin}
          onStatus={setStatus}
          onEngines={setEngines}
          onClearProgress={() => setProgress(null)}
          onModelsChanged={modelsChanged}
          onReplay={() => {
            setSetup(false);
            // It stands in the chat beside the Stage.
            setMode('studio');
            setFocus(false);
            tour.replay();
            readLocalModels();
            void chat.select(null);
          }}
          onClose={() => setSetup(false)}
        />
      )}
      {syllabusOpen && <SyllabusModal onClose={() => setSyllabusOpen(false)} onLibraryChanged={reloadLibraryNow} />}
      {learnersOpen && props.profiles && (
        <ProfileSwitcher
          state={props.profiles}
          locked={locked}
          onChange={props.onProfiles}
          onClose={() => setLearnersOpen(false)}
        />
      )}
      {profileOpen && (
        <LearnerProfileModal
          tutorName={tutorName}
          onClose={() => setProfileOpen(false)}
          onSaved={(stored) => {
            profileRef.current = stored;
            const chosen = matchLocale(stored.language);
            if (chosen) setLocale(chosen);
          }}
        />
      )}
      {kioskDialog && kiosk && (
        <KioskModal
          mode={kioskDialog}
          status={kiosk}
          allowAirdrop={allowAirdrop}
          onAllowAirdrop={changeAllowAirdrop}
          onStatus={applyKiosk}
          onClose={() => setKioskDialog(null)}
        />
      )}
      <AirDropToast
        arrivals={arrivals}
        streaming={turnActive(chat.turn)}
        ingest={(arrival) => chat.ingestAirDrop(arrival.path)}
        onImportDeck={async (arrival) => {
          const detail = await call<ExplainerDetail>('import_flashcard_deck', { path: arrival.path });
          notify(t('deck.imported', { title: detail.title, cards: tn('count.card', detail.flashcards.length) }));
          jumpToImportedDeck(detail);
        }}
        study={(records) => {
          setMode('studio');
          setFocus(false);
          void chat.send('', { attach: records });
        }}
        stop={chat.stop}
        onDone={(id) => setArrivals((all) => all.filter((a) => a.id !== id))}
      />
      <Toasts />
    </div>
  );
}
