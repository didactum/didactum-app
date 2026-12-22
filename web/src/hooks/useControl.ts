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
