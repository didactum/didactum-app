// What the learner is looking at on the stage. Kept outside the component tree: a slider drag
// updates it many times a second and only the composer line and the next send read it.
import { useEffect, useState } from 'preact/hooks';
import type { StageContext } from '../channel';

export interface StageFocus extends StageContext {
  explainerId: string;
  title: string;
  slide?: number;
  slideCount?: number;
  slideTitle?: string;
  earlier?: { shown: number; latest: number };
}

let current: StageFocus | null = null;
const listeners = new Set<() => void>();

export const getStageFocus = (): StageFocus | null => current;

export function setStageFocus(next: StageFocus | null): void {
  if (JSON.stringify(next) === JSON.stringify(current)) return;
  current = next;
  for (const listener of listeners) listener();
}

export function useStageFocus(): StageFocus | null {
  const [value, setValue] = useState(current);
  useEffect(() => {
    const listener = () => setValue(current);
    listeners.add(listener);
    listener();
    return () => void listeners.delete(listener);
  }, []);
  return value;
}

/** One line for the tutor; the app bounds and flattens it again before it reaches the prompt. */
export function stageFocusLine(focus: StageFocus): string {
  const parts = [focus.title];
  if (focus.slide) {
    parts.push(`slide ${focus.slide}/${focus.slideCount}${focus.slideTitle ? ` "${focus.slideTitle}"` : ''}`);
  }
  if (focus.earlier) {
    parts.push(`viewing an earlier version (${focus.earlier.shown} of ${focus.earlier.latest}), not the latest`);
  }
  if (focus.step) parts.push(`step ${focus.step}/${focus.stepCount}`);
  if (focus.params) parts.push(`plot ${Object.entries(focus.params).map(([k, v]) => `${k}=${v}`).join(', ')}`);
  if (focus.missedConcepts?.length) parts.push(`missed concepts: ${focus.missedConcepts.join(', ')}`);
  return parts.join(' | ');
}

/** The focus line for a turn about this lesson, or nothing when another lesson is on stage. */
export function stageFocusFor(explainerId: string | null | undefined): string | undefined {
  return explainerId && current?.explainerId === explainerId ? stageFocusLine(current) : undefined;
}

/** The page of a learner's own file a turn is about. */
export interface SourcePage {
  attachmentId: string;
  page: number;
}

export interface SourceFocus extends SourcePage {
  filename: string;
  pages: number;
}

let source: SourceFocus | null = null;
const sourceListeners = new Set<() => void>();
let pendingSourceInk: { attachmentId: string; page: number; dataUri: string } | null = null;

export function setSourceFocus(next: SourceFocus | null): void {
  source = next;
  if (!next || (pendingSourceInk && (pendingSourceInk.attachmentId !== next.attachmentId || pendingSourceInk.page !== next.page))) {
    pendingSourceInk = null;
  }
  for (const listener of sourceListeners) listener();
}

export function setPendingSourceInk(attachmentId: string, page: number, dataUri: string | undefined): void {
  pendingSourceInk = dataUri ? { attachmentId, page, dataUri } : null;
}

export function takePendingSourceInk(attachmentId: string, page: number): string | undefined {
  if (!pendingSourceInk || pendingSourceInk.attachmentId !== attachmentId || pendingSourceInk.page !== page) {
    return undefined;
  }
  const { dataUri } = pendingSourceInk;
  pendingSourceInk = null;
  return dataUri;
}

export function useSourceFocus(): SourceFocus | null {
  const [value, setValue] = useState(source);
  useEffect(() => {
    const listener = () => setValue(source);
    sourceListeners.add(listener);
    listener();
    return () => void sourceListeners.delete(listener);
  }, []);
  return value;
}
