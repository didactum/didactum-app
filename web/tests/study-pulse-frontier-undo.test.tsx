// @vitest-environment jsdom
// Critical-path guards for Library Study Pulse & non-nested cards, ConceptGraph Frontier Node
// & trackpad pan/zoom/auto-pan, and ReviewDeck SM-2 Undo, >=2-miss rescue, and Drill missed.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());

vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
  subscribeEvents: () => () => {},
}));

import { ConceptGraph } from '../src/components/ConceptGraph';
import { LibraryView } from '../src/components/LibraryView';
import { ReviewDeck } from '../src/components/ReviewDeck';
import { setLocale } from '../src/i18n';
import type { ExplainerLink, ExplainerSummary, Flashcard, FlashcardSnapshot } from '../src/types';

let root: HTMLElement;
beforeEach(() => {
  setLocale('en');
  root = document.body.appendChild(document.createElement('div'));
  call.mockReset();
});
afterEach(() => {
  render(null, root);
  root.remove();
});

const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 120))));
const key = (target: EventTarget, k: string, init: KeyboardEventInit = {}) =>
  act(() => void target.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true, ...init })));

const summary = (over: Partial<ExplainerSummary> = {}): ExplainerSummary => ({
  id: 'e1',
  slug: 'waves',
  title: 'Wave Mechanics',
  kind: 'lesson',
  difficulty: 'intermediate',
  summary: 'Standing and traveling waves',
  subjectId: 's1',
  subjectName: 'Physics',
  subjectColor: '#6EE7B7',
  topicId: 't1',
  topicName: 'Oscillations',
  tags: ['waves'],
  pinned: false,
  masteryScore: 0.4,
  currentVersion: 1,
  dueCards: 2,
  createdAt: 1000,
  updatedAt: 1000,
  lastStudiedAt: null,
  ...over,
});

const card = (over: Partial<Flashcard> = {}): Flashcard => ({
  id: 'c1',
  explainerId: 'e1',
  explainerTitle: 'Wave Mechanics',
  front: 'v = ?',
  back: 'fλ',
  hint: 'Speed equals frequency times wavelength',
  easeFactor: 2.5,
  intervalDays: 0,
  repetitions: 0,
  lapses: 0,
  dueAt: 0,
  lastReviewedAt: null,
  ...over,
});

describe('LibraryView Study Pulse and non-nested card actions', () => {
  it('renders typographic Study Pulse targets, surfaces lastStudiedAt, and keeps due/pin clicks isolated from card open', async () => {
    const nowSec = Math.floor(Date.now() / 1000);
    const items = [
      summary({ id: 'e1', title: 'Wave Mechanics', masteryScore: 0.4, dueCards: 2, lastStudiedAt: nowSec - 120, updatedAt: nowSec - 86_400 }),
      summary({ id: 'e2', slug: 'optics', title: 'Ray Optics', masteryScore: 0.8, dueCards: 1, lastStudiedAt: null, updatedAt: nowSec - 7200 }),
    ];
    call.mockImplementation(async (cmd: string, args: Record<string, unknown>) => {
      if (cmd === 'list_explainers') return items;
      if (cmd === 'organize_explainer') return { ...items[0], pinned: args.pinned };
      return {};
    });
    const onFilter = vi.fn();
    const onOpen = vi.fn();
    const onReview = vi.fn();
    const onLibraryChanged = vi.fn();
    render(
      <LibraryView
        filter={{ view: 'all' }}
        subjects={[]}
        revision={0}
        onFilter={onFilter}
        onOpen={onOpen}
        onReview={onReview}
        onStartLesson={() => {}}
        onLibraryChanged={onLibraryChanged}
        tutorName="Qwen"
      />,
      root,
    );
    await flush();

    // Study Pulse directly under h1 inside .library-title, with clickable due, weak, and next targets.
    const pulse = root.querySelector('.library-title .study-pulse')!;
    expect(pulse.textContent).toBe('3 due·60% mastery·Next: Wave Mechanics');
    await act(() => void pulse.querySelector<HTMLButtonElement>('.pulse-due')!.click());
    expect(onReview).toHaveBeenLastCalledWith({ subjectSlug: undefined, topicId: undefined });
    await act(() => void pulse.querySelector<HTMLButtonElement>('.pulse-weak')!.click());
    expect(onFilter).toHaveBeenCalledWith({ view: 'weak' });
    await act(() => void pulse.querySelector<HTMLButtonElement>('.pulse-next')!.click());
    expect(onOpen).toHaveBeenCalledWith('e1');
    onOpen.mockClear();
    onReview.mockClear();

    // .card-when surfaces lastStudiedAt when present, else updatedAt (sorted by updatedAt desc).
    const whens = [...root.querySelectorAll('.card-when')].map((el) => el.textContent);
    expect(whens[0]).toBe('2 h ago');
    expect(whens[1]).toBe('Studied 2 min ago');

    // Card wrapper has no nested <button class="card">; clicking .badge.due launches scoped review without opening explainer.
    expect(root.querySelector('button.card')).toBeNull();
    await act(() => void root.querySelector<HTMLButtonElement>('.card .badge.due')!.click());
    expect(onReview).toHaveBeenCalledWith({ explainerId: 'e2' });
    expect(onOpen).not.toHaveBeenCalled();

    // Pin toggles in place without opening the explainer.
    const pinBtn = root.querySelector<HTMLButtonElement>('.card .card-pin-btn')!;
    await act(() => void pinBtn.click());
    await flush();
    expect(call).toHaveBeenCalledWith('organize_explainer', { explainerId: 'e2', pinned: true });
    expect(pinBtn.getAttribute('aria-pressed')).toBe('true');
    expect(onLibraryChanged).toHaveBeenCalledTimes(1);
    expect(onOpen).not.toHaveBeenCalled();
  });

  it('surfaces direct Fading Recall entry in Weakest view even while due cards remain', async () => {
    const items = [summary({ id: 'e1', title: 'Wave Mechanics', masteryScore: 0.35, dueCards: 4 })];
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_explainers') return items;
      if (cmd === 'list_practice_candidates') return [{ ...card({ id: 'p1', explainerId: 'e1' }), missed: true }];
      return [];
    });
    const onReview = vi.fn();
    render(
      <LibraryView
        filter={{ view: 'weak' }}
        subjects={[]}
        revision={0}
        onFilter={() => {}}
        onOpen={() => {}}
        onReview={onReview}
        onStartLesson={() => {}}
        tutorName="Qwen"
      />,
      root,
    );
    await flush();

    const fadingBtn = root.querySelector<HTMLButtonElement>('.panel-actions .practice-open');
    expect(fadingBtn).not.toBeNull();
    expect(fadingBtn!.textContent).toContain('Fading Recall · 1');
    await act(() => void fadingBtn!.click());
    expect(onReview).toHaveBeenCalledWith({ subjectSlug: undefined, topicId: undefined, practice: expect.any(Number) });
  });
});

describe('LibraryView topic clusters', () => {
  it('keeps a topic quiz and deck one click away on its lesson card', async () => {
    const items = [
      summary({ id: 'l', dueCards: 0 }),
      summary({ id: 'q', kind: 'quiz', title: 'Wave check', dueCards: 0 }),
      summary({ id: 'd', kind: 'flashcards', title: 'Wave deck', dueCards: 3 }),
      summary({ id: 'x', kind: 'quiz', title: 'Lens check', topicId: 't2', dueCards: 0 }),
    ];
    call.mockImplementation(async (cmd: string) => (cmd === 'list_explainers' ? items : {}));
    const onOpen = vi.fn();
    const onReview = vi.fn();
    render(
      <LibraryView filter={{ view: 'all' }} subjects={[]} revision={0} onFilter={() => {}} onOpen={onOpen}
        onReview={onReview} onStartLesson={() => {}} tutorName="Qwen" />,
      root,
    );
    await flush();
    // A quiz whose topic has no lesson keeps its own card.
    expect(root.querySelectorAll('.card').length).toBe(2);
    const action = (label: string) => root.querySelector<HTMLButtonElement>(`[aria-label="${label}"]`)!;
    await act(() => void action('Quiz: Wave check').click());
    expect(onOpen.mock.calls).toEqual([['q']]);
    await act(() => void action('Practice: Wave deck').click());
    expect(onReview.mock.calls).toEqual([[{ explainerId: 'd' }]]);
  });
});

describe('ConceptGraph Frontier Node and navigation', () => {
  const link = (sourceId: string, targetId: string, relation: ExplainerLink['relation'] = 'prerequisite'): ExplainerLink => ({
    sourceId,
    targetId,
    targetSlug: targetId,
    targetTitle: targetId,
    targetKind: 'lesson',
    targetMastery: 0,
    relation,
  });

  it('highlights the Frontier Node with static accent ring, pans vs pinch-zooms onWheel, auto-pans on focus, and removes legend copy', async () => {
    const nodes = [
      summary({ id: 'n1', title: 'Algebra', masteryScore: 0.9, dueCards: 0 }),
      summary({ id: 'n2', title: 'Trigonometry', masteryScore: 0.4, dueCards: 1 }),
      summary({ id: 'n3', title: 'Fourier', masteryScore: 0.1, dueCards: 2 }),
      summary({ id: 'n4', title: 'Wavelets', masteryScore: 0.2, dueCards: 0 }),
      summary({ id: 'n5', title: 'DSP', masteryScore: 0.2, dueCards: 0 }),
    ];
    call.mockResolvedValue({
      nodes,
      edges: [link('n1', 'n2'), link('n2', 'n3'), link('n3', 'n4'), link('n3', 'n5')],
    });
    render(<ConceptGraph revision={1} onOpen={() => {}} tutorName="Qwen" />, root);
    await flush();

    // n3 has higher out-degree and lower mastery than n2, yet n2 wins because n3's prerequisite parent n2 is < 0.7.
    expect(root.querySelector('.legend-note')).toBeNull();
    const frontier = root.querySelectorAll('.node[data-frontier="true"]');
    expect(frontier.length).toBe(1);
    expect(frontier[0]!.getAttribute('aria-label')).toContain('Trigonometry');
    expect(frontier[0]!.querySelector('.node-frontier')).not.toBeNull();

    const svg = root.querySelector<SVGSVGElement>('.graph-canvas')!;
    const layer = () => root.querySelector('.graph-canvas > g')!.getAttribute('transform')!;

    // Two-finger pan (ctrlKey: false) translates without changing scale(1).
    await act(() => void svg.dispatchEvent(new WheelEvent('wheel', { deltaX: 30, deltaY: 20, ctrlKey: false, bubbles: true, cancelable: true })));
    expect(layer()).toBe('translate(-30 -20) scale(1)');

    // Trackpad pinch-zoom (ctrlKey: true) zooms instead of panning.
    await act(() => void svg.dispatchEvent(new WheelEvent('wheel', { deltaY: -100, ctrlKey: true, bubbles: true, cancelable: true })));
    expect(layer()).not.toContain('scale(1)');

    // Keyboard Tab focus on an off-viewport node auto-pans it back inside the viewport.
    await act(() => void svg.dispatchEvent(new WheelEvent('wheel', { deltaX: 5000, deltaY: 5000, ctrlKey: false, bubbles: true, cancelable: true })));
    const pannedOut = layer();
    await act(() => void root.querySelector<SVGGElement>('.node')!.dispatchEvent(new FocusEvent('focus', { bubbles: true })));
    expect(layer()).not.toBe(pannedOut);
  });

  it('falls back to lowest-mastery connected node when all nodes are >= 0.7 mastery', async () => {
    const nodes = [
      summary({ id: 'n1', title: 'Vectors', masteryScore: 0.92 }),
      summary({ id: 'n2', title: 'Matrices', masteryScore: 0.74 }),
      summary({ id: 'n3', title: 'Isolated', masteryScore: 0.71 }),
    ];
    call.mockResolvedValue({ nodes, edges: [link('n1', 'n2', 'related')] });
    render(<ConceptGraph revision={1} onOpen={() => {}} tutorName="Qwen" />, root);
    await flush();
    const frontier = root.querySelector('.node[data-frontier="true"]');
    expect(frontier?.getAttribute('aria-label')).toContain('Matrices');
  });
});

describe('ReviewDeck SM-2 Undo, >=2-miss rescue, and Drill missed', () => {
  it('undoes ratings via Cmd+Z and inline link, shows rescue nudge at >=2 misses, and drills missed concepts from celebrate', async () => {
    const c1 = card({ id: 'c1', front: 'Q1' });
    const c2 = card({ id: 'c2', front: 'Q2', hint: 'Second hint' });
    const snap = (c: Flashcard): FlashcardSnapshot => ({
      cardId: c.id,
      explainerId: c.explainerId,
      easeFactor: c.easeFactor,
      intervalDays: c.intervalDays,
      repetitions: c.repetitions,
      lapses: c.lapses,
      dueAt: c.dueAt,
      lastReviewedAt: c.lastReviewedAt,
      explainerMasteryScore: 0.25,
      explainerLastStudiedAt: null,
    });
    call.mockImplementation(async (cmd: string, args: Record<string, unknown>) => {
      if (cmd === 'list_due_flashcards') return [c1, c2];
      if (cmd === 'rate_flashcard') {
        const cur = args.cardId === 'c1' ? c1 : c2;
        const again = args.rating === 'again';
        return {
          card: { ...cur, intervalDays: 1, repetitions: again ? 0 : 1, lapses: again ? cur.lapses + 1 : cur.lapses },
          prior: snap(cur),
        };
      }
      if (cmd === 'undo_flashcard_rating') {
        const s = args.snapshot as FlashcardSnapshot;
        return { card: s.cardId === 'c1' ? c1 : c2 };
      }
      return {};
    });

    const onAskTutor = vi.fn();
    render(
      <ReviewDeck explainerId="e1" tutorName="Qwen" onExit={() => {}} onOpenExplainer={() => {}} onAskTutor={onAskTutor} onRated={() => {}} />,
      root,
    );
    await flush();

    // Rate c1 Good -> Undo via Cmd+Z restores c1 to front of queue with prior snapshot.
    await key(document, 'Enter');
    await key(document, '3');
    await flush();
    expect(root.querySelector('.review-count')!.textContent).toBe('1 / 2');
    expect(root.querySelector('.review-undo')).not.toBeNull();
    await key(document, 'z', { metaKey: true });
    await flush();
    expect(call).toHaveBeenCalledWith('undo_flashcard_rating', { snapshot: snap(c1) });
    expect(root.querySelector('.review-count')!.textContent).toBe('0 / 2');
    expect(root.querySelector('.flashcard .front')!.textContent).toContain('Q1');

    // Rate c1 Good, then miss c2 twice (Again -> Again) to trigger >=2-miss inline memory hook & Ask Tutor nudge.
    await key(document, '3');
    await flush();
    await key(document, 'Enter');
    await key(document, '1'); // miss #1 on c2
    await flush();
    expect(root.querySelector('.review-rescue')).toBeNull();

    // Undo via inline button and verify lapses resets, then miss c2 twice for real.
    await act(() => void root.querySelector<HTMLButtonElement>('.review-undo')!.click());
    await flush();
    await key(document, '1'); // miss #1 on c2
    await flush();
    await key(document, 'Enter');
    await key(document, '1'); // miss #2 on c2
    await flush();
    const rescue = root.querySelector('.review-rescue')!;
    expect(rescue.textContent).toContain('Missed 2× this session · Second hint');
    // Consolidates Ask Tutor and memory-hook links into one escalating tutor action (no duplicate in .deck-meta).
    const tutorButtons = [...root.querySelectorAll<HTMLButtonElement>('.deck button')].filter((b) =>
      b.textContent?.includes('Qwen'),
    );
    expect(tutorButtons).toHaveLength(1);
    expect(tutorButtons[0]).toBe(rescue.querySelector('button'));
    await key(document, 'a');
    expect(onAskTutor).toHaveBeenLastCalledWith(
      expect.objectContaining({ id: 'c2' }),
      expect.stringContaining('memory hook'),
    );
    onAskTutor.mockClear();
    await act(() => void rescue.querySelector<HTMLButtonElement>('button')!.click());
    expect(onAskTutor).toHaveBeenCalledWith(expect.objectContaining({ id: 'c2' }), expect.stringContaining('Q2'));

    // Finish c2 -> celebrate shows 'Drill 1 missed concept', clicking it starts drilling c2 immediately.
    await key(document, 'Enter');
    await key(document, '3');
    await flush();
    const drillBtn = [...root.querySelectorAll<HTMLButtonElement>('.celebrate .row button')].find((b) =>
      b.textContent?.includes('Drill 1 missed concept'),
    )!;
    expect(drillBtn).toBeTruthy();
    await act(() => void drillBtn.click());
    expect(root.querySelector('.review-count')!.textContent).toBe('0 / 1');
    expect(root.querySelector('.flashcard .front')!.textContent).toContain('Q2');
  });

  it('shows active scope in .review-head and launches Fading Recall directly while due cards remain', async () => {
    const dueCard = card({ id: 'c1', front: 'Due front', explainerTitle: 'Wave Mechanics' });
    const fadingCard = { ...card({ id: 'p1', front: 'Fading front', explainerTitle: 'Wave Mechanics' }), missed: true };
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_due_flashcards') return [dueCard];
      if (cmd === 'list_practice_candidates') return [fadingCard];
      if (cmd === 'forge_trap_exam') {
        return [{ misconceptionId: 'm1', explainerId: 'e1', concept: 'Phase', options: [{ text: 'A', isTrap: false }], correctIndex: 0 }];
      }
      return [];
    });

    render(
      <ReviewDeck explainerId="e1" tutorName="Qwen" onExit={() => {}} onOpenExplainer={() => {}} onAskTutor={() => {}} onRated={() => {}} />,
      root,
    );
    await flush();

    // Active scope indicator in .review-head and direct Fading Recall entry while 1 due card remains.
    expect(root.querySelector('.review-head .review-scope')?.textContent).toBe('Wave Mechanics');
    expect(root.querySelector('.review-count')!.textContent).toBe('0 / 1');
    const practiceBtn = root.querySelector<HTMLButtonElement>('.review-head .practice-open');
    expect(practiceBtn).not.toBeNull();
    expect(practiceBtn!.textContent).toContain('Fading Recall · 1');

    // Scope persists across Trap Check and Practice.
    await act(() => void root.querySelector<HTMLButtonElement>('.review-head .trap-open')!.click());
    expect(root.querySelector('.review-head .review-scope')?.textContent).toBe('Wave Mechanics');
    await act(() => void root.querySelector<HTMLButtonElement>('.trap-option')!.click());
    await flush();
    await act(() => void [...root.querySelectorAll('button')].find((b) => b.textContent?.includes('Next'))!.click());
    await act(() => void [...root.querySelectorAll('button')].find((b) => b.textContent?.includes('Back to review'))!.click());

    // Jump straight into Fading Recall without clearing the due card.
    await act(() => void root.querySelector<HTMLButtonElement>('.review-head .practice-open')!.click());
    expect(root.querySelector('.review-head h1')?.textContent).toBe('Practice');
    expect(root.querySelector('.review-head .review-scope')?.textContent).toBe('Wave Mechanics');
    expect(root.querySelector('.flashcard .front')!.textContent).toContain('Fading front');

    // Direct practice={1} launch (from LibraryView Weakest) starts in Practice with subject · topic scope.
    render(null, root);
    render(
      <ReviewDeck
        subjectSlug="physics"
        subjectName="Physics"
        topicId="t1"
        topicName="Waves"
        practice={1}
        tutorName="Qwen"
        onExit={() => {}}
        onOpenExplainer={() => {}}
        onAskTutor={() => {}}
        onRated={() => {}}
      />,
      root,
    );
    await flush();
    expect(root.querySelector('.review-head h1')?.textContent).toBe('Practice');
    expect(root.querySelector('.review-head .review-scope')?.textContent).toBe('Physics · Waves');
    expect(root.querySelector('.flashcard .front')!.textContent).toContain('Fading front');
  });
});
