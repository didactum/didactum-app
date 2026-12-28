// @vitest-environment jsdom
// Critical-path guards for Cheatsheet filtering & Build Cheatsheet triggers (LibraryView,
// ReviewDeck post-exam), ExplainerStage Print / Save PDF over the channel + standalone HTML export,
// and online/local tutor enrichment into a new Cheatsheet version.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());
const downloadText = vi.hoisted(() => vi.fn());
const notifications = vi.hoisted(() => [] as string[]);

vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
  subscribeEvents: () => () => {},
}));
vi.mock('../src/lib/files', () => ({
  downloadText,
}));
vi.mock('../src/components/ui', async (orig) => ({
  ...(await orig<typeof import('../src/components/ui')>()),
  notify: (msg: string) => notifications.push(msg),
}));

import { ExplainerStage } from '../src/components/ExplainerStage';
import { LibraryView } from '../src/components/LibraryView';
import { ReviewDeck } from '../src/components/ReviewDeck';
import { setLocale } from '../src/i18n';
import type { ExplainerDetail, ExplainerSummary, Subject } from '../src/types';

let root: HTMLElement;
beforeEach(() => {
  setLocale('en');
  root = document.body.appendChild(document.createElement('div'));
  call.mockReset();
  downloadText.mockReset();
  notifications.length = 0;
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute('open');
  };
});
afterEach(() => {
  render(null, root);
  root.remove();
  vi.restoreAllMocks();
});

const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 80))));

const sampleSubject: Subject = {
  id: 's1',
  slug: 'physics',
  name: 'Physics',
  color: '#6EE7B7',
  icon: 'book',
  sortOrder: 0,
  explainerCount: 2,
  topics: [
    {
      id: 't1',
      subjectId: 's1',
      slug: 'oscillations',
      name: 'Oscillations',
      sortOrder: 0,
      explainerCount: 2,
      masteryPct: 55,
    },
  ],
};

const sampleSummary = (over: Partial<ExplainerSummary> = {}): ExplainerSummary => ({
  id: 'e1',
  slug: 'wave-mechanics',
  title: 'Wave Mechanics',
  kind: 'lesson',
  difficulty: 'intermediate',
  summary: 'Wave speed and resonance',
  subjectId: 's1',
  subjectName: 'Physics',
  subjectColor: '#6EE7B7',
  topicId: 't1',
  topicName: 'Oscillations',
  tags: [],
  pinned: false,
  masteryScore: 0.55,
  currentVersion: 1,
  dueCards: 1,
  createdAt: 1000,
  updatedAt: 1000,
  lastStudiedAt: null,
  ...over,
});

const cheatsheetDetail = (over: Partial<ExplainerDetail> = {}): ExplainerDetail => ({
  ...sampleSummary({
    id: 'cs1',
    slug: 'oscillations-cheatsheet',
    title: 'Oscillations — Cheatsheet',
    kind: 'cheatsheet',
    dueCards: 0,
  }),
  state: {},
  stateRevision: 0,
  store: {},
  versions: [{ version: 1, note: 'Offline cheatsheet synthesis', createdAt: 1000 }],
  links: [],
  flashcards: [],
  ...over,
});

describe('LibraryView Cheatsheet filter and topic trigger', () => {
  it('filters by cheatsheet in KIND_VIEW_OPTIONS and builds a topic cheatsheet in one click', async () => {
    const items = [sampleSummary()];
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_explainers') return items;
      if (cmd === 'build_cheatsheet') return { explainerId: 'cs1', slug: 'oscillations-cheatsheet', version: 1 };
      return [];
    });
    const onFilter = vi.fn();
    const onOpen = vi.fn();
    const onLibraryChanged = vi.fn();

    render(
      <LibraryView
        filter={{ view: 'all', subjectId: 's1', topicId: 't1' }}
        subjects={[sampleSubject]}
        revision={0}
        onFilter={onFilter}
        onOpen={onOpen}
        onReview={() => {}}
        onStartLesson={() => {}}
        onLibraryChanged={onLibraryChanged}
        tutorName="Qwen"
      />,
      root,
    );
    await flush();

    // KIND_VIEW_OPTIONS includes Cheatsheets and selecting it filters by kind=cheatsheet.
    const kindSelect = root.querySelector<HTMLSelectElement>('select[aria-label="Kind"]')!;
    const optionValues = [...kindSelect.options].map((o) => o.value);
    expect(optionValues).toContain('cheatsheet');
    await act(() => {
      kindSelect.value = 'cheatsheet';
      kindSelect.dispatchEvent(new Event('change', { bubbles: true }));
    });
    expect(onFilter).toHaveBeenCalledWith({ view: 'cheatsheet', subjectId: 's1', topicId: 't1' });

    // Topic header Build Cheatsheet button calls build_cheatsheet and opens the created cheatsheet.
    const buildBtn = root.querySelector<HTMLButtonElement>('.library-build-cheatsheet')!;
    expect(buildBtn.textContent).toContain('Build Cheatsheet');
    await act(() => void buildBtn.click());
    await flush();

    expect(call).toHaveBeenCalledWith('build_cheatsheet', {
      subjectId: 's1',
      subjectSlug: 'physics',
      topicId: 't1',
    });
    expect(onLibraryChanged).toHaveBeenCalledTimes(1);
    expect(onOpen).toHaveBeenCalledWith('cs1');

    // Selecting view: 'cheatsheet' queries list_explainers with kind: 'cheatsheet'.
    call.mockClear();
    render(null, root);
    render(
      <LibraryView
        filter={{ view: 'cheatsheet' }}
        subjects={[sampleSubject]}
        revision={0}
        onFilter={onFilter}
        onOpen={onOpen}
        onReview={() => {}}
        onStartLesson={() => {}}
        tutorName="Qwen"
      />,
      root,
    );
    await flush();
    expect(call).toHaveBeenCalledWith(
      'list_explainers',
      expect.objectContaining({ query: expect.objectContaining({ kind: 'cheatsheet' }) }),
    );
  });
});

describe('ReviewDeck post-exam Cheatsheet trigger', () => {
  it('builds a cheatsheet from a completed Practice Exam and opens it', async () => {
    const examResult = {
      correct: 1,
      total: 2,
      topics: [{ name: 'Oscillations', correct: 1, total: 2 }],
      misses: [{ id: 'q2', explainerId: 'e1', concept: 'Resonance', prompt: 'When?', picked: 'Never' }],
    };
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'forge_subject_exam') {
        return [
          { id: 'q1', explainerId: 'e1', explainerTitle: 'Wave Mechanics', concept: 'Speed', prompt: 'v?', options: ['fλ', 'f/λ'] },
          { id: 'q2', explainerId: 'e1', explainerTitle: 'Wave Mechanics', concept: 'Resonance', prompt: 'When?', options: ['Natural freq', 'Never'] },
        ];
      }
      if (cmd === 'submit_subject_exam') return examResult;
      if (cmd === 'build_cheatsheet') return { explainerId: 'cs-exam' };
      return [];
    });

    const onOpenExplainer = vi.fn();
    const onRated = vi.fn();
    render(
      <ReviewDeck
        subjectSlug="physics"
        topicId="t1"
        exam={1}
        tutorName="Qwen"
        onExit={() => {}}
        onOpenExplainer={onOpenExplainer}
        onAskTutor={() => {}}
        onRated={onRated}
      />,
      root,
    );
    await flush();

    const clickText = async (text: string) => {
      await act(() => [...root.querySelectorAll('button')].find((b) => b.textContent?.includes(text))!.click());
      await flush();
    };
    await clickText('fλ');
    await clickText('Never');
    await clickText('Finish exam');

    const buildBtn = root.querySelector<HTMLButtonElement>('.exam-result .exam-build-cheatsheet')!;
    expect(buildBtn.textContent).toContain('Build Cheatsheet');
    await act(() => void buildBtn.click());
    await flush();

    expect(call).toHaveBeenCalledWith('build_cheatsheet', {
      subjectSlug: 'physics',
      topicId: 't1',
      explainerId: undefined,
      examResult,
    });
    expect(onRated).toHaveBeenCalled();
    expect(onOpenExplainer).toHaveBeenCalledWith('cs-exam');
  });
});

describe('ExplainerStage Print / Save PDF, HTML export, and Cheatsheet enrichment', () => {
  it('routes print over the sandboxed channel to window.print, exports HTML, and enriches cheatsheets to v2', async () => {
    const v1 = cheatsheetDetail();
    const v2 = cheatsheetDetail({
      currentVersion: 2,
      versions: [
        { version: 2, note: 'Tutor enrichment (Qwen)', createdAt: 2000 },
        { version: 1, note: 'Offline cheatsheet synthesis', createdAt: 1000 },
      ],
    });
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'open_explainer_showing') return { token: 'tok', explainer: v1, url: 'about:blank' };
      if (cmd === 'export_explainer_html') return { filename: 'oscillations-cheatsheet.html', html: '<html></html>' };
      if (cmd === 'enrich_cheatsheet') return { explainer: v2, version: 2, enriched: true };
      return [];
    });

    const onLibraryChanged = vi.fn();
    render(
      <ExplainerStage
        target={{ idOrSlug: 'cs1' }}
        theme="light"
        skin="classic"
        subjects={[sampleSubject]}
        libraryRevision={0}
        focus={false}
        tutorName="Qwen"
        onToggleFocus={() => {}}
        onClose={() => {}}
        onLoaded={() => {}}
        onFilter={() => {}}
        onLibraryChanged={onLibraryChanged}
        onAskTutor={() => {}}
        onRepair={() => {}}
        onOpenLink={() => {}}
        onReview={() => {}}
        onShortcut={() => {}}
      />,
      root,
    );
    await flush();

    // Wire a MessagePort like depth.test.tsx to prove Print / Save PDF sends didactum:print over the port.
    const iframe = root.querySelector('iframe')!;
    let pagePort: MessagePort | null = null;
    const frameWin = {
      postMessage: (_data: unknown, _target: string, ports?: MessagePort[]) => {
        if (ports?.[0]) pagePort = ports[0];
      },
    };
    Object.defineProperty(iframe, 'contentWindow', { value: frameWin, configurable: true });
    window.dispatchEvent(
      new MessageEvent('message', {
        source: frameWin as unknown as Window,
        data: { type: 'didactum:hello', explainerId: 'cs1', doc: 'd1' },
      }),
    );
    await flush();
    const received: unknown[] = [];
    pagePort!.onmessage = (ev: MessageEvent) => received.push(ev.data);

    await act(() => void root.querySelector<HTMLButtonElement>('.lesson-actions-toggle')!.click());
    await act(() => void root.querySelector<HTMLButtonElement>('[data-action="export"]')!.click());
    const printBtn = root.querySelector<HTMLButtonElement>('.lesson-menu .lesson-print')!;
    expect(printBtn.textContent).toContain('Print / Save PDF');
    await act(() => void printBtn.click());
    await flush();
    expect(received).toContainEqual({ type: 'didactum:print' });

    // Export standalone HTML remains right beside Print in the lesson menu.
    await act(() => void root.querySelector<HTMLButtonElement>('.lesson-actions-toggle')!.click());
    await act(() => void root.querySelector<HTMLButtonElement>('[data-action="export"]')!.click());
    await act(() => void root.querySelector<HTMLButtonElement>('[aria-label="Export offline lesson"]')!.click());
    await flush();
    expect(call).toHaveBeenCalledWith('export_explainer_html', { explainerId: 'cs1' });
    expect(downloadText).toHaveBeenCalledWith('oscillations-cheatsheet.html', '<html></html>');

    // Enrich with Qwen saves v2 and notifies.
    await act(() => void root.querySelector<HTMLButtonElement>('.lesson-actions-toggle')!.click());
    const enrichBtn = root.querySelector<HTMLButtonElement>('.lesson-menu .lesson-enrich-cheatsheet')!;
    expect(enrichBtn.textContent).toContain('Enrich with Qwen');
    await act(() => void enrichBtn.click());
    await flush();
    expect(call).toHaveBeenCalledWith('enrich_cheatsheet', { explainerId: 'cs1' });
    expect(onLibraryChanged).toHaveBeenCalled();
    expect(notifications).toContain('Cheatsheet enriched');
  });
});
