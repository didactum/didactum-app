// First-run and on-demand interactive walkthrough. Calm, visual, skippable, 100% offline.

import { useEffect, useState } from 'preact/hooks';
import { readPref, writePref } from '../lib/prefs';
import { BrandMark, Icon, type IconName } from './Icons';
import { IconButton, Modal } from './ui';

export const WALKTHROUGH_PREF_KEY = 'walkthrough.v1';

export function hasSeenWalkthrough(): boolean {
  return readPref(WALKTHROUGH_PREF_KEY) === '1';
}

export function markWalkthroughSeen(): void {
  writePref(WALKTHROUGH_PREF_KEY, '1');
}

interface TourStep {
  id: string;
  eyebrow: string;
  title: string;
  body: string;
  icon: IconName;
  highlights: { icon: IconName; label: string }[];
  visual: 'studio' | 'local-ai' | 'cast' | 'kiosk';
}

const TOUR_STEPS: TourStep[] = [
  {
    id: 'studio',
    eyebrow: 'Interactive Study Studio',
    title: 'Understand every idea, not just the answer',
    body: 'Ask a question or drop in a worksheet, photo, PDF, or slide deck. Didactum builds interactive visual lessons, quizzes, and flashcards filed into a searchable library.',
    icon: 'lesson',
    highlights: [
      { icon: 'search', label: '⌘K Instant Search' },
      { icon: 'due', label: 'Spaced Repetition' },
      { icon: 'graph', label: 'Concept Graph' },
    ],
    visual: 'studio',
  },
  {
    id: 'local-ai',
    eyebrow: 'Private On-Device AI',
    title: 'Runs locally on your Mac — zero cloud required',
    body: 'Pick a local model (Gemma 4, Qwen, or Inkling) right from the Studio menu. Didactum downloads and swaps models on oMLX automatically and works in Strict Offline Mode.',
    icon: 'cpu',
    highlights: [
      { icon: 'cpu', label: 'oMLX Local Models' },
      { icon: 'check', label: 'No Account Needed' },
      { icon: 'lock', label: 'Strict Offline Mode' },
    ],
    visual: 'local-ai',
  },
  {
    id: 'cast',
    eyebrow: 'Cast & Teacher Sight',
    title: 'Mirror any screen or AirDrop homework straight in',
    body: 'Receive AirPlay or browser casts from an iPad, phone, Chromebook, or another Mac. Teacher Sight watches the board and guides step by step without handing over answers.',
    icon: 'cast',
    highlights: [
      { icon: 'cast', label: 'AirPlay & Web Cast' },
      { icon: 'airdrop', label: 'AirDrop Photos & PDFs' },
      { icon: 'spark', label: 'Teacher Sight' },
    ],
    visual: 'cast',
  },
  {
    id: 'kiosk',
    eyebrow: 'Single-Purpose Learning Device',
    title: 'Lock in focus with Kiosk Mode & Learner Profiles',
    body: 'Turn a shared or student Mac into a distraction-free study studio with a parent or educator password. Multiple learners keep separate libraries, goals, and mastery history.',
    icon: 'lock',
    highlights: [
      { icon: 'lock', label: '⌘⇧L Kiosk Mode' },
      { icon: 'user', label: 'Multi-Learner Profiles' },
      { icon: 'globe', label: '12 Languages' },
    ],
    visual: 'kiosk',
  },
];

function StepIllustration({ kind }: { kind: TourStep['visual'] }) {
  if (kind === 'studio') {
    return (
      <div class="tour-visual tour-visual-studio" aria-hidden="true">
        <div class="tour-mini-pane tour-mini-chat">
          <div class="tour-pill-row">
            <span class="tour-mini-chip">Worksheet.pdf</span>
          </div>
          <div class="tour-bubble tour-bubble-user">Walk me through balancing redox equations</div>
          <div class="tour-bubble tour-bubble-tutor">Let&apos;s split oxidation and reduction half-reactions first…</div>
        </div>
        <div class="tour-mini-pane tour-mini-stage">
          <div class="tour-stage-title">Redox Half-Reactions</div>
          <div class="tour-stage-bars">
            <span class="tour-bar tour-bar-accent" />
            <span class="tour-bar" />
            <span class="tour-bar tour-bar-short" />
          </div>
          <div class="tour-stage-tags">
            <span class="tour-mini-badge">Lesson</span>
            <span class="tour-mini-badge">Quiz</span>
            <span class="tour-mini-badge">12 Cards</span>
          </div>
        </div>
      </div>
    );
  }
  if (kind === 'local-ai') {
    return (
      <div class="tour-visual tour-visual-local" aria-hidden="true">
        <div class="tour-model-row tour-model-selected">
          <Icon name="cpu" size={15} />
          <span class="tour-model-name">Gemma 4 12B · On-device</span>
          <span class="tour-mini-badge tour-badge-good">Ready</span>
        </div>
        <div class="tour-model-row">
          <Icon name="cpu" size={15} />
          <span class="tour-model-name">Qwen 3.5 9B · Vision</span>
          <span class="tour-mini-badge">Use</span>
        </div>
        <div class="tour-model-row">
          <Icon name="lock" size={15} />
          <span class="tour-model-name">Strict Offline Mode · Zero data leaves this Mac</span>
        </div>
      </div>
    );
  }
  if (kind === 'cast') {
    return (
      <div class="tour-visual tour-visual-cast" aria-hidden="true">
        <div class="tour-cast-screen">
          <div class="tour-cast-pill">
            <span class="tour-live-dot" />
            <span>iPad · AirPlay Screen</span>
          </div>
          <div class="tour-cast-board">
            <span class="tour-formula">x² + 6x + 5 = 0</span>
          </div>
        </div>
        <div class="tour-sight-note">
          <Icon name="spark" size={13} />
          <span>Teacher Sight: Factor pair adds to 6 and multiplies to 5 — try testing (x + 1)…</span>
        </div>
      </div>
    );
  }
  return (
    <div class="tour-visual tour-visual-kiosk" aria-hidden="true">
      <div class="tour-kiosk-shield">
        <Icon name="lock" size={18} />
        <div>
          <strong>Kiosk Mode · Study Studio Locked</strong>
          <span>Distractions blocked · Parent password to exit</span>
        </div>
      </div>
      <div class="tour-profile-strip">
        <span class="tour-profile-pill tour-profile-current">
          <Icon name="user" size={12} /> Learner 1 · Chemistry
        </span>
        <span class="tour-profile-pill">
          <Icon name="user" size={12} /> Learner 2 · Algebra
        </span>
      </div>
    </div>
  );
}

export function WalkthroughModal(props: {
  firstRun: boolean;
  needsAiSetup?: boolean;
  onClose: () => void;
  onFinish?: () => void;
}) {
  const [index, setIndex] = useState(0);
  const step = TOUR_STEPS[index] ?? TOUR_STEPS[0]!;
  const isFirst = index === 0;
  const isLast = index === TOUR_STEPS.length - 1;

  const dismiss = () => {
    markWalkthroughSeen();
    props.onClose();
  };

  const finish = () => {
    markWalkthroughSeen();
    if (props.onFinish) props.onFinish();
    else props.onClose();
  };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'ArrowRight') {
        e.preventDefault();
        setIndex((i) => Math.min(TOUR_STEPS.length - 1, i + 1));
      } else if (e.key === 'ArrowLeft') {
        e.preventDefault();
        setIndex((i) => Math.max(0, i - 1));
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  const primaryLabel = isLast
    ? props.firstRun && props.needsAiSetup
      ? 'Set Up Local AI'
      : props.firstRun
        ? 'Start Studying'
        : 'Done'
    : 'Next';

  return (
    <Modal label="Didactum Quick Tour" class="tour-modal" onClose={dismiss}>
      <header class="tour-head">
        <div class="tour-brand">
          <BrandMark size={24} />
          <span class="tour-step-count">
            Step {index + 1} of {TOUR_STEPS.length}
          </span>
        </div>
        <div class="tour-head-actions">
          {!isLast && (
            <button type="button" class="link tour-skip" onClick={dismiss}>
              Skip
            </button>
          )}
          <IconButton icon="close" label="Close walkthrough" onClick={dismiss} />
        </div>
      </header>

      <div class="tour-body" data-tour-step={step.id}>
        <StepIllustration kind={step.visual} />
        <p class="tour-eyebrow">{step.eyebrow}</p>
        <h2 class="tour-title">{step.title}</h2>
        <p class="tour-copy">{step.body}</p>

        <ul class="tour-highlights">
          {step.highlights.map((item) => (
            <li key={item.label} class="tour-highlight-chip">
              <Icon name={item.icon} size={13} />
              <span>{item.label}</span>
            </li>
          ))}
        </ul>
      </div>

      <footer class="tour-foot">
        <div class="tour-dots" role="tablist" aria-label="Tour steps">
          {TOUR_STEPS.map((s, i) => (
            <button
              key={s.id}
              type="button"
              role="tab"
              aria-selected={i === index}
              aria-label={`Step ${i + 1}: ${s.eyebrow}`}
              class={`tour-dot ${i === index ? 'tour-dot-current' : ''}`}
              onClick={() => setIndex(i)}
            />
          ))}
        </div>
        <div class="tour-nav">
          {!isFirst && (
            <button type="button" class="button small ghost" onClick={() => setIndex((i) => Math.max(0, i - 1))}>
              Back
            </button>
          )}
          <button
            type="button"
            class="button small primary"
            data-action={isLast ? 'tour-finish' : 'tour-next'}
            onClick={() => {
              if (isLast) finish();
              else setIndex((i) => Math.min(TOUR_STEPS.length - 1, i + 1));
            }}
          >
            {primaryLabel}
          </button>
        </div>
      </footer>
    </Modal>
  );
}
