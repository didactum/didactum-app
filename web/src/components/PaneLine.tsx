import { useEffect, useRef, useState } from 'preact/hooks';
import { t } from '../i18n';
import type { Arrival } from '../lib/handover';
import type { LiveTurn } from '../lib/stream';
import type { LessonBuild } from '../types';
import { runningLabel } from './ChatPane';
import { IconButton } from './ui';

export type WorkItemsKey = 'questions' | 'cards' | 'slides';

export interface PaneWork {
  label: string;
  title?: string;
  last?: string;
  items: number;
  itemsKey?: WorkItemsKey;
  since: number;
  draftId?: string;
}

/** Single mapping from incoming artifact kind to progress copy and item counter. */
const WORK_KINDS: Record<string, { label: () => string; itemsKey?: WorkItemsKey }> = {
  lesson: { label: () => t('chat.tool.make.lesson') },
  explainer: { label: () => t('chat.tool.make.explainer') },
  cheatsheet: { label: () => t('chat.tool.make.cheatsheet') },
  notebook: { label: () => t('chat.tool.make.notebook') },
  lab: { label: () => t('chat.tool.make.explainer') },
  board: { label: () => t('chat.tool.make.lesson') },
  slideshow: { label: () => t('chat.tool.make.slideshow'), itemsKey: 'slides' },
  quiz: { label: () => t('chat.tool.make.quiz'), itemsKey: 'questions' },
  test: { label: () => t('chat.tool.make.test'), itemsKey: 'questions' },
  flashcards: { label: () => t('chat.tool.make.flashcards'), itemsKey: 'cards' },
  patch: { label: () => t('chat.tool.make.lesson') },
  plan: { label: () => t('chat.toolRunning') },
  working: { label: () => t('chat.toolRunning') },
};

/** Default kind when a tool call has not streamed an explicit `kind` field yet. */
const TOOL_DEFAULT_KIND: Record<string, string> = {
  make: 'lesson',
  plan: 'plan',
  working: 'working',
  create_explainer: 'lesson',
  create_slideshow: 'slideshow',
  create_quiz: 'quiz',
  create_flashcards: 'flashcards',
  patch_explainer: 'patch',
  express: 'board',
  record: 'lesson',
};

const PREP_TOOLS = new Set(['load_skill', 'plan']);

function isArtifactBuildTool(tool: string): boolean {
  return tool !== 'plan' && tool !== 'working' && tool in TOOL_DEFAULT_KIND;
}

function normalizeWorkKind(kind?: string): string | null {
  if (!kind) return null;
  const k = kind.trim().toLowerCase().replace(/[\s-]+/g, '_');
  if (!k) return null;
  if (k === 'flashcard' || k === 'cards') return 'flashcards';
  if (k === 'slides' || k === 'deck') return 'slideshow';
  if (k === 'stage') return 'board';
  return k in WORK_KINDS ? k : 'lesson';
}

function resolveWorkMeta(tool: string, kind?: string): { label: string; itemsKey?: WorkItemsKey } | null {
  const defaultKind = TOOL_DEFAULT_KIND[tool];
  if (!defaultKind) return null;
  const resolved = normalizeWorkKind(kind) ?? defaultKind;
  const entry = WORK_KINDS[resolved] ?? WORK_KINDS.lesson!;
  const label = !kind && (tool === 'express' || tool === 'record') ? runningLabel(tool) : entry.label();
  return { label, itemsKey: entry.itemsKey };
}

/** What a background build is writing, in the same shape as a turn's live work. */
function buildWork(build: LessonBuild, since: number): PaneWork {
  const meta = resolveWorkMeta('make', build.kind)!;
  const label =
    build.phase === 'researching'
      ? t('build.researching')
      : build.state === 'saving' || build.phase === 'checking'
        ? t('build.checking')
        : meta.label;
  return {
    label,
    title: build.title,
    last: build.outline[build.outline.length - 1],
    items: build.items,
    itemsKey: meta.itemsKey,
    since,
    draftId: build.id,
  };
}

/** The reply's own work comes first; a background build shows when the reply has none. */
export function deriveWork(input: {
  turn: LiveTurn | null;
  chatHidden: boolean;
  since: number;
  build?: LessonBuild | null;
  buildSince?: number;
}): PaneWork | null {
  return turnWork(input) ?? (input.build ? buildWork(input.build, input.buildSince ?? 0) : null);
}

function turnWork(input: { turn: LiveTurn | null; chatHidden: boolean; since: number }): PaneWork | null {
  const { turn, chatHidden, since } = input;
  if (!turn || turn.status !== 'streaming') return null;

  if (turn.draft) {
    const meta = resolveWorkMeta(turn.draft.tool, turn.draft.kind);
    if (meta) {
      const outline = turn.draft.outline;
      return {
        label: meta.label,
        title: turn.draft.title || undefined,
        last: outline.length > 0 ? outline[outline.length - 1] : undefined,
        items: turn.draft.items,
        itemsKey: meta.itemsKey,
        since,
        draftId: turn.draft.id,
      };
    }
  }

  for (let i = turn.tools.length - 1; i >= 0; i--) {
    const tool = turn.tools[i]!;
    if (!tool.running) continue;
    const meta = resolveWorkMeta(tool.name, tool.kind);
    if (meta) {
      return { label: meta.label, items: 0, itemsKey: meta.itemsKey, since };
    }
  }

  let lastPrepIndex = -1;
  for (let i = turn.tools.length - 1; i >= 0; i--) {
    if (PREP_TOOLS.has(turn.tools[i]!.name)) {
      lastPrepIndex = i;
      break;
    }
  }
  if (lastPrepIndex >= 0) {
    const builtAfter = turn.tools
      .slice(lastPrepIndex + 1)
      .some((tool) => !tool.running && isArtifactBuildTool(tool.name));
    if (!builtAfter) {
      return { label: t('chat.toolRunning'), items: 0, since };
    }
  }

  if (chatHidden) {
    return { label: t('chat.thinking'), items: 0, since };
  }

  return null;
}

export function formatElapsed(seconds: number): string {
  const safe = Math.max(0, Math.floor(seconds));
  const mins = Math.floor(safe / 60);
  const secs = safe % 60;
  return `${mins}:${secs < 10 ? '0' : ''}${secs}`;
}

export function useElapsedSeconds(active: boolean, since: number): number {
  const [secs, setSecs] = useState(() => (active && since > 0 ? Math.max(0, Math.floor((performance.now() - since) / 1000)) : 0));

  useEffect(() => {
    if (!active || since <= 0) {
      setSecs(0);
      return;
    }
    const update = () => setSecs(Math.max(0, Math.floor((performance.now() - since) / 1000)));
    update();
    const id = setInterval(update, 1000);
    return () => clearInterval(id);
  }, [active, since]);

  return secs;
}

export function PaneLine(props: {
  arrivals: Arrival[];
  openId: string | null;
  said: string;
  saidSeq?: number;
  work?: PaneWork | null;
  hideWork?: boolean;
  inline?: boolean;
  onOpen: (a: Arrival) => void;
  onDismiss: (a: Arrival) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const [first, ...rest] = props.arrivals;
  const showWork = !first && Boolean(props.work) && !props.hideWork;
  const elapsed = useElapsedSeconds(showWork, props.work?.since ?? 0);

  // Live-region text + monotonic key so a second identical announcement still fires in screen readers.
  const [live, setLive] = useState<{ text: string; key: number }>({ text: props.said, key: 0 });
  const liveTextRef = useRef(props.said);
  const reannounceFrameRef = useRef<number | null>(null);
  const lastSaidRef = useRef<{ text: string; seq: number }>({ text: props.said, seq: props.saidSeq ?? 0 });
  const announcedDraftLabelRef = useRef<string | null>(null);
  const announcedDraftTitleRef = useRef<string | null>(null);

  const announce = (next: string) => {
    if (!next) return;
    if (reannounceFrameRef.current !== null) {
      cancelAnimationFrame(reannounceFrameRef.current);
      reannounceFrameRef.current = null;
    }
    if (next === liveTextRef.current) {
      // Clear for one frame so aria-live="polite" re-announces identical text.
      liveTextRef.current = '';
      setLive((prev) => ({ text: '', key: prev.key + 1 }));
      reannounceFrameRef.current = requestAnimationFrame(() => {
        reannounceFrameRef.current = null;
        liveTextRef.current = next;
        setLive((prev) => ({ text: next, key: prev.key + 1 }));
      });
    } else {
      liveTextRef.current = next;
      setLive((prev) => ({ text: next, key: prev.key + 1 }));
    }
  };

  useEffect(() => {
    return () => {
      if (reannounceFrameRef.current !== null) {
        cancelAnimationFrame(reannounceFrameRef.current);
        reannounceFrameRef.current = null;
      }
    };
  }, []);

  useEffect(() => {
    const seq = props.saidSeq ?? (props.said !== lastSaidRef.current.text ? lastSaidRef.current.seq + 1 : lastSaidRef.current.seq);
    if (props.said && (props.said !== lastSaidRef.current.text || seq !== lastSaidRef.current.seq)) {
      lastSaidRef.current = { text: props.said, seq };
      announce(props.said);
    }
  }, [props.said, props.saidSeq]);

  useEffect(() => {
    const work = props.work;
    if (!work) {
      announcedDraftLabelRef.current = null;
      announcedDraftTitleRef.current = null;
      return;
    }
    if (work.draftId) {
      const needLabel = announcedDraftLabelRef.current !== work.draftId;
      const needTitle = Boolean(work.title) && announcedDraftTitleRef.current !== work.draftId;
      if (needLabel && needTitle) {
        announcedDraftLabelRef.current = work.draftId;
        announcedDraftTitleRef.current = work.draftId;
        announce(`${work.label} ${work.title}`);
      } else if (needTitle) {
        announcedDraftTitleRef.current = work.draftId;
        announce(work.title!);
      } else if (needLabel) {
        announcedDraftLabelRef.current = work.draftId;
        announce(work.label);
      }
      return;
    }
    const workKey = `work:${work.label}`;
    if (announcedDraftLabelRef.current !== workKey) {
      announcedDraftLabelRef.current = workKey;
      announce(work.label);
    }
  }, [props.work?.draftId, props.work?.label, props.work?.title]);

  useEffect(() => {
    if (rest.length === 0) setExpanded(false);
  }, [rest.length]);

  const labelFor = (a: Arrival) => {
    const title = a.title || a.slug || a.id;
    return t(a.id === props.openId ? 'live.newVersion' : 'live.ready', { title });
  };

  const hasVisible = Boolean(first) || showWork;
  const wrapClass = props.inline
    ? hasVisible
      ? 'pane-line-wrap inline'
      : 'pane-line-wrap inline is-empty'
    : 'pane-line-wrap';

  return (
    <div class={wrapClass}>
      <span class="pane-line-sr" role="status" aria-live="polite" aria-atomic="true">
        {live.text ? <span key={live.key}>{live.text}</span> : null}
      </span>
      {first ? (
        <div class="pane-line">
          {first.next ? (
            <button type="button" class="button small primary" data-action="continue-next" onClick={() => props.onOpen(first)}>
              <span class="pane-line-text" dir="auto">
                {t('live.continueTo', { title: first.title || first.slug || first.id })}
              </span>
            </button>
          ) : (
            <>
              <span class="pane-line-text" dir="auto">
                {labelFor(first)}
              </span>
              <button type="button" class="button small" onClick={() => props.onOpen(first)}>
                {t(first.id === props.openId ? 'live.show' : 'live.open')}
              </button>
            </>
          )}
          {rest.length > 0 && (
            <button
              type="button"
              class="button small ghost pane-line-more"
              aria-expanded={expanded}
              onClick={() => setExpanded((open) => !open)}
            >
              {t('live.more', { n: rest.length })}
            </button>
          )}
          <IconButton icon="close" label={t('common.dismiss')} onClick={() => props.onDismiss(first)} />
        </div>
      ) : (
        showWork &&
        props.work && (
          <div class="pane-line pane-line-work">
            <span class="pane-line-label">{props.work.label}</span>
            {props.work.title && (
              <strong class="pane-line-title" dir="auto">
                {props.work.title}
              </strong>
            )}
            {props.work.last && (
              <span class="pane-line-sub" dir="auto">
                {props.work.last}
              </span>
            )}
            {props.work.items > 0 && props.work.itemsKey && (
              <span class="pane-line-count">{t(`live.count.${props.work.itemsKey}`, { n: props.work.items })}</span>
            )}
            {elapsed >= 10 && (
              <span class="pane-line-elapsed" dir="ltr">
                {formatElapsed(elapsed)}
              </span>
            )}
          </div>
        )
      )}
      {first && expanded && rest.length > 0 && (
        <div class="pane-line-list" role="list">
          {rest.map((item) => (
            <div class="pane-line-list-row" role="listitem" key={item.id}>
              <button
                type="button"
                class="pane-line-list-open"
                onClick={() => {
                  setExpanded(false);
                  props.onOpen(item);
                }}
              >
                <span class="pane-line-text" dir="auto">
                  {labelFor(item)}
                </span>
              </button>
              <IconButton icon="close" label={t('common.dismiss')} onClick={() => props.onDismiss(item)} />
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

export function DraftPage(props: { work: PaneWork; outline: string[]; onBrowseLibrary: () => void }) {
  const elapsed = useElapsedSeconds(true, props.work.since);
  return (
    <section class="draft-page" aria-busy="true">
      <div class="draft-page-inner">
        <p class="draft-page-label">
          <span>{props.work.label}</span>
          {elapsed >= 10 && (
            <span class="pane-line-elapsed" dir="ltr">
              {formatElapsed(elapsed)}
            </span>
          )}
        </p>
        <h2 class="draft-page-title" dir="auto">
          {props.work.title ?? ''}
        </h2>
        {props.outline.length > 0 && (
          <ol class="draft-page-outline">
            {props.outline.map((line, i) => (
              <li key={`${i}-${line}`} dir="auto">
                {line}
              </li>
            ))}
          </ol>
        )}
        {props.work.items > 0 && props.work.itemsKey && (
          <p class="draft-page-count">{t(`live.count.${props.work.itemsKey}`, { n: props.work.items })}</p>
        )}
        <button type="button" class="button ghost small draft-page-back" onClick={props.onBrowseLibrary}>
          {t('stage.crafting.backToLibrary')}
        </button>
      </div>
    </section>
  );
}
