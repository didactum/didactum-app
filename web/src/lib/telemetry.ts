// Explainer diagnostics: how long a page took to come up, and what kind of fault it raised.
// Only numbers and fixed enums leave here; a fault's message (it can quote learner text or
// generated code) never does. The Rust side validates all of it again.

import { call } from '../api';

export const KIT_FAULT_KINDS = [
  'type_error',
  'reference_error',
  'syntax_error',
  'range_error',
  'security_error',
  'network_error',
  'other',
] as const;
export type KitFaultKind = (typeof KIT_FAULT_KINDS)[number];

const PATTERNS: [RegExp, KitFaultKind][] = [
  [/\bTypeError\b/, 'type_error'],
  [/\bReferenceError\b/, 'reference_error'],
  [/\bSyntaxError\b/, 'syntax_error'],
  [/\bRangeError\b/, 'range_error'],
  [/\bSecurityError\b|Content Security Policy|blocked/i, 'security_error'],
  [/\bNetworkError\b|Failed to fetch|Load failed/i, 'network_error'],
];

/** The kind of a page fault. The message itself is never kept. */
export function faultKind(message: string): KitFaultKind {
  return PATTERNS.find(([pattern]) => pattern.test(message))?.[1] ?? 'other';
}

const LOCALE = /^[a-z]{2,3}(-[A-Za-z]{2,4})?$/;

export interface ExplainerTelemetry {
  explainerKind: string;
  renderMs?: number;
  kitFaultKind?: KitFaultKind;
  locale?: string;
}

/** The exact arguments sent: nothing else can ride along. */
export function explainerTelemetryArgs(
  explainerKind: string,
  measured: { renderMs?: number; fault?: string },
  language: string | undefined = typeof navigator === 'undefined' ? undefined : navigator.language,
): ExplainerTelemetry {
  const args: ExplainerTelemetry = { explainerKind };
  if (measured.renderMs !== undefined && Number.isFinite(measured.renderMs)) {
    args.renderMs = Math.max(0, Math.round(measured.renderMs));
  }
  if (measured.fault !== undefined) args.kitFaultKind = faultKind(measured.fault);
  if (language && LOCALE.test(language)) args.locale = language;
  return args;
}

/** Fire and forget: diagnostics must never disturb studying. */
export function reportExplainer(
  explainerKind: string,
  measured: { renderMs?: number; fault?: string },
  page?: { explainerId?: string; version?: number },
): void {
  const args: Record<string, unknown> = { ...explainerTelemetryArgs(explainerKind, measured) };
  if (page?.explainerId) args.explainerId = page.explainerId;
  if (page?.version !== undefined && Number.isFinite(page.version)) {
    args.version = Math.trunc(page.version);
  }
  call('telemetry_record_explainer', args).catch(() => {});
}

/* ---------------- frontend errors ---------------- */

export interface FrontendErrorArgs {
  category: 'frontend_error';
  summary: string;
  stackFrame?: string;
}

const SUMMARY_MAX = 200;

/**
 * An error's name and message with every quoted run removed (engines quote the offending input,
 * which can be learner text), plus the first stack frame. The Rust side scrubs it all again.
 */
export function frontendErrorArgs(error: unknown, fallback = 'Error'): FrontendErrorArgs | null {
  const err = error instanceof Error ? error : null;
  const raw = err ? `${err.name}: ${err.message}` : typeof error === 'string' ? error : fallback;
  const summary = raw
    .replace(/"[^"]*"|'[^']*'|`[^`]*`|“[^”]*”/g, '"…"')
    .replace(/\s+/g, ' ')
    .trim()
    .slice(0, SUMMARY_MAX);
  if (!summary) return null;
  const args: FrontendErrorArgs = { category: 'frontend_error', summary };
  const frame = err?.stack
    ?.split('\n')
    .map((line) => line.trim())
    .find((line) => /^at\s|@/.test(line));
  if (frame) args.stackFrame = frame.replace(/\?[^\s:)]*/g, '').slice(0, SUMMARY_MAX);
  return args;
}

type ErrorTarget = Pick<EventTarget, 'addEventListener' | 'removeEventListener'>;
type Send = (args: FrontendErrorArgs) => void;

const sendFrontendError: Send = (args) => {
  call('telemetry_report_frontend_error', { ...args }).catch(() => {});
};

/**
 * Report uncaught errors and unhandled rejections from the app window. Returns the detach
 * function. A burst of the same error is sent once; the Rust side caps the rest.
 */
export function installErrorReporting(target: ErrorTarget = window, send: Send = sendFrontendError): () => void {
  let last = '';
  const report = (error: unknown, fallback: string) => {
    const args = frontendErrorArgs(error, fallback);
    if (!args || args.summary === last) return;
    last = args.summary;
    send(args);
  };
  const onError = (event: Event) => {
    const e = event as ErrorEvent;
    report(e.error ?? e.message, 'Uncaught error');
  };
  const onRejection = (event: Event) => {
    report((event as PromiseRejectionEvent).reason, 'Unhandled rejection');
  };
  target.addEventListener('error', onError);
  target.addEventListener('unhandledrejection', onRejection);
  return () => {
    target.removeEventListener('error', onError);
    target.removeEventListener('unhandledrejection', onRejection);
  };
}
