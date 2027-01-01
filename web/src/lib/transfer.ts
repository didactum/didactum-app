// How fast a download runs and how long it still takes, from the progress events themselves.

import { useRef } from 'preact/hooks';
import { getLocale } from '../i18n';
import type { InstallProgress } from '../types';

/** Long enough to smooth a burst, short enough to follow a change of network. */
const WINDOW_MS = 10_000;
const SETTLE_MS = 1_000;

export interface Transfer {
  bytesPerSecond: number;
  secondsLeft: number;
}

const unit = (value: number, name: string, digits = 0): string =>
  new Intl.NumberFormat(getLocale(), { style: 'unit', unit: name, unitDisplay: 'short', maximumFractionDigits: digits }).format(value);

export const speedText = (bytesPerSecond: number): string =>
  bytesPerSecond >= 1e6
    ? unit(bytesPerSecond / 1e6, 'megabyte-per-second', bytesPerSecond < 1e7 ? 1 : 0)
    : unit(Math.max(1, bytesPerSecond / 1e3), 'kilobyte-per-second');

export function timeText(seconds: number): string {
  if (seconds < 55) return unit(Math.max(5, Math.ceil(seconds / 5) * 5), 'second');
  if (seconds < 5_400) return unit(Math.ceil(seconds / 60), 'minute');
  return unit(seconds / 3_600, 'hour', 1);
}

/** Null until enough has arrived to tell. */
export function useTransfer(progress: InstallProgress | null | undefined): Transfer | null {
  const samples = useRef<{ at: number; done: number; total: number }[]>([]);
  const seen = useRef<unknown>(null);
  const done = progress?.bytesDone;
  const total = progress?.bytesTotal;
  if (!progress || done == null || !total || progress.done) {
    samples.current = [];
    return null;
  }
  if (seen.current !== progress) {
    seen.current = progress;
    const last = samples.current.at(-1);
    // Another file, or one that started over.
    if (last && (last.total !== total || last.done > done)) samples.current = [];
    const at = Date.now();
    // A slow download reports less often than the window is long.
    samples.current = [...samples.current.filter((s, i, all) => at - s.at <= WINDOW_MS || i >= all.length - 2), { at, done, total }];
  }
  const [first, last] = [samples.current[0]!, samples.current.at(-1)!];
  const elapsed = last.at - first.at;
  const bytesPerSecond = ((last.done - first.done) / elapsed) * 1_000;
  if (elapsed < SETTLE_MS || !(bytesPerSecond > 0)) return null;
  return { bytesPerSecond, secondsLeft: (total - done) / bytesPerSecond };
}
