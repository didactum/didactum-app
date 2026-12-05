// One transport for both hosts: Tauri IPC in the desktop app, `POST /api/cmd/<name>` plus
// SSE in the headless server. Every command takes the same flat camelCase object either way.

import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { BRAND } from './brand.generated';
import type {
  AgyEffort,
  AgyStatus,
  AirDropArrival,
  AppUpdateReady,
  ClaudeCliStatus,
  EngineProvider,
  EnginesStatus,
  InstallProgress,
  KioskStatus,
  LibraryChanged,
  OmlxStatus,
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
    try {
      return await invoke<T>(cmd, args);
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
    throw new ApiError('unavailable', 'The study engine is not reachable.');
  }
  const body: unknown = await response.json().catch(() => null);
  if (!response.ok) throw toApiError(body, `${cmd} failed (${response.status})`);
  return body as T;
}

export const errorText = (error: unknown): string =>
  error instanceof Error ? error.message : String(error);

export const getAgyStatus = (): Promise<AgyStatus> => call<AgyStatus>('agy_status');

export const refreshAgyModels = (): Promise<AgyStatus> => call<AgyStatus>('agy_refresh_models');

export const getClaudeStatus = (): Promise<ClaudeCliStatus> =>
  call<ClaudeCliStatus>('claude_status');

export const getEnginesStatus = (): Promise<EnginesStatus> =>
  call<EnginesStatus>('engines_status');

export const setInferenceSelection = (selection: {
  provider: EngineProvider;
  agyModel?: string;
  agyEffort?: AgyEffort;
  claudeModel?: string;
  claudeEffort?: ReasoningEffort;
}): Promise<AgyStatus> => call<AgyStatus>('set_inference_selection', selection);

export const EVENTS = {
  tutor: `${BRAND.MSG_PREFIX}tutor-event`,
  install: `${BRAND.MSG_PREFIX}install-progress`,
  library: `${BRAND.MSG_PREFIX}library-changed`,
  omlx: `${BRAND.MSG_PREFIX}omlx-status`,
  kioskStatus: `${BRAND.MSG_PREFIX}kiosk-status`,
  kioskUnlockRequested: `${BRAND.MSG_PREFIX}kiosk-unlock-requested`,
  menu: `${BRAND.MSG_PREFIX}menu`,
  airdropReceived: `${BRAND.MSG_PREFIX}airdrop-received`,
  airdropWarning: `${BRAND.MSG_PREFIX}airdrop-warning`,
  appUpdateReady: `${BRAND.MSG_PREFIX}app-update-ready`,
  profileSwitched: `${BRAND.MSG_PREFIX}profile-switched`,
  languageChanged: `${BRAND.MSG_PREFIX}language-changed`,
} as const;

/** A native menu pick (`{ action: 'kiosk_toggle' }`) forwarded by the desktop shell. */
export interface MenuEvent {
  action: string;
}

export interface EventHandlers {
  tutorEvent?: (event: unknown) => void;
  installProgress?: (progress: InstallProgress) => void;
  libraryChanged?: (change: LibraryChanged) => void;
  omlxStatus?: (status: OmlxStatus) => void;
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
  /** Another learner is active: everything learner-specific must be reloaded. */
  profileSwitched?: (event: { profile: ProfileSummary }) => void;
  /** The stream dropped and came back, so events may have been missed. */
  reconnected?: () => void;
}

/** Subscribes to the backend events. Returns the unsubscribe. */
export function subscribeEvents(handlers: EventHandlers): () => void {
  const routes: [string, ((payload: any) => void) | undefined][] = [
    [EVENTS.tutor, handlers.tutorEvent],
    [EVENTS.install, handlers.installProgress],
    [EVENTS.library, handlers.libraryChanged],
    [EVENTS.omlx, handlers.omlxStatus],
    [EVENTS.kioskStatus, handlers.kioskStatus],
    [EVENTS.kioskUnlockRequested, handlers.kioskUnlockRequested && (() => handlers.kioskUnlockRequested?.())],
    [EVENTS.menu, handlers.menu],
    [EVENTS.airdropReceived, handlers.airdropReceived],
    [EVENTS.airdropWarning, handlers.airdropWarning],
    [EVENTS.appUpdateReady, handlers.appUpdateReady],
    [EVENTS.profileSwitched, handlers.profileSwitched],
    [EVENTS.languageChanged, handlers.languageChanged],
  ];

  if (isTauri()) {
    let closed = false;
    const unlisteners: (() => void)[] = [];
    for (const [name, handler] of routes) {
      if (!handler) continue;
      void listen(name, (event) => handler(event.payload)).then((unlisten) => {
        if (closed) unlisten();
        else unlisteners.push(unlisten);
      });
    }
    return () => {
      closed = true;
      for (const unlisten of unlisteners.splice(0)) unlisten();
    };
  }

  const source = new EventSource('/api/events');
  for (const [name, handler] of routes) {
    if (!handler) continue;
    source.addEventListener(name, (event) => {
      let payload: unknown;
      try {
        payload = JSON.parse((event as MessageEvent<string>).data);
      } catch {
        return;
      }
      handler(payload);
    });
  }
  let opened = false;
  source.onopen = () => {
    if (opened) handlers.reconnected?.();
    opened = true;
  };
  return () => source.close();
}
