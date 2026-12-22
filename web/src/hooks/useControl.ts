import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { call, type ControlEventPayload, subscribeEvents } from '../api';
import type { StageTarget } from '../components/ExplainerStage';
import { t } from '../i18n';
import { setActiveControlAgent } from '../lib/controlState';
import type { Arrival } from '../lib/handover';

export type ControlMode = 'studio' | 'review' | 'graph';

export type ControlStripStatus =
  | { kind: 'idle' }
  | { kind: 'request'; id: string; label: string }
  | { kind: 'active'; label: string };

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
  const [status, setStatus] = useState<ControlStripStatus>({ kind: 'idle' });
  const [announcement, setAnnouncement] = useState('');
  const [pointer, setPointer] = useState<ControlPointerMark | null>(null);

  const optsRef = useRef(options);
  optsRef.current = options;
  const statusRef = useRef(status);
  statusRef.current = status;

  const pointerTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const pointerKeyRef = useRef(0);

  const clearPointer = useCallback(() => {
    if (pointerTimerRef.current) {
      clearTimeout(pointerTimerRef.current);
      pointerTimerRef.current = null;
    }
    setPointer(null);
  }, []);

  // Kiosk Mode always wins: clear any visible request or active strip as soon as locked.
  useEffect(() => {
    if (!options.locked) return;
    setActiveControlAgent(null);
    setStatus((prev) => (prev.kind === 'idle' ? prev : { kind: 'idle' }));
  }, [options.locked]);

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
      if (ev.kind === 'request') {
        if (optsRef.current.locked) return;
        setStatus({ kind: 'request', id: ev.id, label: ev.label });
        setAnnouncement(t('control.request', { name: ev.label }));
      } else if (ev.kind === 'granted') {
        if (optsRef.current.locked) return;
        setActiveControlAgent(ev.label);
        setStatus({ kind: 'active', label: ev.label });
        setAnnouncement(t('control.active', { name: ev.label }));
      } else if (ev.kind === 'ended') {
        setActiveControlAgent(null);
        setStatus({ kind: 'idle' });
        setAnnouncement(t('control.ended', { name: ev.label }));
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

  const allow = useCallback(() => {
    const cur = statusRef.current;
    if (cur.kind !== 'request') return;
    void call('control_decide', { id: cur.id, allow: true }).catch(() => {});
  }, []);

  const decline = useCallback(() => {
    const cur = statusRef.current;
    if (cur.kind !== 'request') return;
    setStatus({ kind: 'idle' });
    void call('control_decide', { id: cur.id, allow: false }).catch(() => {});
  }, []);

  const stop = useCallback(() => {
    setActiveControlAgent(null);
    setStatus({ kind: 'idle' });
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
