// The first minutes: this Mac is measured, a model that suits it is offered and downloaded, and
// the first reply is one tap away. Both windows show the same.

import { useEffect, useRef, useState } from 'preact/hooks';
import { call } from '../api';
import { PRODUCT } from '../brand.generated';
import { type MessageKey, t } from '../i18n';
import { gigabytes, tierLabel } from '../lib/format';
import type { HardwareReport, Settings, InstallProgress, ModelCatalogItem, ModelTier } from '../types';
import { Icon, type IconName } from './Icons';
import { ModelGrades } from './ModelGrades';
import { TierPicker, TutorDownload } from './TierPicker';

const STUDY = PRODUCT.modes.includes('study');

const macName = (mac: HardwareReport | null): string => (mac?.chip ? `${mac.chip} (${mac.ramGb} GB)` : 'Mac');

/** Measured once for each launch, whoever asks. */
let tuned: HardwareReport | null = null;

function useTuning(onTuned?: () => void) {
  const [mac, setMac] = useState<HardwareReport | null>(tuned);
  const [tuning, setTuning] = useState(tuned === null);
  useEffect(() => {
    if (tuned) return;
    let off = false;
    void call<HardwareReport>('hardware_bench').then((report) => !off && setMac((current) => current ?? report), () => {});
    call<HardwareReport>('hardware_tune')
      .then(
        (report) => {
          tuned = report;
          if (off) return;
          setMac(report);
          onTuned?.();
        },
        () => {},
      )
      .finally(() => !off && setTuning(false));
    return () => {
      off = true;
    };
  }, []);
  return { mac, tuning };
}

/** What this app does, to look through while the model arrives. */
const SPOTS: [IconName, MessageKey, MessageKey][] = STUDY
  ? [
      ['lesson', 'spot.tutor', 'spot.tutorBody'],
      ['board', 'spot.board', 'spot.boardBody'],
      ['flashcards', 'spot.decks', 'spot.decksBody'],
    ]
  : [
      ['lock', 'spot.chat', 'spot.chatBody'],
      ...(PRODUCT.modes.includes('tasks') ? ([['folder', 'spot.tasks', 'spot.tasksBody']] as [IconName, MessageKey, MessageKey][]) : []),
      ...(PRODUCT.modes.includes('code') ? ([['tool', 'spot.agents', 'spot.agentsBody']] as [IconName, MessageKey, MessageKey][]) : []),
    ];

function Highlights() {
  const strip = useRef<HTMLUListElement>(null);
  const [at, setAt] = useState(0);
  const show = (next: number) => {
    const card = strip.current?.children[next] as HTMLElement | undefined;
    card?.scrollIntoView?.({ inline: 'start', block: 'nearest', behavior: matchMedia?.('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth' });
    setAt(next);
  };
  return (
    <section class="spots" aria-label={t('spot.label')}>
      <ul
        ref={strip}
        tabIndex={0}
        onScroll={(e) => {
          const { scrollLeft, clientWidth } = e.currentTarget;
          // Negative from right to left.
          if (clientWidth) setAt(Math.min(SPOTS.length - 1, Math.round(Math.abs(scrollLeft) / clientWidth)));
        }}
      >
        {SPOTS.map(([icon, title, body]) => (
          <li key={title}>
            <Icon name={icon} size={20} />
            <strong>{t(title)}</strong>
            <p>{t(body)}</p>
          </li>
        ))}
      </ul>
      {SPOTS.length > 1 && (
        <div class="spot-dots">
          {SPOTS.map(([, title], n) => (
            <button
              key={title}
              type="button"
              aria-label={t('spot.go', { n: n + 1, total: SPOTS.length })}
              aria-current={n === at ? 'true' : undefined}
              onClick={() => show(n)}
            />
          ))}
        </div>
      )}
    </section>
  );
}

/** The first steps in an empty chat: this Mac, a model for it, a first message. Seen once. */
export function useWalkthrough() {
  const [pending, setPending] = useState(false);
  const [replaying, setReplaying] = useState(false);
  const save = (done: boolean) => void call('update_settings', { walkthroughCompleted: done }).catch(() => {});
  return {
    pending,
    replaying,
    /** What was saved says whether they were seen. */
    begin: (saved: Pick<Settings, 'walkthroughCompleted'> | null | undefined) => setPending(saved?.walkthroughCompleted === false),
    finish: () => {
      if (pending || replaying) save(true);
      setPending(false);
      setReplaying(false);
    },
    replay: () => {
      save(false);
      setPending(true);
      setReplaying(true);
    },
  };
}

const STEPS = [1, 2, 3];

/** How far along the first steps are, and the way out of them. */
function StepHead({ at, onSkip }: { at: number; onSkip: () => void }) {
  return (
    <div class="tour-head">
      <ol aria-label={t('tour.step', { n: at, total: STEPS.length })}>
        {STEPS.map((n) => (
          <li key={n} aria-current={n === at ? 'step' : undefined} data-done={n < at || undefined} />
        ))}
      </ol>
      <button type="button" class="link" onClick={onSkip}>
        {t('start.skip')}
      </button>
    </div>
  );
}

/** The first steps where a model can already answer. */
export function Walkthrough(props: {
  /** The model that suits this Mac, or the one in use. */
  model: ModelCatalogItem | null;
  /** The model has just arrived: only the first message is left. */
  arrived: boolean;
  onPick: (text: string) => void;
  onSkip: () => void;
}) {
  const { model } = props;
  const [at, setAt] = useState(props.arrived ? 3 : 1);
  useEffect(() => {
    if (props.arrived) setAt(3);
  }, [props.arrived]);
  const { mac, tuning } = useTuning();
  if (at === 3 || (at === 2 && !model)) return <FirstReply onPick={props.onPick} onSkip={props.onSkip} stepped />;
  return (
    <section class="notice first-run" aria-label={t('first.title')}>
      <StepHead at={at} onSkip={props.onSkip} />
      {at === 1 ? (
        <>
          <strong>{macName(mac)}</strong>
          <p role="status">{tuning ? t('first.tuning', { mac: macName(mac) }) : mac ? t('tour.fits', { size: gigabytes(Math.floor(mac.ramGb * 0.75)) }) : t('ai.ready')}</p>
        </>
      ) : (
        <>
          <strong>{model!.displayName}</strong>
          <ModelGrades model={model!} live />
        </>
      )}
      <div class="first-run-actions">
        <button type="button" class="button primary" disabled={at === 1 && tuning} onClick={() => setAt(at + 1)}>
          {t('trap.next')}
        </button>
      </div>
    </section>
  );
}

export interface FirstRun {
  models: ModelCatalogItem[];
  model: ModelCatalogItem;
  /** Null where the choice is a model and not a speed. */
  tier: ModelTier | null;
  onTier?: (tier: ModelTier) => void;
  /** Show every model instead. */
  onOther?: () => void;
  busy: boolean;
  progress: InstallProgress | null;
  run: () => void;
  onPause?: () => void;
  onCancel?: () => void;
  cancelling?: boolean;
  /** This Mac was measured: what is known about each model's speed changed. */
  onTuned?: () => void;
  /** Given while this is one of the first steps. */
  onSkip?: () => void;
  /** Why the model did not arrive. */
  error?: string | null;
}

export function FirstRunCard(props: FirstRun) {
  const { model, tier, busy, progress } = props;
  const [choosing, setChoosing] = useState(false);
  const { mac, tuning } = useTuning(props.onTuned);
  const title = t(STUDY ? 'chat.firstTitle' : 'first.title');
  const name = tier ? tierLabel(tier) : model.displayName;
  const downloading = tier ? t('tier.downloading', { tier: name }) : t('localEngine.downloadingModel', { name });
  const facts = model.installed ? name : `${name} (~${gigabytes(model.sizeGb)})`;
  const paused = !busy && progress?.stage === 'paused';
  const arrived = busy && progress?.done === true && progress.stage !== 'paused';
  const dry = (mac?.measured?.ssdWritesBytes ?? mac?.probeWritesBytes) === 0;
  return (
    <>
      <section class="notice first-run" aria-label={title}>
        {props.onSkip && <StepHead at={tuning && !busy && !paused ? 1 : 2} onSkip={props.onSkip} />}
        <strong>{title}</strong>
        {busy || paused ? (
          <TutorDownload
            label={arrived ? t(STUDY ? 'chat.tutorStarting' : 'ai.loading') : downloading}
            progress={arrived ? null : progress}
            paused={paused}
            onPause={arrived ? undefined : props.onPause}
            onResume={props.run}
            onCancel={arrived ? undefined : props.onCancel}
            cancelling={props.cancelling}
          />
        ) : tuning ? (
          <p class="first-tuning" role="status">
            {t('first.tuning', { mac: macName(mac) })}
          </p>
        ) : (
          <>
            {mac?.chip && (
              <p class="first-mac" role="status">
                {[macName(mac), t('ai.ready'), dry && t('first.noWrites')].filter(Boolean).join(' · ')}
              </p>
            )}
            <p>{t('chat.firstBody', { tutor: facts })}</p>
            <ModelGrades model={model} live />
            {choosing && props.onTier && (
              <TierPicker models={props.models} selected={tier} disabled={false} onPick={(next) => props.onTier!(next)} />
            )}
            {props.error && (
              <p class="work-error" role="alert">
                {props.error}
              </p>
            )}
            <div class="first-run-actions">
              <button type="button" class="button primary" onClick={props.run}>
                {t(props.error ? 'common.tryAgain' : 'chat.firstStart')}
              </button>
              {tier && props.onTier && !choosing && (
                <button type="button" class="link" onClick={() => setChoosing(true)}>
                  {t('chat.firstSpeed')}
                </button>
              )}
              {props.onOther && (
                <button type="button" class="link" onClick={props.onOther}>
                  {t('first.other')}
                </button>
              )}
            </div>
          </>
        )}
      </section>
      {(busy || paused) && <Highlights />}
    </>
  );
}

const STARTERS: MessageKey[] = STUDY ? ['start.study1', 'start.study2', 'start.study3'] : ['start.chat1', 'start.chat2', 'start.chat3'];

/** The model has just arrived: a first reply in one tap. */
export function FirstReply(props: { onPick: (text: string) => void; onSkip: () => void; stepped?: boolean }) {
  return (
    <section class="first-reply" aria-label={t('start.title')}>
      {props.stepped && <StepHead at={3} onSkip={props.onSkip} />}
      <strong>{t('start.title')}</strong>
      <ul>
        {STARTERS.map((key) => (
          <li key={key}>
            <button type="button" class="button" onClick={() => props.onPick(t(key))}>
              {t(key)}
            </button>
          </li>
        ))}
      </ul>
      {!props.stepped && (
        <button type="button" class="link" onClick={props.onSkip}>
          {t('start.skip')}
        </button>
      )}
    </section>
  );
}
