// Small shared pieces: toasts, modal dialog, badges, mastery ring, two-step delete.

import { Component, type ComponentChildren } from 'preact';
import { useEffect, useRef, useState } from 'preact/hooks';
import { t } from '../i18n';
import { kindLabel, percent } from '../lib/format';
import type { ExplainerKind } from '../types';
import { Icon, type IconName } from './Icons';

/* ---- toasts ---- */

export interface Toast {
  id: number;
  message: string;
  tone: 'note' | 'bad';
  actions?: ToastAction[];
}

export interface ToastAction {
  label: string;
  run: () => void;
}

let nextToast = 1;
let publish: (toast: Toast) => void = () => {};

export function notify(message: string, tone: Toast['tone'] = 'note', actions?: ToastAction[]): void {
  publish({ id: nextToast++, message, tone, actions });
}

export function Toasts() {
  const [toasts, setToasts] = useState<Toast[]>([]);
  useEffect(() => {
    const timers = new Set<ReturnType<typeof setTimeout>>();
    const handler = (toast: Toast) => {
      setToasts((all) => [...all.filter((t) => t.message !== toast.message).slice(-3), toast]);
      const id = setTimeout(() => {
        timers.delete(id);
        setToasts((all) => all.filter((t) => t.id !== toast.id));
      }, toast.actions ? 15000 : toast.tone === 'bad' ? 8000 : 4000);
      timers.add(id);
    };
    publish = handler;
    return () => {
      if (publish === handler) publish = () => {};
      for (const id of timers) clearTimeout(id);
      timers.clear();
    };
  }, []);
  return (
    <div class="toasts" aria-live="polite">
      {toasts.map((t) => (
        <div key={t.id} class={`toast toast-${t.tone}`} role={t.tone === 'bad' ? 'alert' : 'status'}>
          <Icon name={t.tone === 'bad' ? 'alert' : 'check'} />
          <span>{t.message}</span>
          {t.actions?.map((action) => (
            <button
              key={action.label}
              type="button"
              class="toast-action"
              onClick={() => {
                setToasts((all) => all.filter((other) => other.id !== t.id));
                action.run();
              }}
            >
              {action.label}
            </button>
          ))}
        </div>
      ))}
    </div>
  );
}

/* ---- modal ---- */

/** A native modal dialog: focus is trapped and restored by the platform. */
export function Modal(props: { label: string; class: string; onClose: () => void; children: ComponentChildren }) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = ref.current!;
    const previous = document.activeElement as HTMLElement | null;
    if (!dialog.open) dialog.showModal();
    return () => {
      dialog.close();
      previous?.focus?.();
    };
  }, []);
  return (
    <dialog
      ref={ref}
      class={props.class}
      aria-label={props.label}
      onCancel={(event) => {
        event.preventDefault();
        props.onClose();
      }}
      onMouseDown={(event) => event.target === ref.current && props.onClose()}
    >
      {props.children}
    </dialog>
  );
}

/* ---- bits ---- */

export interface Tab {
  id: string;
  label: string;
}

/** Tabs with the panel of the chosen one. Arrow keys move along them, Home and End to the ends. */
export function Tabs(props: { label: string; tabs: Tab[]; at: string; onAt: (id: string) => void; children: ComponentChildren }) {
  const { tabs, at } = props;
  const list = useRef<HTMLDivElement>(null);
  const move = (event: KeyboardEvent) => {
    const from = tabs.findIndex((tab) => tab.id === at);
    const onward = getComputedStyle(list.current!).direction === 'rtl' ? 'ArrowLeft' : 'ArrowRight';
    const to =
      event.key === 'Home' ? 0
      : event.key === 'End' ? tabs.length - 1
      : event.key === 'ArrowLeft' || event.key === 'ArrowRight' ? (from + (event.key === onward ? 1 : tabs.length - 1)) % tabs.length
      : -1;
    if (to < 0) return;
    event.preventDefault();
    props.onAt(tabs[to]!.id);
    (list.current?.children[to] as HTMLElement | undefined)?.focus();
  };
  return (
    <>
      <div ref={list} class="segmented tabs" role="tablist" aria-label={props.label} onKeyDown={move}>
        {tabs.map((tab) => (
          <button
            key={tab.id}
            type="button"
            role="tab"
            id={`tab-${tab.id}`}
            aria-selected={tab.id === at}
            aria-controls="tab-panel"
            tabIndex={tab.id === at ? 0 : -1}
            onClick={() => props.onAt(tab.id)}
          >
            {tab.label}
          </button>
        ))}
      </div>
      <div key={at} class="tab-panel" role="tabpanel" id="tab-panel" aria-labelledby={`tab-${at}`}>
        {props.children}
      </div>
    </>
  );
}

export function IconButton(props: {
  icon: IconName;
  label: string;
  onClick: (event: MouseEvent) => void;
  pressed?: boolean;
  disabled?: boolean;
  class?: string;
}) {
  return (
    <button
      type="button"
      class={`icon-button ${props.class ?? ''}`}
      aria-label={props.label}
      title={props.label}
      aria-pressed={props.pressed}
      disabled={props.disabled}
      onClick={props.onClick}
    >
      <Icon name={props.icon} />
    </button>
  );
}

/** Destructive actions ask once, in place. */
export function ConfirmButton(props: { label: string; confirmLabel: string; onConfirm: () => void; class?: string }) {
  const [armed, setArmed] = useState(false);
  useEffect(() => {
    if (!armed) return;
    const timer = setTimeout(() => setArmed(false), 3500);
    return () => clearTimeout(timer);
  }, [armed]);
  return (
    <button
      type="button"
      class={`icon-button danger ${armed ? 'armed' : ''} ${props.class ?? ''}`}
      aria-label={armed ? props.confirmLabel : props.label}
      title={armed ? props.confirmLabel : props.label}
      onClick={(event) => {
        event.stopPropagation();
        if (!armed) return setArmed(true);
        setArmed(false);
        props.onConfirm();
      }}
    >
      {armed ? <span>{t('common.deleteConfirm')}</span> : <Icon name="trash" size={14} />}
    </button>
  );
}

export function KindBadge({ kind }: { kind: ExplainerKind }) {
  return (
    <span class="badge">
      <Icon name={kind} size={12} />
      {kindLabel(kind)}
    </span>
  );
}

export function SubjectPill({ name, color }: { name: string | null; color: string | null }) {
  return (
    <span class="subject-pill">
      <span class="dot" style={{ background: color ?? 'var(--ink-muted)' }} />
      {name ?? t('common.unfiled')}
    </span>
  );
}

export function MasteryRing({ score, size = 34 }: { score: number; size?: number }) {
  const value = percent(score);
  return (
    <svg class="mastery-ring" width={size} height={size} viewBox="0 0 36 36" role="img" aria-label={t('common.mastery', { value })}>
      <circle class="track" cx="18" cy="18" r="15.5" />
      {value > 0 && <circle class="value" cx="18" cy="18" r="15.5" pathLength={100} stroke-dasharray={`${value} 100`} />}
      <text x="18" y="21.4" text-anchor="middle">
        {value}
      </text>
    </svg>
  );
}

export function EmptyState(props: { title: string; children?: ComponentChildren }) {
  return (
    <div class="empty">
      <h2>{props.title}</h2>
      {props.children}
    </div>
  );
}

export function Progress({ value, label }: { value: number | null; label: string }) {
  return (
    <div
      class={`progress ${value === null ? 'indeterminate' : ''}`}
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={value === null ? undefined : Math.round(value)}
    >
      <span style={value === null ? undefined : { transform: `scaleX(${Math.max(0, Math.min(100, value)) / 100})` }} />
    </div>
  );
}

export class ErrorBoundary extends Component<{ children: ComponentChildren }, { error: string | null }> {
  state = { error: null as string | null };
  static getDerivedStateFromError(error: unknown) {
    return { error: error instanceof Error ? error.message : String(error) };
  }
  render() {
    if (this.state.error === null) return this.props.children;
    return (
      <div class="empty fatal">
        <h2>{t('common.crashTitle')}</h2>
        <p>{this.state.error}</p>
        <button type="button" class="button primary" onClick={() => location.reload()}>
          {t('common.reload')}
        </button>
      </div>
    );
  }
}
