// The Stage while a lesson is being written: what it is, how far along, and what is on the page so far.
import { useLayoutEffect, useRef, useState } from 'preact/hooks';
import { type MessageKey, t } from '../i18n';
import { motionAllowed } from '../lib/motion';
import type { LessonBuild } from '../types';
import { hasIcon, Icon } from './Icons';
import { formatElapsed, useElapsedSeconds, type WorkItemsKey } from './PaneLine';

export type CraftStep = 1 | 2 | 3;

const STEPS: readonly MessageKey[] = ['craft.plan', 'craft.write', 'craft.check'];

export const craftStepLabel = (step: CraftStep): string => t(STEPS[step - 1]!);

export function craftStep(build: Pick<LessonBuild, 'state' | 'phase'>): CraftStep {
  if (build.state === 'saving' || build.phase === 'checking') return 3;
  return build.phase === 'drafting' ? 2 : 1;
}

const HEADINGS: Record<string, MessageKey> = {
  lesson: 'craft.lesson',
  explainer: 'craft.explainer',
  notebook: 'craft.notebook',
  slideshow: 'craft.slideshow',
  quiz: 'craft.quiz',
  test: 'craft.test',
  flashcards: 'craft.flashcards',
  cheatsheet: 'craft.cheatsheet',
};

/** Three equal segments: a step is either behind, under way or ahead. No invented percentages. */
export function CraftProgress({ step }: { step: CraftStep }) {
  return (
    <div
      class="craft-progress"
      role="progressbar"
      aria-valuemin={0}
      aria-valuemax={3}
      aria-valuenow={step - 1}
      aria-valuetext={craftStepLabel(step)}
    >
      {STEPS.map((key, i) => (
        <span key={key} data-state={i + 1 < step ? 'done' : i + 1 === step ? 'active' : 'todo'} />
      ))}
    </div>
  );
}

export interface CraftingCanvasProps {
  kind: string;
  title: string;
  step: CraftStep;
  /** Headings as they are written: the last one is under way. */
  outline: string[];
  items: number;
  itemsKey?: WorkItemsKey;
  since: number;
  /** The lesson underneath, still where the learner left it. */
  stay?: { title: string; run: () => void };
  onCancel?: () => void;
  onBrowseLibrary: () => void;
}

export function CraftingCanvas(props: CraftingCanvasProps) {
  const { step } = props;
  const elapsed = useElapsedSeconds(true, props.since);
  const writing = step === 2 ? props.outline.length - 1 : -1;
  return (
    <section class="crafting" aria-busy="true">
      <div class="crafting-inner">
        {props.stay && (
          <button type="button" class="crafting-stay" data-action="stay" onClick={props.stay.run}>
            <span dir="auto">{t('craft.stay', { title: props.stay.title })}</span>
          </button>
        )}
        <p class="crafting-head">
          <Icon name={hasIcon(props.kind) ? props.kind : 'lesson'} size={18} />
          <span class="crafting-shimmer">{t(HEADINGS[props.kind] ?? 'craft.lesson')}</span>
          {elapsed >= 10 && (
            <span class="pane-line-elapsed" dir="ltr">
              {formatElapsed(elapsed)}
            </span>
          )}
        </p>
        <h2 class="crafting-title">
          <bdi>{props.title}</bdi>
        </h2>
        <ol class="crafting-steps">
          {STEPS.map((key, i) => {
            const state = i + 1 < step ? 'done' : i + 1 === step ? 'active' : 'todo';
            return (
              <li key={key} data-state={state} aria-current={state === 'active' ? 'step' : undefined}>
                <span class="crafting-step-mark">{state === 'done' ? <Icon name="check" size={12} /> : i + 1}</span>
                <span>{t(key)}</span>
              </li>
            );
          })}
        </ol>
        {props.outline.length > 0 && (
          <ul class="crafting-outline">
            {props.outline.map((line, i) => (
              <li key={`${i}-${line}`} data-state={i === writing ? 'active' : 'done'}>
                <Icon name={i === writing ? 'pen' : 'check'} size={14} />
                <span dir="auto">{line}</span>
              </li>
            ))}
          </ul>
        )}
        {props.items > 0 && props.itemsKey && (
          <p class="crafting-count">{t(`live.count.${props.itemsKey}`, { n: props.items })}</p>
        )}
        <div class="crafting-actions">
          {props.onCancel && (
            <button type="button" class="button ghost small" data-action="cancel-build" onClick={props.onCancel}>
              {t('common.cancel')}
            </button>
          )}
          <button type="button" class="button ghost small" data-action="browse-library" onClick={props.onBrowseLibrary}>
            {t('craft.browse')}
          </button>
        </div>
      </div>
    </section>
  );
}

const CROSSFADE_MS = 220;

/** Lies over the Stage and fades off it, so the finished lesson comes up through the canvas. */
export function CraftingLayer({ canvas }: { canvas: CraftingCanvasProps | null }) {
  const last = useRef<CraftingCanvasProps | null>(null);
  const [leaving, setLeaving] = useState<CraftingCanvasProps | null>(null);
  const shown = canvas !== null;
  if (canvas) last.current = canvas;
  useLayoutEffect(() => {
    if (shown || !last.current) return;
    const gone = last.current;
    last.current = null;
    if (!motionAllowed()) return;
    setLeaving(gone);
    const id = setTimeout(() => setLeaving(null), CROSSFADE_MS);
    return () => {
      clearTimeout(id);
      setLeaving(null);
    };
  }, [shown]);
  if (canvas) {
    return (
      <div class="crafting-layer">
        <CraftingCanvas {...canvas} />
      </div>
    );
  }
  return leaving ? (
    <div class="crafting-layer leaving" aria-hidden="true" inert>
      <CraftingCanvas {...leaving} />
    </div>
  ) : null;
}
