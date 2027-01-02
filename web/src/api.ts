// One transport for both hosts: Tauri IPC in the desktop app, `POST /api/cmd/<name>` plus
// SSE in the headless server. Every command takes the same flat camelCase object either way.

import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { BRAND, PRODUCT } from './brand.generated';
import { t } from './i18n';
import { getActiveControlAgent } from './lib/controlState';
import type { DeckCommandAction, DeckState } from './channel';
import type {
  AgyEffort,
  AgyStatus,
  AirDropArrival,
  AirPlayTrustPolicy,
  AppUpdateReady,
  AudioUtterance,
  CastFrameEvent,
  CastFramePayload,
  CastDiscoveryResult,
  CastPeer,
  CastSendStatus,
  CastSightState,
  CastSnapshot,
  CastSnapshotData,
  CastStatus,
  ClaudeCliStatus,
  EngineProvider,
  EnginesStatus,
  FolderTask,
  HotUpdateApplied,
  InstallProgress,
  KioskStatus,
  LessonBuild,
  LibraryChanged,
  LocalEngineStatus,
  PhoneDropAttachedEvent,
  PhoneDropSession,
  ProfileSummary,
  ReasoningEffort,
} from './types';

export const isTauri = (): boolean => typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

export class ApiError extends Error {
  code: string;
  constructor(code: string, message: string) {
    super(message);
    this.name = 'ApiError';
    this.code = code;
  }
}

function toApiError(raw: unknown, fallback: string): ApiError {
  if (raw instanceof ApiError) return raw;
  const outer = raw as { error?: unknown } | null;
  const body = (outer && typeof outer === 'object' && outer.error ? outer.error : raw) as unknown;
  if (typeof body === 'string' && body) return new ApiError('internal', body);
  const record = (body && typeof body === 'object' ? body : {}) as { code?: unknown; message?: unknown };
  return new ApiError(
    typeof record.code === 'string' ? record.code : 'internal',
    typeof record.message === 'string' ? record.message : fallback,
  );
}

export async function call<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
  if (isTauri()) {
    // The reply comes as events: none may be sent before the page listens. Nor may what a link came
    // to be asked for before then, or it could fall between the two.
    if (cmd === 'send_chat_message' || cmd === 'license_invite_pending') await Promise.all(registering);
    try {
      return await invoke<T>('didactum_invoke', { cmd, args });
    } catch (error) {
      throw toApiError(error, `${cmd} failed`);
    }
  }
  let response: Response;
  try {
    response = await fetch(`/api/cmd/${encodeURIComponent(cmd)}`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(args),
    });
  } catch {
    throw new ApiError(
      'unavailable',
      PRODUCT.modes.includes('study') ? 'The study engine is not reachable.' : 'The local engine is not reachable.',
    );
  }
  const body: unknown = await response.json().catch(() => null);
  if (!response.ok) throw toApiError(body, `${cmd} failed (${response.status})`);
  return body as T;
}

export const errorText = (error: unknown): string => {
  const message = error instanceof Error ? error.message : String(error);
  if (message === 'control_held') {
    return t('control.held', { name: getActiveControlAgent() || 'Agent' });
  }
  return message;
};

export const getAgyStatus = (): Promise<AgyStatus> => call<AgyStatus>('agy_status');

export const refreshAgyModels = (): Promise<AgyStatus> => call<AgyStatus>('agy_refresh_models');

export const getClaudeStatus = (): Promise<ClaudeCliStatus> =>
  call<ClaudeCliStatus>('claude_status');

export const getEnginesStatus = (): Promise<EnginesStatus> =>
  call<EnginesStatus>('engines_status');

export const setInferenceSelection = (selection: {
  provider: EngineProvider;
  localEngineModel?: string;
  agyModel?: string;
  agyEffort?: AgyEffort;
  claudeModel?: string;
  claudeEffort?: ReasoningEffort;
}): Promise<AgyStatus> => call<AgyStatus>('set_inference_selection', selection);

export const startPhoneDrop = (conversationId?: string | null): Promise<PhoneDropSession> =>
  call<PhoneDropSession>('phone_drop_start', conversationId ? { conversationId } : {});

export const stopPhoneDrop = (): Promise<{ ok: boolean }> =>
  call<{ ok: boolean }>('phone_drop_stop');

export const getCastStatus = (): Promise<CastStatus> => call<CastStatus>('cast_status');

export const startCast = (port?: number): Promise<CastStatus> =>
  call<CastStatus>('cast_start', port !== undefined ? { port } : {});

export const stopCast = (): Promise<CastStatus> => call<CastStatus>('cast_stop');

export const setCastSight = (enabled: boolean, captureIntervalSecs?: number): Promise<CastStatus> =>
  call<CastStatus>('cast_set_sight_enabled', {
    enabled,
    ...(captureIntervalSecs !== undefined ? { captureIntervalSecs } : {}),
  });

export const getCastLatestFrame = (): Promise<CastFramePayload | null> =>
  call<CastFramePayload | null>('cast_latest_frame');

export const listCastSnapshots = (): Promise<CastSnapshot[]> =>
  call<CastSnapshot[]>('cast_list_snapshots');

export const getCastSnapshot = (id: string): Promise<CastSnapshotData> =>
  call<CastSnapshotData>('cast_get_snapshot', { id });

export const captureCastNow = (): Promise<CastSnapshot> => call<CastSnapshot>('cast_capture_now');

export const clearCastSnapshots = (): Promise<CastStatus> => call<CastStatus>('cast_clear_snapshots');

export const prepareCastDeckContext = (maxCount?: number, instruction?: string): Promise<unknown> =>
  call('cast_prepare_deck_context', {
    ...(maxCount !== undefined ? { maxCount } : {}),
    ...(instruction ? { instruction } : {}),
  });

export const buildCastDeck = (conversationId?: string, instruction?: string): Promise<unknown> =>
  call('cast_build_deck', {
    ...(conversationId ? { conversationId } : {}),
    ...(instruction ? { instruction } : {}),
  });

export const resetCastTrustedDevices = (): Promise<CastStatus> =>
  call<CastStatus>('cast_reset_trusted_devices');

export const setCastAirPlayPolicy = (policy: AirPlayTrustPolicy): Promise<CastStatus> =>
  call<CastStatus>('cast_set_airplay_policy', { policy });

export const updateCastDeckState = (deckState: DeckState | null): Promise<{ ok: boolean }> =>
  call<{ ok: boolean }>('cast_update_deck_state', { deckState });

export const getCastSightStatus = (): Promise<CastSightState> =>
  call<CastSightState>('cast_sight_status');

export const setCastSightPaused = (paused: boolean): Promise<CastSightState> =>
  call<CastSightState>('cast_sight_pause', { paused });

export const analyzeCastSightNow = (): Promise<CastSightState> =>
  call<CastSightState>('cast_sight_analyze_now');

export const dismissCastSight = (): Promise<CastSightState> =>
  call<CastSightState>('cast_sight_dismiss');

export const clearCastSight = (): Promise<CastSightState> =>
  call<CastSightState>('cast_sight_clear');

export const recordCastTranscript = (input: {
  text: string;
  source?: string;
  isFinal?: boolean;
  startedAtMs?: number;
  endedAtMs?: number;
}): Promise<AudioUtterance> => call<AudioUtterance>('cast_sight_transcript', input);

export const getCastSpeechStatus = (): Promise<{ available: boolean }> =>
  call<{ available: boolean }>('cast_speech_status');

export const discoverCastPeers = async (): Promise<CastDiscoveryResult> => {
  const found = await call<CastDiscoveryResult | CastPeer[]>('cast_discover_peers');
  // A live-updated page can run on an older app, which answers with the bare peer list.
  return Array.isArray(found)
    ? { peers: found, airplayDisplays: [], localNetworkBlocked: false, diagnostic: null }
    : found;
};

export const getCastSendStatus = (): Promise<CastSendStatus> =>
  call<CastSendStatus>('cast_send_status');

export const startCastSend = (input: {
  url: string;
  targetName?: string;
  pin?: string;
  source?: string;
}): Promise<CastSendStatus> => call<CastSendStatus>('cast_send_start', input);

export const stopCastSend = (): Promise<CastSendStatus> =>
  call<CastSendStatus>('cast_send_stop');

export const exportSheetMp4 = <T = unknown>(args: Record<string, unknown> = {}): Promise<T> =>
  call<T>('export_sheet_mp4', args);

export const EVENTS = {
  tutor: `${BRAND.MSG_PREFIX}tutor-event`,
  install: `${BRAND.MSG_PREFIX}install-progress`,
  library: `${BRAND.MSG_PREFIX}library-changed`,
  lessonBuild: `${BRAND.MSG_PREFIX}lesson-build`,
  task: `${BRAND.MSG_PREFIX}task`,
  licenseInvite: `${BRAND.MSG_PREFIX}license-invite`,
  localEngine: `${BRAND.MSG_PREFIX}local-engine-status`,
  kioskStatus: `${BRAND.MSG_PREFIX}kiosk-status`,
  kioskUnlockRequested: `${BRAND.MSG_PREFIX}kiosk-unlock-requested`,
  menu: `${BRAND.MSG_PREFIX}menu`,
  airdropReceived: `${BRAND.MSG_PREFIX}airdrop-received`,
  airdropWarning: `${BRAND.MSG_PREFIX}airdrop-warning`,
  appUpdateReady: `${BRAND.MSG_PREFIX}app-update-ready`,
  hotUpdateApplied: `${BRAND.MSG_PREFIX}hot-update-applied`,
  profileSwitched: `${BRAND.MSG_PREFIX}profile-switched`,
  languageChanged: `${BRAND.MSG_PREFIX}language-changed`,
  castStatus: `${BRAND.MSG_PREFIX}cast-status`,
  castSendStatus: `${BRAND.MSG_PREFIX}cast-send-status`,
  castFrame: `${BRAND.MSG_PREFIX}cast-frame`,
  castSightUpdate: `${BRAND.MSG_PREFIX}cast-sight-update`,
  deckCommand: `${BRAND.MSG_PREFIX}deck-command`,
  phoneDropAttached: `${BRAND.MSG_PREFIX}phone-drop-attached`,
  stageRpcOps: `${BRAND.MSG_PREFIX}stage-rpc-ops`,
  stagePulse: `${BRAND.MSG_PREFIX}stage-pulse`,
  control: `${BRAND.MSG_PREFIX}control`,
  resync: `${BRAND.MSG_PREFIX}resync`,
} as const;

export type ControlEventPayload =
  | { kind: 'request'; id: string; label: string }
  | { kind: 'granted'; label: string }
  | { kind: 'ended'; label: string; reason: string }
  | { kind: 'pointer'; mode: 'act' | 'point'; x: number; y: number; w?: number; h?: number }
  | { kind: 'show'; id: string; level: 'tutor' | 'full'; op: Record<string, unknown> };

/** A native menu pick (`{ action: 'kiosk_toggle' }`) forwarded by the desktop shell; a Dock menu pick may name a lesson. */
export interface MenuEvent {
  action: string;
  explainerId?: string;
}

export interface EventHandlers {
  tutorEvent?: (event: unknown) => void;
  installProgress?: (progress: InstallProgress) => void;
  libraryChanged?: (change: LibraryChanged) => void;
  /** One background lesson build changed or moved on. */
  lessonBuild?: (build: LessonBuild) => void;
  /** The folder task moved on. */
  task?: (task: FolderTask) => void;
  /** An invite link was opened: joined, refused, or waiting for a yes when a licence is here already. */
  licenseInvite?: (invite: { code: string | null; error: string | null }) => void;
  localEngineStatus?: (status: LocalEngineStatus) => void;
  kioskStatus?: (status: KioskStatus) => void;
  /** ⌘Q, closing the window or the Unlock pill asked to leave Kiosk Mode. */
  kioskUnlockRequested?: () => void;
  menu?: (event: MenuEvent) => void;
  /** A study file landed in Downloads, or was opened with Didactum. */
  airdropReceived?: (arrival: AirDropArrival) => void;
  /** The AirDrop watcher cannot see Downloads (privacy permission) or similar. */
  airdropWarning?: (warning: { message: string }) => void;
  /** A newer build is verified and waiting for a restart. */
  /** The learner's language changed, from Settings or from the tutor. */
  languageChanged?: (change: { locale: string; dir: 'ltr' | 'rtl' }) => void;
  appUpdateReady?: (update: AppUpdateReady) => void;
  /** A live hot bundle was activated in-place; refresh WebView once idle. */
  hotUpdateApplied?: (update: HotUpdateApplied) => void;
  /** Another learner is active: everything learner-specific must be reloaded. */
  profileSwitched?: (event: { profile: ProfileSummary }) => void;
  /** LAN Cast receiver state changed. */
  castStatus?: (status: CastStatus) => void;
  /** LAN Cast sender state changed. */
  castSendStatus?: (status: CastSendStatus) => void;
  /** A new live frame arrived on the LAN Cast receiver. */
  castFrame?: (frame: CastFrameEvent) => void;
  /** Proactive Teacher Sight status or feedback updated. */
  castSightUpdate?: (state: CastSightState) => void;
  /** Remote presenter clicker command targeting the currently open `<didactum-deck>`. */
  deckCommand?: (cmd: { action: DeckCommandAction }) => void;
  /** A file uploaded over local Wi-Fi via "Attach → From phone" landed in the active composer. */
  phoneDropAttached?: (event: PhoneDropAttachedEvent) => void;
  /** External `stage_rpc` ops (e.g. `didactum-mcp`), delivered off the tutor-turn stream. */
  stageRpcOps?: (event: { delta: Record<string, unknown>; betGate?: boolean }) => void;
  /** Semantic tactile/visual pulse cue emitted by the host or Living Sheet. */
  stagePulse?: (event: { kind: string; intensity?: number; durationMs?: number }) => void;
  /** External agent control request, presence, pointer, and `show` events. */
  control?: (event: ControlEventPayload) => void;
  /** The stream dropped and came back, so events may have been missed. */
  reconnected?: () => void;
}

interface SharedEventBus {
  ctor: typeof EventSource;
  source: EventSource;
  refs: number;
  routes: Map<string, Set<(payload: unknown) => void>>;
  reconnects: Set<() => void>;
}

let sharedEventBus: SharedEventBus | null = null;

/** Event registrations the host has not confirmed: an event sent before then is lost. */
const registering = new Set<Promise<unknown>>();

/** Subscribes to the backend events. Returns the unsubscribe. */
export function subscribeEvents(handlers: EventHandlers): () => void {
  const routes: [string, ((payload: any) => void) | undefined][] = [
    [EVENTS.tutor, handlers.tutorEvent],
    [EVENTS.install, handlers.installProgress],
    [EVENTS.library, handlers.libraryChanged],
    [EVENTS.lessonBuild, handlers.lessonBuild],
    [EVENTS.task, handlers.task],
    [EVENTS.licenseInvite, handlers.licenseInvite],
    [EVENTS.localEngine, handlers.localEngineStatus],
    [EVENTS.kioskStatus, handlers.kioskStatus],
    [EVENTS.kioskUnlockRequested, handlers.kioskUnlockRequested && (() => handlers.kioskUnlockRequested?.())],
    [EVENTS.menu, handlers.menu],
    [EVENTS.airdropReceived, handlers.airdropReceived],
    [EVENTS.airdropWarning, handlers.airdropWarning],
    [EVENTS.appUpdateReady, handlers.appUpdateReady],
    [EVENTS.hotUpdateApplied, handlers.hotUpdateApplied],
    [EVENTS.profileSwitched, handlers.profileSwitched],
    [EVENTS.languageChanged, handlers.languageChanged],
    [EVENTS.castStatus, handlers.castStatus],
    [EVENTS.castSendStatus, handlers.castSendStatus],
    [EVENTS.castFrame, handlers.castFrame],
    [EVENTS.castSightUpdate, handlers.castSightUpdate],
    [EVENTS.deckCommand, handlers.deckCommand],
    [EVENTS.phoneDropAttached, handlers.phoneDropAttached],
    [EVENTS.stageRpcOps, handlers.stageRpcOps],
    [EVENTS.stagePulse, handlers.stagePulse],
    [EVENTS.control, handlers.control],
    [EVENTS.resync, handlers.reconnected && (() => handlers.reconnected?.())],
  ];

  if (isTauri()) {
    let closed = false;
    const unlisteners: (() => void)[] = [];
    for (const [name, handler] of routes) {
      if (!handler) continue;
      const registered = listen(name, (event) => handler(event.payload)).then(
        (unlisten) => {
          if (closed) unlisten();
          else unlisteners.push(unlisten);
        },
        (error) => console.error(`not listening for ${name}`, error),
      );
      registering.add(registered);
      void registered.finally(() => registering.delete(registered));
    }
    return () => {
      closed = true;
      for (const unlisten of unlisteners.splice(0)) unlisten();
    };
  }

  // Browser / HTTP mode shares one EventSource across subscribers so multiple
  // hooks and views never exhaust HTTP/1.1's 6-connection-per-origin socket pool.
  const SourceCtor = EventSource;
  if (!sharedEventBus || sharedEventBus.ctor !== SourceCtor) {
    sharedEventBus?.source.close();
    const bus: SharedEventBus = {
      ctor: SourceCtor,
      source: new SourceCtor('/api/events'),
      refs: 0,
      routes: new Map(),
      reconnects: new Set(),
    };
    let opened = false;
    bus.source.onopen = () => {
      if (opened) {
        for (const fn of bus.reconnects) fn();
      }
      opened = true;
    };
    sharedEventBus = bus;
  }

  const bus = sharedEventBus;
  bus.refs += 1;
  const cleanups: (() => void)[] = [];
  for (const [name, handler] of routes) {
    if (!handler) continue;
    let listeners = bus.routes.get(name);
    if (!listeners) {
      listeners = new Set();
      bus.routes.set(name, listeners);
      const bucket = listeners;
      bus.source.addEventListener(name, (event) => {
        let payload: unknown;
        try {
          payload = JSON.parse((event as MessageEvent<string>).data);
        } catch {
          return;
        }
        for (const fn of bucket) fn(payload);
      });
    }
    listeners.add(handler);
    const bucket = listeners;
    cleanups.push(() => bucket.delete(handler));
  }
  if (handlers.reconnected) {
    const onReconnect = handlers.reconnected;
    bus.reconnects.add(onReconnect);
    cleanups.push(() => bus.reconnects.delete(onReconnect));
  }

  let unsubscribed = false;
  return () => {
    if (unsubscribed) return;
    unsubscribed = true;
    for (const cleanup of cleanups) cleanup();
    bus.refs -= 1;
    if (bus.refs <= 0 && sharedEventBus === bus) {
      bus.source.close();
      sharedEventBus = null;
    }
  };
}
