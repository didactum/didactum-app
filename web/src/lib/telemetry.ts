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
export function reportExplainer(explainerKind: string, measured: { renderMs?: number; fault?: string }): void {
  call('telemetry_record_explainer', { ...explainerTelemetryArgs(explainerKind, measured) }).catch(() => {});
}
