import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { call, errorText, recordCastTranscript, startPhoneDrop, stopPhoneDrop } from '../api';
import type { Chat } from '../hooks/useChat';
import type { LessonBuilds } from '../hooks/useLessonBuilds';
import { findTrailEntry, firstTrailEntry } from '../hooks/useTrail';
import { useVoiceInput } from '../hooks/useVoiceInput';
import { ReadAloud } from './ReadAloud';
import { speakText, spokenText, stopSpeech } from '../lib/speech';
import {
  ACCEPT,
  attachmentProblem,
  collectDroppedFiles,
  detectDeckCandidate,
  readFileText,
  toBase64,
} from '../lib/files';
import { CopyButton, Markdown } from '../lib/markdown';
import { learnerError } from '../lib/format';
import { DECK_STARTER_SLUG, GAME_STARTER_SLUG, LAB_STARTER_SLUG, SOLVE_STARTER_SLUG } from '../lib/starters';
import { type LiveTurn, splitBetHold, type ToolActivity, turnActive, unsavedWork } from '../lib/stream';
import { type MessageKey, t, tn, useLocale } from '../i18n';
import type {
  AttachmentRecord,
  ChatMessage,
  ExplainerDetail,
  InstallProgress,
  LessonBuild,
  PhoneDropSession,
  TrailEntry,
} from '../types';
import { hasIcon, Icon } from './Icons';
import { setPendingSourceInk, takePendingSourceInk, useSourceFocus, useStageFocus } from '../lib/stageFocus';
import { notify, Progress } from './ui';

interface Starter {
  key: MessageKey;
  /** A prompt the Steward left on the lesson: label and message in one. */
  text?: string;
  /** What is sent when it differs from the label. */
  prompt?: MessageKey;
  attach?: boolean;
  castDeckMode?: boolean;
  /** Opens this bundled lesson. */
  lesson?: string;
  review?: boolean;
  syllabus?: boolean;
}

/** What is worth offering depends on what the learner is looking at. */
export function startersFor(context: {
  explainer: boolean;
  cast: boolean;
  library: boolean;
  mode?: 'studio' | 'review' | 'graph';
  hint?: string;
  due?: number;
  /** No tutor running: only what works without one. */
  offline?: boolean;
  /** Bundled lessons still in the library. */
  lessons?: string[];
}): Starter[] {
  const due: Starter[] = (context.due ?? 0) > 0 ? [{ key: 'chat.starterDue', review: true }] : [];
  if (context.offline) {
    if (context.mode === 'review') return [];
    if (context.mode === 'graph') return due;
    const has = (slug: string) => context.lessons?.includes(slug) === true;
    return [
      ...(has(LAB_STARTER_SLUG) ? [{ key: 'chat.starterLab', lesson: LAB_STARTER_SLUG } as Starter] : []),
      ...(has(GAME_STARTER_SLUG) ? [{ key: 'chat.starterGame', lesson: GAME_STARTER_SLUG } as Starter] : []),
      ...(has(DECK_STARTER_SLUG) ? [{ key: 'chat.starterDeck', lesson: DECK_STARTER_SLUG } as Starter] : []),
      ...(has(SOLVE_STARTER_SLUG) ? [{ key: 'chat.starterSolve', lesson: SOLVE_STARTER_SLUG } as Starter] : []),
      ...due,
      { key: 'syllabus.import', syllabus: true },
    ];
  }
  if (context.mode === 'review') {
    return [
      { key: 'chat.starterReviewHook' },
      ...(context.library ? [{ key: 'chat.starterWeak' } as Starter] : []),
      { key: 'chat.starterReviewRepair' },
    ];
  }
  if (context.mode === 'graph') {
    return context.library
      ? [
          { key: 'chat.starterGraphNext' },
          { key: 'chat.starterGraphGaps' },
          { key: 'chat.starterGraphPath' },
        ]
      : [
          { key: 'chat.starterAttach', attach: true },
          { key: 'chat.starterLearn' },
        ];
  }
  if (context.explainer) {
    const warm: Starter[] = context.hint ? [{ key: 'chat.starterQuiz', text: context.hint }] : [];
    return [...warm, { key: 'chat.starterQuiz' }, { key: 'chat.starterCards' }, { key: 'chat.starterSimplify' }];
  }
  if (context.cast) {
    return [
      { key: 'chat.starterScreen', prompt: 'cast.askPrompt' },
      { key: 'chat.starterSlides', prompt: 'cast.deckPrompt', castDeckMode: true },
    ];
  }
  return [
    { key: 'chat.starterAttach', attach: true },
    ...(context.library ? [...due, { key: 'chat.starterWeak' } as Starter] : [{ key: 'chat.starterLearn' } as Starter]),
  ];
}

/** `/` at the very start of the composer lists these; each sends its sentence in the learner's language. */
export const SLASH_COMMANDS: { name: string; key: MessageKey; draft?: string }[] = [
  { name: 'check', key: 'chat.cmd.check' },
  { name: 'source', key: 'chat.cmd.source' },
  { name: 'simpler', key: 'chat.cmd.simpler' },
  { name: 'both-sides', key: 'chat.cmd.bothSides' },
  { name: 'game', key: 'chat.cmd.game' },
  { name: 'quiz', key: 'chat.cmd.quiz' },
  { name: 'cards', key: 'chat.cmd.cards' },
  // Sent as the command itself: it is what loads the skill in every language.
  { name: 'teach-back', key: 'chat.cmd.teachBack', draft: '/teach-back ' },
];

/** The commands matching a draft that is only `/word`, else none. */
export function slashMatches(draft: string): typeof SLASH_COMMANDS {
  const m = /^\/([a-z-]*)$/i.exec(draft);
  return m ? SLASH_COMMANDS.filter((c) => c.name.startsWith(m[1].toLowerCase())) : [];
}

const TOOLS = new Set([
  'make',
  'create_subject',
  'inspect_attachment',
  'organize_library',
  'link_concepts',
  'search_library',
  'get_explainer',
  'read_conversation',
  'search_conversations',
  'log_mastery',
  'save_learner_profile',
  'express',
  'record',
]);

const MAKE_KINDS = new Set([
  'lesson',
  'explainer',
  'slideshow',
  'notebook',
  'quiz',
  'test',
  'flashcards',
  'cheatsheet',
]);

export const runningLabel = (
  toolOrName: string | Pick<ToolActivity, 'name' | 'kind'>,
  kind?: string,
): string => {
  const name = typeof toolOrName === 'string' ? toolOrName : toolOrName.name;
  const resolvedKind = typeof toolOrName === 'string' ? kind : toolOrName.kind;
  if (name === 'make') {
    const k = resolvedKind && MAKE_KINDS.has(resolvedKind) ? resolvedKind : 'lesson';
    return t(`chat.tool.make.${k}` as MessageKey);
  }
  return TOOLS.has(name) ? t(`chat.tool.${name}` as MessageKey) : t('chat.toolRunning');
};

function Thinking({ text, live }: { text: string; live: boolean }) {
  return (
    <details class={`thinking ${live ? 'live' : ''}`}>
      <summary>
        <Icon name="chevron" size={13} class="twist" />
        {live ? t('chat.thinking') : t('chat.reasoning')}
      </summary>
      <div>{text}</div>
    </details>
  );
}

function ToolPill({
  tool,
  entry,
  isFirst,
  onOpen,
}: {
  tool: ToolActivity;
  entry?: TrailEntry;
  isFirst?: boolean;
  onOpen: (id: string, version?: number) => void;
}) {
  if (tool.explainerId && !tool.running && entry) {
    const iconName = hasIcon(entry.kind) ? entry.kind : 'explainer';
    const label = t(isFirst ? 'trail.made' : 'trail.updated', { title: entry.title });
    const version = entry.version === entry.currentVersion ? undefined : entry.version;
    return (
      <button
        type="button"
        class="tool-pill ok"
        onClick={() => onOpen(tool.explainerId!, version)}
        title={t('chat.openCanvas')}
      >
        <Icon name={iconName} size={13} />
        <span>{label}</span>
        <Icon name="chevron" size={13} />
      </button>
    );
  }
  const label = tool.running ? runningLabel(tool) : tool.summary || t('chat.toolRunning');
  const className = `tool-pill ${tool.running ? 'running' : 'ok'}`;
  const icon = <Icon name={tool.running ? 'tool' : 'check'} size={13} />;
  if (tool.explainerId && !tool.running) {
    return (
      <button type="button" class={className} onClick={() => onOpen(tool.explainerId!)} title={t('chat.openCanvas')}>
        {icon}
        <span>{label}</span>
        <Icon name="chevron" size={13} />
      </button>
    );
  }
  return (
    <div class={className}>
      {icon}
      <span>{label}</span>
    </div>
  );
}

const buildLabel = (build: LessonBuild): string => {
  const title = build.title;
  switch (build.state) {
    case 'queued':
      return t('build.next', { title });
    case 'saving':
      return t('build.checking');
    case 'building':
      if (build.phase === 'researching') return t('build.researching');
      return build.phase === 'checking' ? t('build.checking') : t('build.running', { title });
    case 'done':
      return t(build.isUpdate ? 'trail.updated' : 'trail.made', { title });
    case 'failed':
      return t('build.failed', { title });
    case 'cancelled':
      return t('build.cancelled', { title });
  }
};

/** A background build's card. One outer node through every state, so it updates in place. */
function BuildPill({
  build,
  entry,
  builds,
  onOpen,
}: {
  build: LessonBuild;
  entry?: TrailEntry;
  builds: LessonBuilds;
  onOpen: (id: string, version?: number) => void;
}) {
  const done = build.state === 'done' && build.explainerId !== null;
  const working = build.state === 'building' || build.state === 'saving';
  const tone = done ? 'ok' : build.state === 'failed' ? 'failed' : working ? 'running' : '';
  const line = build.state === 'building' && build.phase === 'drafting' ? build.outline[build.outline.length - 1] : '';
  const icon = <Icon name={done ? (hasIcon(build.kind) ? build.kind : 'explainer') : working ? 'tool' : 'check'} size={13} />;
  const version = entry && entry.version !== entry.currentVersion ? entry.version : undefined;
  return (
    <div class={`tool-pill build-pill ${tone}`} data-build-id={build.id}>
      {done ? (
        <button type="button" onClick={() => onOpen(build.explainerId!, version)} title={t('chat.openCanvas')}>
          {icon}
          <span dir="auto">{buildLabel(build)}</span>
          <Icon name="chevron" size={13} />
        </button>
      ) : (
        <>
          {build.state === 'failed' ? <Icon name="alert" size={13} /> : working ? icon : null}
          <span dir="auto">{buildLabel(build)}</span>
          {line && (
            <span class="build-pill-line" dir="auto">
              {line}
            </span>
          )}
          {(build.state === 'queued' || build.state === 'building') && (
            <button type="button" class="build-pill-action" onClick={() => builds.cancel(build.id)}>
              {t('common.cancel')}
            </button>
          )}
          {build.state === 'failed' && build.retryable && (
            <button type="button" class="build-pill-action" onClick={() => builds.retry(build.id)}>
              {t('common.tryAgain')}
            </button>
          )}
        </>
      )}
    </div>
  );
}

/** Internal skill loading, lesson planning, and stage navigation are never surfaced as chat pills. */
const HIDDEN_TOOLS = new Set(['load_skill', 'plan', 'show']);

/** Lookups and bookkeeping the learner never asked to see: only their running state shows. */
const PLUMBING = new Set(['search_library', 'get_explainer', 'read_conversation', 'search_conversations', 'log_mastery', 'save_learner_profile', 'inspect_attachment', 'create_subject']);

/** A `make` folded into a build that already has its card: it saved nothing and names nothing. */
const foldedMake = (tool: ToolActivity) => tool.name === 'make' && !tool.build && !tool.explainerId && !tool.summary.trim();

/** Failed or hidden calls never show as pills: their detail is for the model, which may still retry. */
const shown = (tool: ToolActivity) =>
  !HIDDEN_TOOLS.has(tool.name) && (tool.running || (tool.ok && !PLUMBING.has(tool.name) && !foldedMake(tool)));

function Unsaved({ tools, onRetry }: { tools: ToolActivity[]; onRetry?: () => void }) {
  const kind = unsavedWork(tools);
  if (!kind) return null;
  return (
    <div class="notice bad" role="alert">
      <Icon name="alert" />
      <p>{t(kind === 'lesson' ? 'chat.lessonFailed' : 'chat.stepFailed')}</p>
      {onRetry && (
        <button type="button" class="button" onClick={onRetry}>
          {t('common.tryAgain')}
        </button>
      )}
    </div>
  );
}

function Chip({
  record,
  filename,
  onOpen,
  onRemove,
}: {
  record: AttachmentRecord | null;
  filename: string;
  onOpen?: (attachmentId: string) => void;
  onRemove?: () => void;
}) {
  const body = (
    <>
      <Icon name="file" size={13} />
      <span class="ellipsis">{filename}</span>
      {record?.pageCount ? <span class="chip-meta">{tn('count.page', record.pageCount)}</span> : null}
      {!record && <span class="chip-meta">{t('chat.reading')}</span>}
    </>
  );
  return (
    <span class={`chip ${record ? '' : 'uploading'}`}>
      {record && onOpen ? (
        <button type="button" class="chip-open" title={t('source.open', { name: filename })} onClick={() => onOpen(record.id)}>
          {body}
        </button>
      ) : (
        body
      )}
      {onRemove && (
        <button type="button" aria-label={t('chat.remove', { name: filename })} onClick={onRemove}>
          <Icon name="close" size={12} />
        </button>
      )}
    </span>
  );
}

function Message({
  message,
  trail,
  onOpen,
  tutorName,
  onRetry,
  onOpenAttachment,
  betHoldActive,
  onRevealBetGate,
  builds,
}: {
  builds?: LessonBuilds;
  message: ChatMessage;
  trail?: TrailEntry[];
  onOpenAttachment?: (attachmentId: string) => void;
  onOpen: (id: string, version?: number) => void;
  tutorName: string;
  /** Only the newest reply can be asked for again. */
  onRetry?: () => void;
  betHoldActive?: boolean;
  onRevealBetGate?: () => void;
}) {
  if (message.role === 'user') {
    return (
      <article class="msg msg-user" data-message-id={message.id} aria-label={t('chat.you')}>
        {message.attachments.length > 0 && (
          <div class="chips">
            {message.attachments.map((a) => (
              <Chip key={a.id} record={a} filename={a.filename} onOpen={onOpenAttachment} />
            ))}
          </div>
        )}
        <p dir="auto">{message.content}</p>
      </article>
    );
  }
  if (message.role !== 'assistant') return null;
  const tools = message.toolCalls.map((t) => ({ ...t, running: false }));
  const orderedTrail = trail && trail.length > 1 ? [...trail].sort((a, b) => a.seq - b.seq) : trail;
  const seenCounts = new Map<string, number>();
  const holdActive = Boolean(betHoldActive && message.content);
  const parts = holdActive ? splitBetHold(message.content) : null;
  const visibleText = parts ? parts.first : message.content;
  return (
    <article class="msg msg-tutor" data-message-id={message.id} aria-label={tutorName}>
      {message.reasoning && <Thinking text={message.reasoning} live={false} />}
      {tools.filter(shown).map((tool) => {
        let entry: TrailEntry | undefined;
        let isFirst = false;
        const build = tool.build ? builds?.byId[tool.build] : undefined;
        const made = build ? build.explainerId : tool.explainerId;
        if (made && orderedTrail && orderedTrail.length > 0) {
          const nth = seenCounts.get(made) ?? 0;
          seenCounts.set(made, nth + 1);
          entry = findTrailEntry(orderedTrail, message.id, made, nth);
          if (entry) isFirst = firstTrailEntry(orderedTrail, entry.explainerId) === entry;
        }
        if (build) return <BuildPill key={tool.id} build={build} entry={entry} builds={builds!} onOpen={onOpen} />;
        return <ToolPill key={tool.id} tool={tool} entry={entry} isFirst={isFirst} onOpen={onOpen} />;
      })}
      <Markdown text={visibleText} copyable onOpen={onOpen} />
      {parts && parts.rest && (
        <button
          type="button"
          class="button small stage-bet-hold"
          onClick={() => onRevealBetGate?.()}
        >
          {t('chat.betHoldReveal')}
        </button>
      )}
      {visibleText && <CopyButton text={visibleText} class="msg-copy" />}
      {visibleText && <ReadAloud text={visibleText} class="copy-btn read-aloud" />}
      <Unsaved tools={tools} onRetry={onRetry} />
    </article>
  );
}

function useQuiet(deps: readonly unknown[], delayMs: number): boolean {
  const [quiet, setQuiet] = useState(false);
  useEffect(() => {
    setQuiet(false);
    const id = setTimeout(() => setQuiet(true), delayMs);
    return () => clearTimeout(id);
  }, deps);
  return quiet;
}

function Live({
  turn,
  onOpen,
  tutorName,
  onRetry,
  onRevealBetGate,
  builds,
}: {
  builds?: LessonBuilds;
  turn: LiveTurn;
  onOpen: (id: string, version?: number) => void;
  tutorName: string;
  onRetry: () => void;
  onRevealBetGate?: () => void;
}) {
  const active = turnActive(turn);
  const quiet = useQuiet([turn.text.length, turn.thinking.length, turn.tools, turn.stageOps?.length, turn.draft], 1000);
  const startedAtRef = useRef(performance.now());
  const [elapsed, setElapsed] = useState(0);
  useEffect(() => {
    if (!active) {
      setElapsed(0);
      return;
    }
    startedAtRef.current = performance.now();
    setElapsed(0);
    const id = setInterval(() => {
      setElapsed(Math.max(0, Math.floor((performance.now() - startedAtRef.current) / 1000)));
    }, 1000);
    return () => clearInterval(id);
  }, [active]);

  const holdActive = Boolean(turn.betGateActive && !turn.betGateRevealed && turn.text);
  const parts = holdActive ? splitBetHold(turn.text) : null;
  const showWaiting =
    active &&
    !turn.tools.some((t) => t.running) &&
    ((!turn.text && !turn.thinking && !(turn.stageOps?.length)) || quiet);
  return (
    <article class="msg msg-tutor" aria-label={tutorName} aria-busy={active}>
      {turn.thinking && <Thinking text={turn.thinking} live={active && !turn.text} />}
      {turn.tools.filter(shown).map((t) => {
        const build = t.build ? builds?.byId[t.build] : undefined;
        return build ? (
          <BuildPill key={t.id} build={build} builds={builds!} onOpen={onOpen} />
        ) : (
          <ToolPill key={t.id} tool={t} onOpen={onOpen} />
        );
      })}
      {turn.text && (
        <>
          <Markdown text={parts ? parts.first : turn.text} copyable onOpen={onOpen} streaming={active} />
          {parts && parts.rest && (
            <button
              type="button"
              class="button small stage-bet-hold"
              onClick={() => onRevealBetGate?.()}
            >
              {t('chat.betHoldReveal')}
            </button>
          )}
        </>
      )}
      {showWaiting && (
        <p class="chat-waiting">
          <span />
          <span />
          <span />
          {elapsed >= 10 && (
            <time class="chat-waiting-elapsed" dir="ltr">
              {`${Math.floor(elapsed / 60)}:${String(elapsed % 60).padStart(2, '0')}`}
            </time>
          )}
        </p>
      )}
      {/* An errored turn already carries its own Try again below. */}
      {!active && turn.status !== 'error' && <Unsaved tools={turn.tools} onRetry={onRetry} />}
      {turn.status === 'stopped' && <p class="turn-note">{t('chat.stopped')}</p>}
    </article>
  );
}

export interface ChatPaneProps {
  chat: Chat;
  /** Lessons being written behind this chat. */
  lessonBuilds?: LessonBuilds;
  aiReady: boolean;
  /** What to call the tutor in copy: the loaded model's family, or `Tutor`. */
  tutorName: string;
  mode?: 'studio' | 'review' | 'graph';
  activeExplainer: { id: string; title: string; hint?: string; originChatId?: string } | null;
  /** A saved turn to scroll to and highlight once its chat is on screen. */
  jumpToMessageId?: string;
  onJumped?: () => void;
  /** Set after a jump to a lesson's original chat: the way back. */
  returnTo?: { title: string; onBack: () => void; onDismiss: () => void };
  /** Used when no lesson is on the Stage (e.g. reviewing flashcards in ReviewDeck). */
  fallbackExplainerId?: string;
  trail?: TrailEntry[];
  onOpenExplainer: (id: string, version?: number) => void;
  /** Opens one of the learner's files on the Stage. */
  onOpenAttachment?: (attachmentId: string) => void;
  /** Absent while Kiosk Mode is locked: the engine is not the learner's to configure. */
  onSetupAi?: () => void;
  /** One tap installs and starts the Mac's matched model; `progress` is its live state. */
  oneTap?: { model: string; busy: boolean; progress: InstallProgress | null; run: () => void };
  /** Deep Reasoning: the model thinks before answering. Quick (off) answers sooner. */
  thinking: boolean;
  onThinking: (on: boolean) => void;
  /** True when the on-device `agy` CLI is selected as the active tutor engine. */
  agyActive?: boolean;
  /** True when `agy` is selected while Strict Offline Mode is enabled. */
  agyOfflineBlocked?: boolean;
  /** True when the LAN Cast receiver is running so dictated questions also feed Sight. */
  castActive?: boolean;
  /** The screen the tutor sees through Cast, when one is connected. */
  castDevice?: string | null;
  /** Nothing in the library yet: "weakest topics" would be an empty promise. */
  libraryEmpty?: boolean;
  /** Flashcards due now; offers a review starter. */
  dueCount?: number;
  onReview?: () => void;
  onSyllabus?: () => void;
  /** Bundled lessons still in the library, offered while no tutor is running. */
  offlineLessons?: string[];
  /** False only in Exam Kiosk Mode when external wireless transfers are disallowed. */
  phoneAttachAllowed?: boolean;
  /** Incremented when a PhoneDrop attachment auto-sends so the QR popover closes immediately. */
  phoneDropCloseSeq?: number;
  /** Incremented by the Cmd+K launcher to toggle voice input without duplicating mic state. */
  voiceToggleSeq?: number;
  /** Reports active mic listening state to shell launchers such as Cmd+K. */
  onVoiceListeningChange?: (listening: boolean) => void;
  /** Jumps straight into ReviewDeck or Library after importing a dropped `.apkg` / `.tsv` / `.csv` deck. */
  onImportedDeck?: (deck: ExplainerDetail) => void;
}

export function ChatPane(props: ChatPaneProps) {
  const { chat } = props;
  const locale = useLocale();
  // "Ask without this lesson" lasts for one question; opening another lesson links it again.
  const [unlinked, setUnlinked] = useState<string | null>(null);
  const [away, setAway] = useState(false);
  const activeExplainer = props.activeExplainer && props.activeExplainer.id !== unlinked ? props.activeExplainer : null;
  const [dragging, setDragging] = useState(false);
  const [detectedDecks, setDetectedDecks] = useState<
    { key: string; file: File; format: 'apkg' | 'tsv' | 'csv'; cardCount?: number; importing?: boolean }[]
  >([]);
  const [attachMenu, setAttachMenu] = useState<'closed' | 'menu' | 'phone'>('closed');
  const [phoneSession, setPhoneSession] = useState<PhoneDropSession | null>(null);
  const attachMenuRef = useRef(attachMenu);
  attachMenuRef.current = attachMenu;
  const attachWrap = useRef<HTMLSpanElement>(null);
  const phoneDropActive = useRef(false);
  const scroller = useRef<HTMLDivElement>(null);
  const picker = useRef<HTMLInputElement>(null);
  const input = useRef<HTMLTextAreaElement>(null);

  const closeAttachMenu = useCallback(() => {
    setAttachMenu('closed');
    setPhoneSession(null);
    if (phoneDropActive.current) {
      phoneDropActive.current = false;
      void Promise.resolve(stopPhoneDrop()).catch(() => {});
    }
  }, []);

  useEffect(() => {
    if (props.phoneDropCloseSeq && attachMenuRef.current === 'phone') {
      closeAttachMenu();
    }
  }, [props.phoneDropCloseSeq, closeAttachMenu]);

  useEffect(() => {
    if (attachMenu === 'closed') return;
    const onPointerDown = (e: PointerEvent) => {
      if (attachWrap.current && !attachWrap.current.contains(e.target as Node)) {
        closeAttachMenu();
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        closeAttachMenu();
      }
    };
    document.addEventListener('pointerdown', onPointerDown);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [attachMenu]);

  useEffect(
    () => () => {
      if (phoneDropActive.current) {
        phoneDropActive.current = false;
        void Promise.resolve(stopPhoneDrop()).catch(() => {});
      }
    },
    [],
  );

  const openPhoneDrop = async () => {
    setAttachMenu('phone');
    setPhoneSession(null);
    try {
      const session = await startPhoneDrop(chat.activeId);
      phoneDropActive.current = true;
      setPhoneSession(session);
    } catch (error) {
      closeAttachMenu();
      notify(errorText(error), 'bad');
    }
  };
  const draftRef = useRef(chat.draft);
  draftRef.current = chat.draft;
  const messagesRef = useRef(chat.messages);
  messagesRef.current = chat.messages;
  const pinned = useRef(true);
  // While a jump scrolls, following the newest message would cancel it.
  const jumpingUntil = useRef(0);
  const busy = turnActive(chat.turn);
  const uploading = chat.attachments.some((a) => !a.record);
  const hasInput = chat.draft.trim() !== '' || chat.attachments.length > 0;
  const canSend = !busy && !uploading && hasInput;
  const canQueue = busy && !uploading && hasInput;

  const [replySpeaking, setReplySpeaking] = useState(false);
  const replySpeakingRef = useRef(false);
  replySpeakingRef.current = replySpeaking;
  const voiceSubmitTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const voiceDraftRef = useRef('');
  const speakNextReplyRef = useRef(false);
  const baselineAssistantIdRef = useRef<string | null>(null);
  const voiceStopRef = useRef<() => void>(() => {});
  const uploadingRef = useRef(uploading);
  uploadingRef.current = uploading;
  const activeExplainerRef = useRef(activeExplainer);
  activeExplainerRef.current = activeExplainer;
  const fallbackExplainerIdRef = useRef(props.fallbackExplainerId);
  fallbackExplainerIdRef.current = props.fallbackExplainerId;

  const clearVoiceSubmitTimer = useCallback(() => {
    if (voiceSubmitTimerRef.current !== null) {
      clearTimeout(voiceSubmitTimerRef.current);
      voiceSubmitTimerRef.current = null;
    }
  }, []);

  const cancelVoiceSpeech = useCallback(() => {
    clearVoiceSubmitTimer();
    voiceDraftRef.current = '';
    speakNextReplyRef.current = false;
    if (replySpeakingRef.current) {
      replySpeakingRef.current = false;
      setReplySpeaking(false);
      void stopSpeech();
    }
  }, [clearVoiceSubmitTimer]);

  const speakTutorReply = useCallback(
    (text: string) => {
      if (!spokenText(text)) return;
      replySpeakingRef.current = true;
      setReplySpeaking(true);
      void speakText(text, {
        lang: locale,
        onEnd: () => {
          replySpeakingRef.current = false;
          setReplySpeaking(false);
        },
        onCancel: () => {
          replySpeakingRef.current = false;
          setReplySpeaking(false);
        },
      }).then((started) => {
        if (!started) {
          replySpeakingRef.current = false;
          setReplySpeaking(false);
        }
      });
    },
    [locale],
  );

  // Follow the stream unless the student has scrolled up to read.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (el && pinned.current && Date.now() >= jumpingUntil.current) el.scrollTop = el.scrollHeight;
  });
  useEffect(() => {
    pinned.current = true;
    setAway(false);
  }, [chat.activeId]);
  useEffect(() => {
    const id = props.jumpToMessageId;
    if (!id) return;
    const turn = [...(scroller.current?.querySelectorAll<HTMLElement>('[data-message-id]') ?? [])].find(
      (node) => node.dataset.messageId === id,
    );
    if (!turn) return;
    pinned.current = false;
    jumpingUntil.current = Date.now() + 1800;
    const still = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;
    // A turn taller than the pane is read from its first line.
    const block = turn.offsetHeight > (scroller.current?.clientHeight ?? 0) ? 'start' : 'center';
    turn.scrollIntoView({ behavior: still ? 'auto' : 'smooth', block: turn.offsetHeight ? block : 'center' });
    turn.classList.add('msg-flash');
    setTimeout(() => turn.classList.remove('msg-flash'), 1800);
    props.onJumped?.();
  }, [props.jumpToMessageId, chat.messages]);
  useEffect(() => {
    if (chat.focusRequest) input.current?.focus();
  }, [chat.focusRequest]);
  useLayoutEffect(() => {
    const el = input.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight + 2, 180)}px`;
  }, [chat.draft]);

  const stageFocus = useStageFocus();
  const stageNow = activeExplainer && stageFocus?.explainerId === activeExplainer.id ? stageFocus : null;
  const fromEarlierChat = !!activeExplainer?.originChatId && activeExplainer.originChatId !== chat.activeId;
  const stageAt = stageNow?.slide
    ? t('chat.stageSlide', { n: stageNow.slide })
    : stageNow?.step
      ? t('chat.stageStep', { n: stageNow.step })
      : null;
  // The same "ask without this" rule as a lesson: the × holds until another file or page shows.
  const sourceNow = useSourceFocus();
  const sourceKey = sourceNow && `${sourceNow.attachmentId}:${sourceNow.page}`;
  const source = sourceKey === unlinked ? null : sourceNow;
  const sourcePage = source ? { attachmentId: source.attachmentId, page: source.page } : undefined;
  const sourcePageRef = useRef(sourcePage);
  sourcePageRef.current = sourcePage;

  const voice = useVoiceInput({
    lang: locale,
    onTranscript: (text, isFinal, startedAtMs, endedAtMs) => {
      if (!isFinal) {
        if (text.trim()) clearVoiceSubmitTimer();
        return;
      }
      const clean = text.trim();
      if (!clean) return;
      const cur = (voiceDraftRef.current || draftRef.current).trim();
      const next = cur ? `${cur} ${clean}` : clean;
      voiceDraftRef.current = next;
      chat.setDraft(next);
      if (props.castActive) {
        void recordCastTranscript({
          text: clean,
          source: 'local_mic',
          isFinal: true,
          startedAtMs,
          endedAtMs,
        }).catch(() => {});
      }
      clearVoiceSubmitTimer();
      voiceSubmitTimerRef.current = setTimeout(() => {
        voiceSubmitTimerRef.current = null;
        const prompt = draftRef.current.trim() || voiceDraftRef.current.trim();
        voiceDraftRef.current = '';
        if (!prompt || uploadingRef.current) return;
        voiceStopRef.current();
        const lastAssistant = [...messagesRef.current].reverse().find((m) => m.role === 'assistant');
        baselineAssistantIdRef.current = lastAssistant?.id ?? null;
        speakNextReplyRef.current = true;
        pinned.current = true;
        void chat.send(prompt, {
          activeExplainerId: activeExplainerRef.current?.id ?? fallbackExplainerIdRef.current,
          fromComposer: true,
          sourcePage: sourcePageRef.current,
          ink: sourcePageRef.current
            ? takePendingSourceInk(sourcePageRef.current.attachmentId, sourcePageRef.current.page)
            : undefined,
        });
        setUnlinked(null);
      }, 1000);
    },
    onError: () => {
      clearVoiceSubmitTimer();
      voiceDraftRef.current = '';
      notify(t('chat.micDenied'), 'bad');
    },
  });
  voiceStopRef.current = voice.stop;

  const voiceToggleRef = useRef(voice.toggle);
  voiceToggleRef.current = voice.toggle;
  const voiceSupportedRef = useRef(voice.supported);
  voiceSupportedRef.current = voice.supported;
  const lastVoiceSeqRef = useRef(props.voiceToggleSeq ?? 0);
  useEffect(() => {
    const seq = props.voiceToggleSeq ?? 0;
    if (seq > lastVoiceSeqRef.current) {
      lastVoiceSeqRef.current = seq;
      if (voiceSupportedRef.current) voiceToggleRef.current();
      else notify(t('chat.micUnavailable'), 'bad');
    }
  }, [props.voiceToggleSeq]);

  const onVoiceListeningChangeRef = useRef(props.onVoiceListeningChange);
  onVoiceListeningChangeRef.current = props.onVoiceListeningChange;
  useEffect(() => {
    onVoiceListeningChangeRef.current?.(voice.listening);
  }, [voice.listening]);

  useEffect(() => {
    if (!speakNextReplyRef.current) return;
    const status = chat.turn?.status;
    if (status === 'stopped' || status === 'error') {
      speakNextReplyRef.current = false;
      return;
    }
    if (status === 'done') {
      const reply = chat.turn?.text?.trim();
      speakNextReplyRef.current = false;
      if (reply) speakTutorReply(reply);
      return;
    }
    if (!turnActive(chat.turn)) {
      const last = chat.messages[chat.messages.length - 1];
      if (last?.role === 'assistant' && last.id !== baselineAssistantIdRef.current && last.content.trim()) {
        speakNextReplyRef.current = false;
        speakTutorReply(last.content);
      }
    }
  }, [chat.turn?.status, chat.turn?.text, chat.messages, speakTutorReply]);

  useEffect(() => () => cancelVoiceSpeech(), [chat.activeId, cancelVoiceSpeech]);

  const slash = slashMatches(chat.draft);
  const [slashAt, setSlashAt] = useState(0);
  useEffect(() => setSlashAt(0), [chat.draft]);
  const chooseSlash = (command: (typeof SLASH_COMMANDS)[number]) => {
    chat.setDraft(command.draft ?? t(command.key));
    input.current?.focus();
  };

  const submit = () => {
    if (!canSend && !canQueue) return;
    clearVoiceSubmitTimer();
    voiceDraftRef.current = '';
    pinned.current = true;
    void chat.send(chat.draft, {
      activeExplainerId: activeExplainer?.id ?? props.fallbackExplainerId,
      fromComposer: true,
      sourcePage,
      ink: sourcePage ? takePendingSourceInk(sourcePage.attachmentId, sourcePage.page) : undefined,
    });
    setUnlinked(null);
  };

  const jumpToLatest = () => {
    const el = scroller.current;
    if (!el) return;
    pinned.current = true;
    setAway(false);
    el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' });
  };

  const lastAsked = () => [...chat.messages].reverse().find((m) => m.role === 'user')?.content;
  const startWith = (starter: Starter) => {
    if (starter.attach) return picker.current?.click();
    if (starter.lesson) return props.onOpenExplainer(starter.lesson);
    if (starter.review) return props.onReview?.();
    if (starter.syllabus) return props.onSyllabus?.();
    const prompt = starter.text ?? t(starter.prompt ?? starter.key);
    if (props.aiReady && !busy) {
      void chat.send(prompt, {
        activeExplainerId: activeExplainer?.id ?? props.fallbackExplainerId,
        castDeckMode: starter.castDeckMode,
      });
    }
    else chat.prefill(prompt);
  };

  // Builds no reply on screen holds: a follow-up, or one whose reply was never saved.
  const referenced = new Set(
    [...chat.messages.flatMap((m) => m.toolCalls), ...(chat.turn?.tools ?? [])].map((c) => c.build),
  );
  const loose = (props.lessonBuilds?.current ?? []).filter(
    (b) => !referenced.has(b.id) && !(busy && b.state === 'queued' && b.messageId === null),
  );
  const empty = chat.messages.length === 0 && !chat.turn && loose.length === 0;

  const handleIncomingFiles = useCallback(
    async (files: Iterable<File>) => {
      const regular: File[] = [];
      for (const file of files) {
        if (/\.apkg$/i.test(file.name)) {
          const problem = attachmentProblem(file);
          if (problem) {
            notify(problem, 'bad');
            continue;
          }
          const hit = detectDeckCandidate(file);
          if (hit) {
            setDetectedDecks((all) => [...all, { key: crypto.randomUUID(), file, format: hit.format }]);
            continue;
          }
        } else if (/\.(tsv|csv)$/i.test(file.name) && file.size > 0 && file.size <= 2 * 1024 * 1024) {
          const problem = attachmentProblem(file);
          if (problem) {
            notify(problem, 'bad');
            continue;
          }
          try {
            const text = await readFileText(file);
            const hit = detectDeckCandidate(file, text);
            if (hit) {
              setDetectedDecks((all) => [
                ...all,
                { key: crypto.randomUUID(), file, format: hit.format, cardCount: hit.cardCount },
              ]);
              continue;
            }
          } catch {
            // Fall back to regular file attachment if reading fails.
          }
        }
        regular.push(file);
      }
      if (regular.length > 0) void chat.addFiles(regular);
    },
    [chat],
  );

  const importDetectedDeck = async (item: { key: string; file: File; format: 'apkg' | 'tsv' | 'csv' }) => {
    setDetectedDecks((all) => all.map((d) => (d.key === item.key ? { ...d, importing: true } : d)));
    try {
      const detail = await call<ExplainerDetail>('import_flashcard_deck', {
        filename: item.file.name,
        dataBase64: await toBase64(item.file),
      });
      setDetectedDecks((all) => all.filter((d) => d.key !== item.key));
      notify(t('deck.imported', { title: detail.title, cards: tn('count.card', detail.flashcards.length) }));
      props.onImportedDeck?.(detail);
    } catch (error) {
      setDetectedDecks((all) => all.map((d) => (d.key === item.key ? { ...d, importing: false } : d)));
      notify(errorText(error), 'bad');
    }
  };

  return (
    <section
      class={`chat ${dragging ? 'dragging' : ''}`}
      aria-label={t('chat.label')}
      onDragOver={(e) => {
        if (!e.dataTransfer?.types.includes('Files')) return;
        e.preventDefault();
        setDragging(true);
      }}
      onDragLeave={(e) => !e.currentTarget.contains(e.relatedTarget as Node | null) && setDragging(false)}
      onDrop={(e) => {
        e.preventDefault();
        setDragging(false);
        const dt = e.dataTransfer;
        if (!dt) return;
        const hasEntries =
          dt.items &&
          Array.from(dt.items).some(
            (item) => typeof (item as DataTransferItem & { webkitGetAsEntry?: unknown }).webkitGetAsEntry === 'function',
          );
        if (!hasEntries) {
          if (dt.files.length) void handleIncomingFiles(Array.from(dt.files));
          return;
        }
        void collectDroppedFiles(dt).then(({ files, emptyDirs }) => {
          if (files.length) void handleIncomingFiles(files);
          else if (emptyDirs.length) notify(t('file.unsupported', { file: emptyDirs[0] }), 'bad');
        });
      }}
    >
      {props.returnTo && (
        <div class="chat-return">
          <button type="button" class="chat-return-back" onClick={props.returnTo.onBack}>
            <Icon name="chevron" size={13} />
            <span class="ellipsis" dir="auto">
              {t('chat.backTo', { title: props.returnTo.title })}
            </span>
          </button>
          <button
            type="button"
            class="context-clear"
            aria-label={t('common.dismiss')}
            title={t('common.dismiss')}
            onClick={props.returnTo.onDismiss}
          >
            <Icon name="close" size={11} />
          </button>
        </div>
      )}
      <div
        class="chat-scroll"
        ref={scroller}
        onScroll={(e) => {
          const el = e.currentTarget;
          pinned.current = el.scrollHeight - el.scrollTop - el.clientHeight < 60;
          setAway(!pinned.current);
        }}
      >
        {empty ? (
          <div class="chat-empty">
            <h1>{t('chat.emptyTitle')}</h1>
            <ul>
              {startersFor({ explainer: activeExplainer !== null, cast: props.castActive === true, library: !props.libraryEmpty, mode: props.mode, hint: activeExplainer?.hint, due: props.dueCount, offline: !props.aiReady, lessons: props.offlineLessons }).map((starter) => (
                <li key={starter.text ?? starter.key}>
                  <button type="button" onClick={() => startWith(starter)}>
                    <Icon name={starter.attach ? 'attach' : starter.review ? 'flashcards' : starter.syllabus ? 'library' : 'spark'} />
                    <span>{starter.text ?? t(starter.key)}</span>
                  </button>
                </li>
              ))}
            </ul>
          </div>
        ) : (
          <div class="thread">
            {chat.messages.map((m, i) => (
              <Message
                key={m.id}
                message={m}
                trail={props.trail}
                builds={props.lessonBuilds}
                onOpen={props.onOpenExplainer}
                onOpenAttachment={props.onOpenAttachment}
                tutorName={props.tutorName}
                betHoldActive={chat.heldBetMessageId === m.id}
                onRevealBetGate={() => chat.revealBetGate?.()}
                onRetry={!chat.turn && i === chat.messages.length - 1 ? () => chat.retry(activeExplainer?.id, sourcePage) : undefined}
              />
            ))}
            {loose.map((b) => (
              <BuildPill key={b.id} build={b} builds={props.lessonBuilds!} onOpen={props.onOpenExplainer} />
            ))}
            {chat.turn && (chat.turn.status !== 'error' || chat.turn.text || chat.turn.thinking || chat.turn.tools.length > 0 || (chat.turn.stageOps?.length ?? 0) > 0) && (
              <Live
                builds={props.lessonBuilds}
                turn={chat.turn}
                onOpen={props.onOpenExplainer}
                tutorName={props.tutorName}
                onRetry={() => chat.retry(activeExplainer?.id, sourcePage)}
                onRevealBetGate={() => chat.revealBetGate?.()}
              />
            )}
            {chat.turn?.status === 'error' && (
              <div class="notice bad" role="alert">
                <Icon name="alert" />
                <p>
                  {t('chat.failed', { tutor: props.tutorName, error: learnerError(chat.turn.error) }).trim()}
                  {/model server returned HTTP 40[13]\b/.test(chat.turn.error ?? '') && <> {t('chat.omlxKeyHint')}</>}
                </p>
                <button type="button" class="button" onClick={() => chat.retry(activeExplainer?.id, sourcePage)}>
                  {t('common.tryAgain')}
                </button>
              </div>
            )}
          </div>
        )}
        {away && !empty && (
          <button type="button" class="jump-latest" aria-label={t('chat.jumpLatest')} title={t('chat.jumpLatest')} onClick={jumpToLatest}>
            ↓
          </button>
        )}
      </div>

      <div class="composer-wrap">
        {detectedDecks.map((deck) => (
          <div key={deck.key} class="notice setup deck-detect" role="status">
            <Icon name="flashcards" />
            <p>
              {deck.cardCount !== undefined
                ? t('deck.detectedCards', { file: deck.file.name, cards: tn('count.card', deck.cardCount) })
                : t('deck.detectedApkg', { file: deck.file.name })}
            </p>
            <button
              type="button"
              class="button primary small"
              disabled={deck.importing}
              onClick={() => void importDetectedDeck(deck)}
            >
              {t('deck.importStudy')}
            </button>
            {deck.format !== 'apkg' && (
              <button
                type="button"
                class="button ghost small"
                disabled={deck.importing}
                onClick={() => {
                  setDetectedDecks((all) => all.filter((d) => d.key !== deck.key));
                  void chat.addFiles([deck.file]);
                }}
              >
                {t('deck.attachInstead')}
              </button>
            )}
            <button
              type="button"
              class="context-clear"
              aria-label={t('common.dismiss')}
              disabled={deck.importing}
              onClick={() => setDetectedDecks((all) => all.filter((d) => d.key !== deck.key))}
            >
              <Icon name="close" size={12} />
            </button>
          </div>
        ))}
        {!props.aiReady &&
          (!empty || Boolean(props.oneTap) || Boolean(props.agyOfflineBlocked)) &&
          (props.onSetupAi ? (
            <button
              type="button"
              class="notice setup"
              disabled={props.oneTap?.busy}
              onClick={props.oneTap ? props.oneTap.run : props.onSetupAi}
            >
              <Icon name="cpu" />
              <p>
                {props.oneTap?.busy
                  ? props.oneTap.progress?.message || t('chat.settingUp', { model: props.oneTap.model })
                  : props.agyOfflineBlocked
                    ? t('engine.offlineBlocked')
                    : t('chat.aiDown')}
              </p>
              {props.oneTap?.busy ? (
                <Progress value={props.oneTap.progress?.percent ?? null} label={t('omlx.transfer')} />
              ) : (
                <strong>{props.oneTap ? t('chat.setUpModel', { model: props.oneTap.model }) : t('chat.setUp')}</strong>
              )}
            </button>
          ) : (
            <div class="notice" role="status">
              <Icon name="cpu" />
              <p>{props.agyOfflineBlocked ? t('engine.offlineBlocked') : t('chat.aiDown')}</p>
            </div>
          ))}
        {chat.queued && (
          <div class="queued-chip" role="status" aria-live="polite">
            <span class="ellipsis" dir="auto" title={chat.queued.text}>
              {t('chat.queued', { preview: chat.queued.text })}
            </span>
            <button
              type="button"
              class="context-clear"
              aria-label={t('chat.cancelQueued')}
              title={t('chat.cancelQueued')}
              onClick={() => {
                chat.cancelQueued?.();
                input.current?.focus();
              }}
            >
              <Icon name="close" size={11} />
            </button>
          </div>
        )}
        <form
          class="composer"
          onSubmit={(e) => {
            e.preventDefault();
            submit();
          }}
        >
          {chat.attachments.length > 0 && (
            <div class="chips">
              {chat.attachments.map((a) => (
                <Chip
                  key={a.key}
                  record={a.record}
                  filename={a.filename}
                  onOpen={props.onOpenAttachment}
                  onRemove={() => chat.removeAttachment(a.key)}
                />
              ))}
            </div>
          )}
          {source ? (
            <p class="composer-context">
              <Icon name="link" size={12} />
              <span class="ellipsis">
                {t('chat.askingAt', {
                  title: source.filename,
                  at: t(/\.pptx$/i.test(source.filename) ? 'chat.stageSlide' : 'chat.stagePage', { n: source.page }),
                })}
              </span>
              <button
                type="button"
                class="context-clear"
                aria-label={t('chat.unlink', { title: source.filename })}
                title={t('chat.unlink', { title: source.filename })}
                onClick={() => {
                  if (sourcePage) setPendingSourceInk(sourcePage.attachmentId, sourcePage.page, undefined);
                  setUnlinked(sourceKey);
                  input.current?.focus();
                }}
              >
                <Icon name="close" size={11} />
              </button>
            </p>
          ) : activeExplainer ? (
            <p class="composer-context">
              <Icon name="link" size={12} />
              {/* "from earlier chat" is the point of the line, so it wraps instead of being cut. */}
              <span class={fromEarlierChat ? 'context-wrap' : 'ellipsis'}>
                {fromEarlierChat
                  ? t('chat.viewingEarlier', { title: activeExplainer.title })
                  : stageAt
                    ? t('chat.askingAt', { title: activeExplainer.title, at: stageAt })
                    : t('chat.asking', { title: activeExplainer.title })}
              </span>
              <button
                type="button"
                class="context-clear"
                aria-label={t('chat.unlink', { title: activeExplainer.title })}
                title={t('chat.unlink', { title: activeExplainer.title })}
                onClick={() => {
                  setUnlinked(activeExplainer.id);
                  input.current?.focus();
                }}
              >
                <Icon name="close" size={11} />
              </button>
            </p>
          ) : (
            props.castActive &&
            props.castDevice &&
            !props.activeExplainer && (
              <p class="composer-context">
                <Icon name="cast" size={12} />
                <span class="ellipsis">{t('chat.watching', { device: props.castDevice })}</span>
              </p>
            )
          )}
          {voice.listening && voice.interim && (
            <p class="composer-context interim" aria-live="polite" dir="auto">
              <Icon name="mic" size={12} />
              <span>{voice.interim}</span>
            </p>
          )}
          {slash.length > 0 && (
            <div class="slash-menu" role="listbox" id="slash-menu">
              {slash.map((command, i) => (
                <button
                  key={command.name}
                  type="button"
                  role="option"
                  aria-selected={i === slashAt}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => chooseSlash(command)}
                >
                  <b>/{command.name}</b>
                  <span class="ellipsis">{t(command.key)}</span>
                </button>
              ))}
            </div>
          )}
          <textarea
            ref={input}
            data-control="chat-input"
            aria-controls={slash.length > 0 ? 'slash-menu' : undefined}
            rows={1}
            value={chat.draft}
            aria-label={t('chat.message', { tutor: props.tutorName })}
            placeholder={t('chat.placeholder')}
            dir="auto"
            onInput={(e) => {
              cancelVoiceSpeech();
              chat.setDraft(e.currentTarget.value);
            }}
            onKeyDown={(e) => {
              if (slash.length > 0 && !e.isComposing) {
                const move = e.key === 'ArrowDown' ? 1 : e.key === 'ArrowUp' ? -1 : 0;
                if (move) {
                  e.preventDefault();
                  setSlashAt((slashAt + move + slash.length) % slash.length);
                  return;
                }
                if ((e.key === 'Enter' && !e.shiftKey) || e.key === 'Tab') {
                  e.preventDefault();
                  chooseSlash(slash[slashAt] ?? slash[0]);
                  return;
                }
                if (e.key === 'Escape') {
                  e.preventDefault();
                  chat.setDraft('');
                  return;
                }
              }
              if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
                e.preventDefault();
                submit();
              } else if (e.key === 'Escape' && (busy || replySpeaking)) {
                // Stops the answer or spoken reply, and is not also taken as "leave focus mode".
                e.preventDefault();
                cancelVoiceSpeech();
                if (busy) void chat.stop();
              } else if (e.key === 'ArrowUp' && !chat.draft && !e.isComposing && !e.shiftKey && !e.metaKey && !e.altKey) {
                const last = lastAsked();
                if (last) {
                  e.preventDefault();
                  chat.setDraft(last);
                }
              }
            }}
            onPaste={(e) => {
              const files = Array.from(e.clipboardData?.files ?? []);
              if (!files.length) return;
              e.preventDefault();
              void handleIncomingFiles(files);
            }}
          />
          <div class="composer-bar">
            <input
              ref={picker}
              type="file"
              multiple
              hidden
              accept={ACCEPT}
              onChange={(e) => {
                void handleIncomingFiles(Array.from(e.currentTarget.files ?? []));
                e.currentTarget.value = '';
              }}
            />
            <span class="composer-tools">
              <span class="attach-anchor" ref={attachWrap}>
                <button
                  type="button"
                  class="button ghost"
                  aria-haspopup={props.phoneAttachAllowed !== false ? 'menu' : undefined}
                  aria-expanded={props.phoneAttachAllowed !== false ? attachMenu !== 'closed' : undefined}
                  onClick={() => {
                    if (props.phoneAttachAllowed === false) {
                      picker.current?.click();
                      return;
                    }
                    if (attachMenu !== 'closed') {
                      closeAttachMenu();
                    } else {
                      setAttachMenu('menu');
                    }
                  }}
                >
                  <Icon name="attach" />
                  {t('chat.attach')}
                </button>
                {attachMenu === 'menu' && (
                  <div class="attach-popover" role="menu">
                    <button
                      type="button"
                      role="menuitem"
                      class="attach-option"
                      onClick={() => {
                        closeAttachMenu();
                        picker.current?.click();
                      }}
                    >
                      <Icon name="attach" size={14} />
                      <span>{t('chat.attachFile')}</span>
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      class="attach-option"
                      onClick={() => {
                        void openPhoneDrop();
                      }}
                    >
                      <Icon name="cast" size={14} />
                      <span>{t('chat.attachPhone')}</span>
                    </button>
                  </div>
                )}
                {attachMenu === 'phone' && (
                  <div class="attach-popover attach-qr" role="dialog" aria-label={t('chat.attachPhone')}>
                    {phoneSession ? (
                      <>
                        <div class="attach-qr-svg" dangerouslySetInnerHTML={{ __html: phoneSession.qrSvg }} />
                        <p class="attach-qr-hint">{t('chat.attachPhoneHint')}</p>
                        <code class="attach-qr-url">{phoneSession.url}</code>
                      </>
                    ) : (
                      <p class="attach-qr-hint">…</p>
                    )}
                  </div>
                )}
              </span>
              <button
                type="button"
                class={`button ghost ${voice.listening ? 'mic-active' : ''}`}
                aria-pressed={voice.listening}
                disabled={!voice.supported}
                title={voice.supported ? (voice.listening ? t('chat.micStop') : t('chat.mic')) : t('chat.micUnavailable')}
                onClick={() => {
                  cancelVoiceSpeech();
                  voice.toggle();
                }}
              >
                <Icon name="mic" size={15} />
                {voice.listening ? t('chat.micStop') : t('chat.mic')}
              </button>
              {!props.agyActive && (
                <span class="segmented reasoning-toggle" role="group" aria-label={t('chat.reasoning')}>
                  <button
                    type="button"
                    aria-pressed={!props.thinking}
                    title={t('chat.quickTitle')}
                    onClick={() => props.onThinking(false)}
                  >
                    {t('chat.quick')}
                  </button>
                  <button
                    type="button"
                    aria-pressed={props.thinking}
                    title={t('chat.deepTitle')}
                    onClick={() => props.onThinking(true)}
                  >
                    {t('chat.deep')}
                  </button>
                </span>
              )}
            </span>
            {busy ? (
              <button
                type="button"
                class="button stop"
                disabled={chat.turn?.status === 'stopping'}
                onClick={() => {
                  cancelVoiceSpeech();
                  void chat.stop();
                }}
              >
                <Icon name="stop" size={14} />
                {chat.turn?.status === 'stopping' ? t('chat.stopping') : t('chat.stop')}
              </button>
            ) : (
              <>
                {replySpeaking && (
                  <button
                    type="button"
                    class="button stop"
                    aria-label={t('chat.stopSpeaking')}
                    title={t('chat.stopSpeaking')}
                    onClick={cancelVoiceSpeech}
                  >
                    <Icon name="stop" size={14} />
                    {t('chat.stop')}
                  </button>
                )}
                <button type="submit" class="button primary" data-control="chat-send" disabled={!canSend}>
                  <Icon name="send" size={14} />
                  {t('chat.send')}
                </button>
              </>
            )}
          </div>
        </form>
      </div>
      {dragging && (
        <div class="drop-veil" aria-hidden="true">
          <Icon name="attach" size={28} />
          <p>{t('chat.drop')}</p>
        </div>
      )}
    </section>
  );
}
