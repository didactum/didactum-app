import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { call, type ControlEventPayload, subscribeEvents } from '../api';
import type { StageTarget } from '../components/ExplainerStage';
import { t } from '../i18n';
import { setActiveControlAgent } from '../lib/controlState';
import type { Arrival } from '../lib/handover';
import { getStageFocus, stageFocusLine, useStageFocus } from '../lib/stageFocus';
import type { ExplainerDetail } from '../types';

export type ControlMode = 'studio' | 'review' | 'graph';

/** Who holds control, and the oldest request still waiting for the learner. */
export interface ControlStripStatus {
  active: string[];
  request: { id: string; label: string } | null;
}

/** The hub's own account, stamped on its consent events and on `control_view`; `api.ts` does not type it. */
type Live = ControlStripStatus & { rev: number };

const IDLE: ControlStripStatus = { active: [], request: null };

export const controlNames = (active: string[]): string => [...new Set(active)].join(', ');

/** A shell older than this hot bundle sends no `live`, and must still get Allow and Stop. */
function withoutLive(ev: ControlEventPayload, prev: ControlStripStatus): ControlStripStatus {
  if (ev.kind === 'request') return { ...prev, request: { id: ev.id, label: ev.label } };
  if (ev.kind === 'granted') return { active: [...prev.active, ev.label], request: null };
  return IDLE;
}

export interface ControlPointerMark {
  key: number;
  mode: 'act' | 'point';
  x: number;
  y: number;
  w?: number;
  h?: number;
}

export interface UseControlOptions {
  mode: ControlMode;
  setMode: (mode: ControlMode) => void;
  target: StageTarget | null;
  source: { attachmentId: string; page?: number } | null;
  locked: boolean;
  openExplainer: (idOrSlug: string, version?: number) => void;
  autoOpenExplainer: (arrival: Arrival) => void;
  openChat: (conversationId: string, explainerId?: string | null, lessonToo?: boolean) => void;
  openSource: (attachmentId: string, page?: number) => void;
  conversationId?: string | null;
  conversationTitle?: string | null;
  explainer?: ExplainerDetail | null;
  busy?: boolean;
}

export interface ControlState {
  status: ControlStripStatus;
  announcement: string;
  pointer: ControlPointerMark | null;
  allow: () => void;
  decline: () => void;
  stop: () => void;
}

export function useControl(options: UseControlOptions): ControlState {
  const [status, setStatus] = useState<ControlStripStatus>(IDLE);
  const [announcement, setAnnouncement] = useState('');
  const [pointer, setPointer] = useState<ControlPointerMark | null>(null);

  const optsRef = useRef(options);
  optsRef.current = options;
  const statusRef = useRef(status);
  const revRef = useRef(0);

  const pointerTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const pointerKeyRef = useRef(0);
  const lastAgentShowAtRef = useRef(0);
  const lastSentViewRef = useRef('');
  const stageFocus = useStageFocus();

  // Kiosk Mode always wins: nothing shows while locked.
  const show = useCallback((next: ControlStripStatus) => {
    const seen = optsRef.current.locked ? IDLE : next;
    statusRef.current = seen;
    setActiveControlAgent(controlNames(seen.active) || null);
    setStatus(seen);
  }, []);

  const applyLive = useCallback(
    (live: Live) => {
      if (live.rev < revRef.current) return;
      revRef.current = live.rev;
      show({ active: live.active, request: live.request });
    },
    [show],
  );

  const clearPointer = useCallback(() => {
    if (pointerTimerRef.current) {
      clearTimeout(pointerTimerRef.current);
      pointerTimerRef.current = null;
    }
    setPointer(null);
  }, []);

  useEffect(() => {
    if (options.locked) show(IDLE);
  }, [options.locked, show]);

  // Push view state to the control hub on change, debounced 150 ms.
  useEffect(() => {
    const liveFocus = stageFocus ?? getStageFocus();
    const focusText = liveFocus ? stageFocusLine(liveFocus).slice(0, 600) : null;
    const explainerId = options.target ? (options.explainer?.id ?? options.target.idOrSlug) : null;
    const slug = options.target ? (options.explainer?.slug ?? options.target.idOrSlug) : null;
    const title = options.target ? (options.explainer?.title ?? liveFocus?.title ?? null) : null;
    const version = options.target ? (options.target.version ?? options.explainer?.currentVersion ?? null) : null;
    const payload: Record<string, unknown> = {
      mode: options.mode,
      conversationId: options.conversationId ?? null,
      conversationTitle: options.conversationTitle ?? null,
      explainerId,
      slug,
      title,
      version,
      slide: liveFocus?.slide ?? null,
      slideCount: liveFocus?.slideCount ?? null,
      source: options.source?.attachmentId ?? null,
      busy: Boolean(options.busy),
      focus: focusText,
    };
    const serialized = JSON.stringify(payload);
    if (serialized === lastSentViewRef.current) return;
    const timer = setTimeout(() => {
      if (serialized === lastSentViewRef.current) return;
      lastSentViewRef.current = serialized;
      const body =
        Date.now() - lastAgentShowAtRef.current < 800
          ? { ...payload, by: 'agent' }
          : payload;
      // The reply also restores the strip after a reload, such as a hot update.
      void Promise.resolve(call('control_view', body))
        .then((reply) => {
          const live = (reply as { live?: Live } | null)?.live;
          if (live) applyLive(live);
        })
        .catch(() => {});
    }, 150);
    return () => clearTimeout(timer);
  }, [
    options.mode,
    options.conversationId,
    options.conversationTitle,
    options.target?.idOrSlug,
    options.target?.version,
    options.explainer?.id,
    options.explainer?.slug,
    options.explainer?.title,
    options.explainer?.currentVersion,
    options.source?.attachmentId,
    options.busy,
    stageFocus,
  ]);

  // Dismiss a `point` highlight on the learner's next real pointer or key input.
  useEffect(() => {
    if (!pointer || pointer.mode !== 'point') return;
    const dismissOnRealInput = (event: Event) => {
      if (event.isTrusted) clearPointer();
    };
    window.addEventListener('pointerdown', dismissOnRealInput, { capture: true, passive: true });
    window.addEventListener('keydown', dismissOnRealInput, { capture: true, passive: true });
    return () => {
      window.removeEventListener('pointerdown', dismissOnRealInput, { capture: true });
      window.removeEventListener('keydown', dismissOnRealInput, { capture: true });
    };
  }, [pointer, clearPointer]);

  useEffect(() => {
    const handleEvent = (ev: ControlEventPayload) => {
      if (!ev || typeof ev !== 'object') return;
      if (ev.kind === 'request' || ev.kind === 'granted' || ev.kind === 'ended') {
        const live = (ev as { live?: Live }).live;
        if (live) applyLive(live);
        else show(withoutLive(ev, statusRef.current));
        if (ev.kind !== 'ended' && optsRef.current.locked) return;
        const key =
          ev.kind === 'request' ? 'control.request' : ev.kind === 'granted' ? 'control.active' : 'control.ended';
        setAnnouncement(t(key, { name: ev.label }));
      } else if (ev.kind === 'pointer') {
        if (pointerTimerRef.current) clearTimeout(pointerTimerRef.current);
        const key = ++pointerKeyRef.current;
        const duration = ev.mode === 'point' ? 4000 : 600;
        setPointer({
          key,
          mode: ev.mode,
          x: ev.x,
          y: ev.y,
          w: ev.w,
          h: ev.h,
        });
        pointerTimerRef.current = setTimeout(() => {
          pointerTimerRef.current = null;
          setPointer((cur) => (cur?.key === key ? null : cur));
        }, duration);
      } else if (ev.kind === 'show') {
        lastAgentShowAtRef.current = Date.now();
        const reply = (ok: boolean, outcome?: string, error?: string) => {
          void call('control_reply', {
            id: ev.id,
            ok,
            ...(outcome ? { outcome } : {}),
            ...(error ? { error } : {}),
          }).catch(() => {});
        };

        const op = ev.op ?? {};
        const opts = optsRef.current;
        let outcome: 'opened' | 'offered' | 'unchanged' = 'unchanged';

        if (typeof op.view === 'string') {
          const nextMode = op.view as ControlMode;
          if (nextMode !== 'studio' && nextMode !== 'review' && nextMode !== 'graph') {
            reply(false, undefined, `unknown view '${op.view}'`);
            return;
          }
          if (opts.mode !== nextMode) {
            opts.setMode(nextMode);
            outcome = 'opened';
          }
        }

        if (typeof op.conversation === 'string') {
          if (ev.level !== 'full' || opts.locked) {
            reply(false, undefined, 'opening a conversation requires full control');
            return;
          }
          opts.openChat(op.conversation);
          outcome = 'opened';
        }

        if (typeof op.source === 'string') {
          if (ev.level !== 'full' || opts.locked) {
            reply(false, undefined, 'opening a source requires full control');
            return;
          }
          opts.openSource(op.source);
          outcome = 'opened';
        }

        if (op.artifact && typeof op.artifact === 'object') {
          const art = op.artifact as {
            id?: string;
            slug?: string;
            version?: number;
            title?: string;
            kind?: string;
          };
          const artId = typeof art.id === 'string' ? art.id : '';
          const artSlug = typeof art.slug === 'string' ? art.slug : undefined;
          const artVersion = typeof art.version === 'number' ? art.version : 1;
          if (!artId) {
            reply(false, undefined, 'artifact id missing');
            return;
          }
          const alreadyShowing =
            opts.mode === 'studio' &&
            opts.source === null &&
            opts.target !== null &&
            (opts.target.idOrSlug === artId || (artSlug !== undefined && opts.target.idOrSlug === artSlug)) &&
            (opts.target.version === undefined || opts.target.version === artVersion);

          if (ev.level === 'full') {
            if (!alreadyShowing) {
              opts.openExplainer(artId, artVersion);
              outcome = 'opened';
            }
            reply(true, outcome);
            return;
          }

          if (alreadyShowing) {
            reply(true, outcome);
            return;
          }

          opts.autoOpenExplainer({
            id: artId,
            slug: artSlug,
            version: artVersion,
            title: typeof art.title === 'string' ? art.title : undefined,
            kind: typeof art.kind === 'string' ? art.kind : undefined,
            fromTurn: true,
          });
          setTimeout(() => {
            const after = optsRef.current.target;
            const opened =
              after !== null &&
              (after.idOrSlug === artId || (artSlug !== undefined && after.idOrSlug === artSlug));
            reply(true, opened ? 'opened' : 'offered');
          }, 0);
          return;
        }

        reply(true, outcome);
      }
    };

    const unsub = subscribeEvents({ control: handleEvent });
    return () => {
      unsub();
      setActiveControlAgent(null);
      if (pointerTimerRef.current) {
        clearTimeout(pointerTimerRef.current);
        pointerTimerRef.current = null;
      }
    };
  }, []);

  // None of these touch the strip: the hub's event does, so a failed call keeps Stop on screen.
  const decide = useCallback((allowed: boolean) => {
    const { request } = statusRef.current;
    if (request) void call('control_decide', { id: request.id, allow: allowed }).catch(() => {});
  }, []);
  const allow = useCallback(() => decide(true), [decide]);
  const decline = useCallback(() => decide(false), [decide]);

  const stop = useCallback(() => {
    void call('control_stop', {}).catch(() => {});
  }, []);

  return {
    status,
    announcement,
    pointer,
    allow,
    decline,
    stop,
  };
}
