// @vitest-environment jsdom
// Guards offline .apkg and CSV/TSV flashcard deck detection, AirDrop/Open With one-click import,
// ReviewDeck study flow, and ExplainerStage + LibraryView peer export.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { AirDropArrival, ExplainerDetail, ExplainerSummary, Flashcard } from '../src/types';

const call = vi.hoisted(() => vi.fn());
const notify = vi.hoisted(() => vi.fn());

vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
  subscribeEvents: () => () => {},
  recordCastTranscript: vi.fn(),
  startPhoneDrop: vi.fn(),
  stopPhoneDrop: vi.fn(),
}));

vi.mock('../src/components/ui', async () => {
  const actual = await vi.importActual<typeof import('../src/components/ui')>('../src/components/ui');
  return { ...actual, notify };
});

import { AirDropToast } from '../src/components/AirDropToast';
import { ChatPane } from '../src/components/ChatPane';
import { ExplainerStage } from '../src/components/ExplainerStage';
import { LibraryView } from '../src/components/LibraryView';
import { ReviewDeck } from '../src/components/ReviewDeck';

let root: HTMLDivElement;
const origAnchorClick = HTMLAnchorElement.prototype.click;
const flush = () => act(async () => void (await new Promise((resolve) => setTimeout(resolve, 120))));

const sampleCard: Flashcard = {
  id: 'fc-1',
  explainerId: 'deck-1',
  explainerTitle: 'Cell Biology',
  front: 'Powerhouse of the cell',
  back: 'Mitochondria',
  hint: 'Produces ATP',
  easeFactor: 2.5,
  intervalDays: 0,
  repetitions: 0,
  lapses: 0,
  dueAt: 0,
  lastReviewedAt: null,
};

const sampleDetail: ExplainerDetail = {
  id: 'deck-1',
  slug: 'cell-biology',
  title: 'Cell Biology',
  kind: 'flashcards',
  difficulty: 'intermediate',
  summary: 'Imported deck',
  subjectId: 'sub-bio',
  subjectName: 'Biology',
  subjectColor: null,
  topicId: 'top-cell',
  topicName: 'Cell Biology',
  tags: [],
  pinned: false,
  masteryScore: 0,
  currentVersion: 1,
  dueCards: 1,
  createdAt: 0,
  updatedAt: 0,
  lastStudiedAt: null,
  state: {},
  stateRevision: 0,
  store: {},
  versions: [{ version: 1, note: 'Imported flashcard deck', createdAt: 0 }],
  links: [],
  flashcards: [sampleCard],
};

const baseChat = () => ({
  conversations: [],
  activeId: null,
  messages: [],
  turn: undefined,
  draft: '',
  setDraft: vi.fn(),
  attachments: [],
  addFiles: vi.fn(),
  ingestAirDrop: vi.fn(),
  removeAttachment: vi.fn(),
  focusRequest: 0,
  prefill: vi.fn(),
  select: vi.fn(),
  send: vi.fn(),
  retry: vi.fn(),
  stop: vi.fn(),
  remove: vi.fn(),
  handleEvent: vi.fn(),
  refresh: vi.fn(),
  resync: vi.fn(),
  refreshConversations: vi.fn(),
});

beforeEach(() => {
  root = document.createElement('div');
  document.body.append(root);
  call.mockReset();
  notify.mockReset();
  Element.prototype.scrollIntoView = vi.fn();
  Element.prototype.scrollTo = vi.fn() as never;
  HTMLAnchorElement.prototype.click = vi.fn();
  vi.stubGlobal('URL', {
    ...URL,
    createObjectURL: vi.fn(() => 'blob:mock'),
    revokeObjectURL: vi.fn(),
  });
});

afterEach(() => {
  render(null, root);
  root.remove();
  HTMLAnchorElement.prototype.click = origAnchorClick;
  vi.unstubAllGlobals();
});

describe('flashcard deck import and export', () => {
  it('detects dropped .apkg and 2-column .tsv in ChatPane offline and jumps straight to review on one click', async () => {
    const chat = baseChat();
    const onImportedDeck = vi.fn();
    call.mockResolvedValue(sampleDetail);

    render(
      <ChatPane
        chat={chat as never}
        aiReady={false}
        tutorName="Tutor"
        activeExplainer={null}
        onOpenExplainer={() => {}}
        onImportedDeck={onImportedDeck}
        thinking={false}
        onThinking={() => {}}
      />,
      root,
    );

    const dropZone = root.querySelector('section.chat')!;
    const apkgFile = new File(['PK\x03\x04stub'], 'cell_biology.apkg', { type: 'application/vnd.anki.apkg' });
    await act(async () => {
      const ev = new Event('drop', { bubbles: true, cancelable: true }) as DragEvent;
      Object.defineProperty(ev, 'dataTransfer', { value: { files: [apkgFile], types: ['Files'] } });
      dropZone.dispatchEvent(ev);
    });
    await flush();

    expect(chat.addFiles).not.toHaveBeenCalled();
    expect(root.textContent).toContain('Anki deck · cell_biology.apkg');

    const importBtn = [...root.querySelectorAll('button')].find((b) => b.textContent === 'Import & Study')!;
    await act(async () => void importBtn.click());
    await flush();

    expect(call).toHaveBeenCalledWith(
      'import_flashcard_deck',
      expect.objectContaining({ filename: 'cell_biology.apkg', dataBase64: expect.any(String) }),
    );
    expect(onImportedDeck).toHaveBeenCalledWith(sampleDetail);

    // A 2-column TSV flashcard deck offers Import & Study or Attach to chat.
    const tsvDeck = new File(['Mitosis\tCell division\nMeiosis\tGamete division\n'], 'cells.tsv', { type: 'text/tab-separated-values' });
    await act(async () => {
      const ev = new Event('drop', { bubbles: true, cancelable: true }) as DragEvent;
      Object.defineProperty(ev, 'dataTransfer', { value: { files: [tsvDeck], types: ['Files'] } });
      dropZone.dispatchEvent(ev);
    });
    await flush();
    expect(root.textContent).toContain('Flashcard deck · cells.tsv (2 cards)');
    const attachInsteadBtn = [...root.querySelectorAll('button')].find((b) => b.textContent === 'Attach to chat')!;
    await act(async () => void attachInsteadBtn.click());
    expect(chat.addFiles).toHaveBeenCalledTimes(1);
    expect(chat.addFiles.mock.calls[0]![0][0]!.name).toBe('cells.tsv');
    chat.addFiles.mockClear();

    // A 4-column TSV spreadsheet is attached as chat material instead of a flashcard deck.
    const tableFile = new File(['Student\tQuiz\tMidterm\tFinal\nAda\t95\t92\t98\n'], 'grades.tsv', { type: 'text/tab-separated-values' });
    await act(async () => {
      const ev = new Event('drop', { bubbles: true, cancelable: true }) as DragEvent;
      Object.defineProperty(ev, 'dataTransfer', { value: { files: [tableFile], types: ['Files'] } });
      dropZone.dispatchEvent(ev);
    });
    await flush();
    expect(chat.addFiles).toHaveBeenCalledTimes(1);
    expect(chat.addFiles.mock.calls[0]![0][0]!.name).toBe('grades.tsv');
  });

  it('offers one-click Import & Study for .apkg and .tsv AirDrop/Open With arrivals', async () => {
    const onImportDeck = vi.fn(async () => {});
    const onDone = vi.fn();
    const apkgArrival: AirDropArrival = {
      id: 'ad-1',
      path: '/tmp/Downloads/Spanish.apkg',
      filename: 'Spanish.apkg',
      sizeBytes: 4096,
      kind: 'apkg',
      viaAirdrop: true,
    };

    render(
      <AirDropToast
        arrivals={[apkgArrival]}
        streaming={false}
        ingest={vi.fn()}
        onImportDeck={onImportDeck}
        study={vi.fn()}
        stop={vi.fn()}
        onDone={onDone}
      />,
      root,
    );

    expect(root.textContent).toContain('Anki deck');
    const btn = [...root.querySelectorAll('button')].find((b) => b.textContent === 'Import & Study')!;
    await act(async () => void btn.click());
    await flush();

    expect(onImportDeck).toHaveBeenCalledWith(apkgArrival);
    expect(onDone).toHaveBeenCalledWith('ad-1');
  });

  it('exports .apkg and .tsv from ExplainerStage and LibraryView without disrupting HTML export or card open', async () => {
    const payload = { filename: 'cell-biology.apkg', mimeType: 'application/vnd.anki.apkg', dataBase64: 'UEsDBA==' };
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'open_explainer_showing') return { token: 't', explainer: sampleDetail, url: 'about:blank' };
      if (cmd === 'list_open_misconceptions') return [];
      if (cmd === 'export_flashcard_deck') return payload;
      return {};
    });

    await act(async () => {
      render(
        <ExplainerStage
          target={{ idOrSlug: 'deck-1' }}
          theme="light"
          subjects={[]}
          libraryRevision={0}
          focus={false}
          tutorName="Tutor"
          onToggleFocus={() => {}}
          onClose={() => {}}
          onLoaded={() => {}}
          onFilter={() => {}}
          onLibraryChanged={() => {}}
          onAskTutor={() => {}}
          onRepair={() => {}}
          onOpenLink={() => {}}
          onReview={() => {}}
          onShortcut={() => {}}
        />,
        root,
      );
    });
    await flush();

    await act(() => void root.querySelector<HTMLButtonElement>('.lesson-actions-toggle')!.click());
    expect(root.querySelector('.lesson-menu [aria-label="Export offline lesson"]')).not.toBeNull();
    await act(async () => void root.querySelector<HTMLButtonElement>('[aria-label="Export .apkg"]')!.click());
    expect(call).toHaveBeenCalledWith('export_flashcard_deck', { explainerId: 'deck-1', format: 'apkg' });

    await act(() => void root.querySelector<HTMLButtonElement>('.lesson-actions-toggle')!.click());
    await act(async () => void root.querySelector<HTMLButtonElement>('[aria-label="Export .tsv"]')!.click());
    expect(call).toHaveBeenCalledWith('export_flashcard_deck', { explainerId: 'deck-1', format: 'tsv' });

    // LibraryView standalone deck card export does not open the card.
    render(null, root);
    call.mockReset();
    const deckItem: ExplainerSummary = { ...sampleDetail, id: 'deck-1', kind: 'flashcards' };
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_explainers') return [deckItem];
      if (cmd === 'export_flashcard_deck') return { filename: 'cell-biology.tsv', mimeType: 'text/tab-separated-values', dataBase64: 'Q\tA' };
      return {};
    });
    const onOpen = vi.fn();
    await act(async () => {
      render(
        <LibraryView
          filter={{ view: 'flashcards' }}
          subjects={[]}
          revision={0}
          onFilter={() => {}}
          onOpen={onOpen}
          onReview={() => {}}
          onStartLesson={() => {}}
          tutorName="Tutor"
        />,
        root,
      );
    });
    await flush();

    await act(async () => void root.querySelector<HTMLButtonElement>('[aria-label="Export .tsv: Cell Biology"]')!.click());
    expect(call).toHaveBeenCalledWith('export_flashcard_deck', { explainerId: 'deck-1', format: 'tsv' });
    expect(onOpen).not.toHaveBeenCalled();
  });

  it('studies an imported deck immediately in ReviewDeck with typed recall and SM-2 rating', async () => {
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_due_flashcards') return [sampleCard];
      if (cmd === 'rate_flashcard') return { card: { ...sampleCard, intervalDays: 1, repetitions: 1 }, prior: undefined };
      return [];
    });
    const onRated = vi.fn();
    await act(async () => {
      render(
        <ReviewDeck
          explainerId="deck-1"
          tutorName="Tutor"
          onExit={() => {}}
          onOpenExplainer={() => {}}
          onAskTutor={() => {}}
          onRated={onRated}
        />,
        root,
      );
    });
    await flush();

    expect(root.textContent).toContain('Powerhouse of the cell');
    await act(async () => void [...root.querySelectorAll('button')].find((b) => b.textContent?.includes('Type answer'))!.click());
    const input = root.querySelector<HTMLInputElement>('input.input')!;
    await act(async () => {
      input.value = 'Mitochondria';
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => void root.querySelector<HTMLFormElement>('form.recall-bar')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })));
    await act(async () => void root.querySelector<HTMLButtonElement>('.rate-good')!.click());
    await flush();

    expect(call).toHaveBeenCalledWith('rate_flashcard', { cardId: 'fc-1', rating: 'good' });
    expect(onRated).toHaveBeenCalledWith('fc-1');
  });
});
