// @vitest-environment jsdom
// A dropped worksheet with no tutor running: it opens on the Stage, and the learner's next
// question carries the page they are looking at.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());
let emitProfileSwitched: (() => void) | undefined;

vi.mock('../src/api', async (original) => ({
  ...(await original<typeof import('../src/api')>()),
  call,
  subscribeEvents: (handlers?: { profileSwitched?: () => void }) => {
    if (handlers?.profileSwitched) emitProfileSwitched = handlers.profileSwitched;
    return () => {
      if (handlers?.profileSwitched && emitProfileSwitched === handlers.profileSwitched) emitProfileSwitched = undefined;
    };
  },
  getCastStatus: () => Promise.resolve(null),
}));

import { App } from '../src/app';
import { setLocale } from '../src/i18n';

const root = document.body.appendChild(document.createElement('div'));
afterEach(() => render(null, root));

const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 50))));
const click = async (selector: string | HTMLElement) => {
  await act(() => void (typeof selector === 'string' ? root.querySelector<HTMLElement>(selector)! : selector).click());
  await settle();
};
const buttonNamed = (name: string) => [...root.querySelectorAll('button')].find((b) => b.textContent === name)!;

describe('source document workbench', () => {
  it('opens a dropped file and grounds the next question on the page in view', async () => {
    HTMLDialogElement.prototype.showModal = function () { this.setAttribute('open', ''); };
    HTMLDialogElement.prototype.close = function () { this.removeAttribute('open'); };
    const kept = new Map<string, string>(); // Node's own localStorage shadows jsdom's
    vi.stubGlobal('localStorage', { getItem: (k: string) => kept.get(k) ?? null, setItem: (k: string, v: string) => void kept.set(k, v) });
    Element.prototype.scrollTo = vi.fn() as never;
    window.matchMedia ??= (() => ({ matches: false, addEventListener() {}, removeEventListener() {} })) as never;
    const record = { id: 'att1', conversationId: 'c1', messageId: null, filename: 'sheet.pdf', mimeType: 'application/pdf', byteSize: 4, pageCount: 2, createdAt: 0 };
    const answers: Record<string, unknown> = {
      get_settings: { onboardingCompleted: true },
      local_engine_status: { installed: false, running: false, loadedModels: [], activeModel: null, offlineMode: true },
      list_subjects_tree: [],
      get_study_stats: { totalExplainers: 0, dueFlashcards: 0 },
      list_conversations: [],
      list_messages: [],
      list_explainers: [],
      profiles_list: { activeProfileId: 'p1', profiles: [{ id: 'p1', name: 'L', color: '#000000', createdAt: 1, lastUsedAt: 1 }] },
      app_update_resume: { conversationId: null },
      create_conversation: { id: 'c1', title: '', activeExplainerId: null },
      upload_attachment: record,
      open_attachment_showing: { attachment: record, kind: 'pdf', pages: ['one', 'two'], pageImageBase: 'http://127.0.0.1:1/a/t/p/' },
      send_chat_message: { userMessage: { id: 'm1', conversationId: 'c1', role: 'user', content: 'q', reasoning: null, toolCalls: [], attachments: [record], createdAt: 0 } },
    };
    call.mockImplementation(async (cmd: string) => answers[cmd] ?? null);
    const image = () => root.querySelector<HTMLImageElement>('.source-page img')?.src;

    await act(() => void render(<App />, root));
    await settle();

    const file = new File(['%PDF'], 'sheet.pdf', { type: 'application/pdf' });
    file.arrayBuffer = async () => new TextEncoder().encode('%PDF').buffer; // jsdom has none
    const drop = new Event('drop', { bubbles: true, cancelable: true });
    Object.defineProperty(drop, 'dataTransfer', { value: { files: [file], types: ['Files'] } });
    await act(() => void root.querySelector('section.chat')!.dispatchEvent(drop));
    await settle();
    await settle(); // the open answer renders after the act that asked
    expect(image()).toBe('http://127.0.0.1:1/a/t/p/1');

    expect(root.querySelector('.source .source-frame.board .source-page')).not.toBeNull(); // skins frame the page outside the scroller like a lesson
    await click('.source-next');
    expect(image()).toBe('http://127.0.0.1:1/a/t/p/2');
    // Focus Mode toggle works from SourceWorkbench header.
    const focusBtn = root.querySelector<HTMLButtonElement>('.source .stage-actions button[aria-label="Focus Mode"]')!;
    expect(focusBtn).not.toBeNull();
    await click(focusBtn);
    expect(root.querySelector('.app')?.classList.contains('focused')).toBe(true);
    expect(focusBtn.getAttribute('aria-pressed')).toBe('true');
    expect(focusBtn.getAttribute('aria-label')).toBe('Leave Focus Mode');
    await click(focusBtn);
    expect(root.querySelector('.app')?.classList.contains('focused')).toBe(false);

    // Step-check scratchpad stays collapsed until the learner invokes step-checking.
    expect(root.querySelector('.source-desk textarea')).toBeNull();
    await click(buttonNamed('Check my step'));
    const pad = root.querySelector<HTMLTextAreaElement>('.source-desk textarea')!;
    expect(pad).not.toBeNull();
    await act(() => {
      pad.value = 'x = 4';
      pad.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click(buttonNamed('Check my step'));
    // No tutor yet: the question waits in the composer.
    const composer = root.querySelector<HTMLTextAreaElement>('.composer textarea')!;
    expect(composer.value).toBe('Check my step on page 2 of sheet.pdf:\nx = 4');

    await click('.composer button[type="submit"]');
    // Still no tutor: the question is staged, then goes out by itself once one is ready.
    expect(root.querySelector('.queued-chip')).not.toBeNull();
    answers.local_engine_status = { installed: true, running: true, loadedModels: ['m'], activeModel: 'm', offlineMode: true };
    await act(() => void document.dispatchEvent(new KeyboardEvent('keydown', { key: 'r', ctrlKey: true, bubbles: true })));
    await settle();
    expect(call).toHaveBeenCalledWith('send_chat_message', expect.objectContaining({ sourcePage: { attachmentId: 'att1', page: 2 }, attachmentIds: ['att1'] }));

    // The chip in the chat brings the file back, on the page it was left.
    await click('.source .stage-actions .icon-button[aria-label="Close"]');
    expect(root.querySelector('.source')).toBeNull();
    await click('.msg-user .chip-open');
    expect(image()).toBe('http://127.0.0.1:1/a/t/p/2');

    // A lesson on the Stage is still there after reading a file from the chat.
    answers.open_explainer_showing = { token: 't', url: 'about:blank', explainer: { id: 'e1', slug: 'waves', title: 'Waves', kind: 'lesson', difficulty: 'intermediate', tags: [], versions: [], links: [], flashcards: [], store: {}, currentVersion: 1, masteryScore: 0, dueCards: 0 } };
    await click('.source .stage-actions .icon-button[aria-label="Close"]');
    answers.search_library = [{ hitType: 'explainer', id: 'e1', explainerId: null, conversationId: null, title: 'Waves', snippet: '', tags: [], rank: 0 }];
    await act(() => void document.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', metaKey: true, bubbles: true })));
    const search = root.querySelector<HTMLInputElement>('dialog input')!;
    await act(() => {
      search.value = 'waves';
      search.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => void (await new Promise((r) => setTimeout(r, 300))));
    await act(() => void search.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })));
    await settle();
    expect(root.querySelector('iframe')!.title).toBe('Waves');

    await click('.msg-user .chip-open');
    expect(root.querySelector('iframe')).toBeNull();
    const arrow = async (key: string) => {
      await act(() => void document.body.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true })));
      await settle();
    };
    await arrow('ArrowLeft');
    expect(image()).toBe('http://127.0.0.1:1/a/t/p/1');
    await arrow('ArrowRight');
    expect(image()).toBe('http://127.0.0.1:1/a/t/p/2');
    await click(buttonNamed('Back to lesson'));
    expect(root.querySelector('.source')).toBeNull();
    expect(root.querySelector('iframe')!.title).toBe('Waves');
  });

  it('drops a course folder recursively and browses pptx slides with speaker notes', async () => {
    HTMLDialogElement.prototype.showModal = function () { this.setAttribute('open', ''); };
    HTMLDialogElement.prototype.close = function () { this.removeAttribute('open'); };
    const kept = new Map<string, string>();
    vi.stubGlobal('localStorage', { getItem: (k: string) => kept.get(k) ?? null, setItem: (k: string, v: string) => void kept.set(k, v) });
    Element.prototype.scrollTo = vi.fn() as never;
    window.matchMedia ??= (() => ({ matches: false, addEventListener() {}, removeEventListener() {} })) as never;
    const deckRecord = {
      id: 'att-pptx',
      conversationId: 'c1',
      messageId: null,
      filename: 'thermo.pptx',
      mimeType: 'application/vnd.openxmlformats-officedocument.presentationml.presentation',
      byteSize: 128,
      pageCount: 3,
      createdAt: 0,
    };
    const answers: Record<string, unknown> = {
      get_settings: { onboardingCompleted: true },
      local_engine_status: { installed: true, running: true, loadedModels: ['m'], activeModel: 'm', offlineMode: true },
      list_subjects_tree: [],
      get_study_stats: { totalExplainers: 0, dueFlashcards: 0 },
      list_conversations: [],
      list_messages: [],
      list_explainers: [],
      profiles_list: { activeProfileId: 'p1', profiles: [{ id: 'p1', name: 'L', color: '#000000', createdAt: 1, lastUsedAt: 1 }] },
      app_update_resume: { conversationId: null },
      create_conversation: { id: 'c1', title: '', activeExplainerId: null },
      upload_attachment: deckRecord,
      open_attachment_showing: {
        attachment: deckRecord,
        kind: 'pptx',
        pages: ['First Law\ndU = Q - W\n\n--- Speaker notes ---\nClarify sign convention.', 'Adiabatic Process\nQ = 0', ''],
        pageImageBase: null,
      },
    };
    call.mockReset();
    call.mockImplementation(async (cmd: string) => answers[cmd] ?? null);

    await act(() => void render(<App />, root));
    await settle();

    const deckFile = new File(['PK'], 'thermo.pptx');
    deckFile.arrayBuffer = async () => new TextEncoder().encode('PK').buffer;
    const junkFile = new File(['mp4'], 'clip.mp4', { type: 'video/mp4' });
    let readOnce = false;
    const dirEntry = {
      isFile: false,
      isDirectory: true,
      name: 'Physics',
      createReader: () => ({
        readEntries: (ok: (entries: unknown[]) => void) => {
          if (readOnce) return ok([]);
          readOnce = true;
          ok([
            { isFile: true, isDirectory: false, name: 'thermo.pptx', file: (cb: (f: File) => void) => cb(deckFile) },
            { isFile: true, isDirectory: false, name: 'clip.mp4', file: (cb: (f: File) => void) => cb(junkFile) },
          ]);
        },
      }),
    };
    const drop = new Event('drop', { bubbles: true, cancelable: true });
    Object.defineProperty(drop, 'dataTransfer', {
      value: {
        files: [],
        types: ['Files'],
        items: [{ kind: 'file', webkitGetAsEntry: () => dirEntry, getAsFile: () => null }],
      },
    });
    await act(() => void root.querySelector('section.chat')!.dispatchEvent(drop));
    await settle();
    await settle();

    expect(call).toHaveBeenCalledWith('upload_attachment', expect.objectContaining({ filename: 'thermo.pptx' }));
    expect(call).not.toHaveBeenCalledWith('upload_attachment', expect.objectContaining({ filename: 'clip.mp4' }));
    await click('.composer .chip-open');
    expect(root.querySelector('.source-slide')?.getAttribute('style')).toBeNull();
    expect(root.querySelector('.source-notes')?.getAttribute('style')).toBeNull();
    expect(root.querySelector('.source-slide')?.textContent).toContain('First Law');
    expect(root.querySelector('.source-notes')?.textContent).toContain('Speaker notes');
    expect(root.querySelector('.source-notes')?.textContent).toContain('Clarify sign convention.');
    expect(root.querySelector('.composer-context')?.textContent).toContain('Slide 1');

    await act(() => void setLocale('es'));
    await settle();
    expect(root.querySelector('.source-notes')?.getAttribute('aria-label')).toBe('Notas del orador');
    expect(root.querySelector('.source-notes-label')?.textContent).toBe('Notas del orador');

    await click('.source-next');
    expect(root.querySelector('.source-slide')?.textContent).toContain('Adiabatic Process');
    expect(root.querySelector('.source-notes')).toBeNull();
    expect(root.querySelector('.composer-context')?.textContent).toContain('Diapositiva 2');

    await click('.source-next');
    expect(root.querySelector('.source-slide-empty')?.textContent).toBe('Diapositiva vacía');
    await act(() => void setLocale('en'));
    await settle();
    expect(root.querySelector('.source-slide-empty')?.textContent).toBe('Empty slide');
  });

  it('migrates localStorage scratchpad drafts into profile-scoped SQLite and isolates profiles', async () => {
    HTMLDialogElement.prototype.showModal = function () { this.setAttribute('open', ''); };
    HTMLDialogElement.prototype.close = function () { this.removeAttribute('open'); };
    const kept = new Map<string, string>([
      ['didactum.scratchPage:att1', '2'],
      ['didactum.scratch:att1:2', 'migrated draft note'],
    ]);
    vi.stubGlobal('localStorage', {
      getItem: (k: string) => kept.get(k) ?? null,
      setItem: (k: string, v: string) => void kept.set(k, v),
      removeItem: (k: string) => void kept.delete(k),
    });
    Element.prototype.scrollTo = vi.fn() as never;
    window.matchMedia ??= (() => ({ matches: false, addEventListener() {}, removeEventListener() {} })) as never;

    let activeProfile = 'p1';
    const record = { id: 'att1', conversationId: null, messageId: null, filename: 'calc.pdf', mimeType: 'application/pdf', byteSize: 4, pageCount: 3, createdAt: 100 };
    const workByProfile = new Map<string, {
      lastPage: number;
      zoom: number;
      hasViewState: boolean;
      pages: Map<number, { notes: string; inkStrokes: [number, number][][] }>;
    }>();
    const getWork = (pid: string) => {
      let state = workByProfile.get(pid);
      if (!state) {
        state = { lastPage: 1, zoom: 1, hasViewState: false, pages: new Map() };
        workByProfile.set(pid, state);
      }
      return state;
    };
    const serializeWork = (pid: string) => {
      const w = getWork(pid);
      return {
        attachmentId: 'att1',
        lastPage: w.lastPage,
        zoom: w.zoom,
        hasViewState: w.hasViewState,
        pages: [...w.pages.entries()].map(([page, p]) => ({ page, notes: p.notes, inkStrokes: p.inkStrokes, updatedAt: 1 })),
        lessons: [],
      };
    };

    call.mockReset();
    call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'get_settings') return { onboardingCompleted: true };
      if (cmd === 'local_engine_status') return { installed: false, running: false, loadedModels: [], activeModel: null, offlineMode: true };
      if (cmd === 'list_subjects_tree') return [];
      if (cmd === 'get_study_stats') return { totalExplainers: 0, dueFlashcards: 0 };
      if (cmd === 'list_conversations' || cmd === 'list_messages' || cmd === 'list_explainers') return [];
      if (cmd === 'list_attachments') return [record];
      if (cmd === 'profiles_list') {
        return {
          activeProfileId: activeProfile,
          profiles: [
            { id: 'p1', name: 'A', color: '#000000', createdAt: 1, lastUsedAt: 1 },
            { id: 'p2', name: 'B', color: '#111111', createdAt: 1, lastUsedAt: 1 },
          ],
        };
      }
      if (cmd === 'app_update_resume') return { conversationId: null };
      if (cmd === 'open_attachment_showing') {
        return { attachment: record, kind: 'pdf', pages: ['p1', 'p2', 'p3'], pageImageBase: null, work: serializeWork(activeProfile) };
      }
      if (cmd === 'get_source_work') return serializeWork(activeProfile);
      if (cmd === 'save_source_work') {
        const w = getWork(activeProfile);
        if (typeof args?.lastPage === 'number') {
          w.lastPage = args.lastPage;
          w.hasViewState = true;
        }
        if (typeof args?.zoom === 'number') {
          w.zoom = args.zoom;
          w.hasViewState = true;
        }
        if (typeof args?.page === 'number') {
          const cur = w.pages.get(args.page) ?? { notes: '', inkStrokes: [] };
          w.pages.set(args.page, {
            notes: typeof args.notes === 'string' ? args.notes : cur.notes,
            inkStrokes: Array.isArray(args.inkStrokes) ? (args.inkStrokes as [number, number][][]) : cur.inkStrokes,
          });
        }
        return serializeWork(activeProfile);
      }
      return null;
    });

    await act(() => void render(<App />, root));
    await settle();

    // Reopen from Library Sources shelf.
    await click('.source-card .card-open');
    expect(root.querySelector<HTMLInputElement>('.source-page-input')?.value).toBe('2');
    expect(root.querySelector('.source-page pre')?.textContent).toBe('p2');
    // Legacy localStorage keys were migrated into SQLite and removed globally.
    expect(kept.has('didactum.scratchPage:att1')).toBe(false);
    expect(kept.has('didactum.scratch:att1:2')).toBe(false);
    expect(getWork('p1').pages.get(2)?.notes).toBe('migrated draft note');

    await click(buttonNamed('Check my step'));
    expect(root.querySelector<HTMLTextAreaElement>('.source-desk textarea')?.value).toBe('migrated draft note');

    // Zoom changes persist per profile in SQLite.
    await click('.source .stage-zoom-btn[aria-label="Zoom in"]');
    expect(root.querySelector('.source .stage-zoom-pct')?.textContent).toBe('115%');
    expect(getWork('p1').zoom).toBe(1.15);

    // Switching to profile p2 starts clean (no cross-profile scratchpad bleed).
    activeProfile = 'p2';
    await act(async () => void emitProfileSwitched?.());
    await settle();
    await click('.source-card .card-open');
    expect(root.querySelector<HTMLInputElement>('.source-page-input')?.value).toBe('1');
    expect(root.querySelector('.source .stage-zoom-pct')?.textContent).toBe('100%');
    await click(buttonNamed('Check my step'));
    expect(root.querySelector<HTMLTextAreaElement>('.source-desk textarea')?.value).toBe('');
  });

  it('opens Library Sources, jumps pages, toggles ink canvas for Check my step, and navigates bidirectional source-lesson chips', async () => {
    HTMLDialogElement.prototype.showModal = function () { this.setAttribute('open', ''); };
    HTMLDialogElement.prototype.close = function () { this.removeAttribute('open'); };
    vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => {}, removeItem: () => {} });
    Element.prototype.scrollTo = vi.fn() as never;
    window.matchMedia ??= (() => ({ matches: false, addEventListener() {}, removeEventListener() {} })) as never;
    const origGetContext = HTMLCanvasElement.prototype.getContext;
    const origToDataURL = HTMLCanvasElement.prototype.toDataURL;
    HTMLCanvasElement.prototype.getContext = (() => null) as never;
    HTMLCanvasElement.prototype.toDataURL = (() => 'data:image/png;base64,iVBORw0KGgo=') as never;

    try {
      const record = { id: 'att-bio', conversationId: 'c1', messageId: null, filename: 'cells.pdf', mimeType: 'application/pdf', byteSize: 40, pageCount: 3, createdAt: 100 };
      const lessonLink = {
        attachmentId: 'att-bio',
        page: 3,
        explainerId: 'exp-cell',
        explainerSlug: 'cell-respiration',
        explainerTitle: 'Cell Respiration',
        explainerKind: 'lesson',
        explainerMastery: 0.4,
        createdAt: 100,
      };
      const sourceLink = {
        attachmentId: 'att-bio',
        filename: 'cells.pdf',
        page: 3,
        pageCount: 3,
        sourceApp: null,
        createdAt: 100,
      };
      let savedLastPage = 1;
      let savedStrokes: [number, number][][] = [];

      call.mockReset();
      call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
        if (cmd === 'get_settings') return { onboardingCompleted: true };
        if (cmd === 'local_engine_status') return { installed: true, running: true, loadedModels: ['m'], activeModel: 'm', offlineMode: false };
        if (cmd === 'list_subjects_tree') return [];
        if (cmd === 'get_study_stats') return { totalExplainers: 1, dueFlashcards: 0 };
        if (cmd === 'list_conversations' || cmd === 'list_messages' || cmd === 'list_explainers' || cmd === 'list_open_misconceptions') return [];
        if (cmd === 'list_attachments') return [record];
        if (cmd === 'profiles_list') return { activeProfileId: 'p1', profiles: [{ id: 'p1', name: 'L', color: '#000000', createdAt: 1, lastUsedAt: 1 }] };
        if (cmd === 'app_update_resume') return { conversationId: null };
        if (cmd === 'create_conversation') return { id: 'c1', title: '', activeExplainerId: null };
        if (cmd === 'open_attachment_showing') {
          return {
            attachment: record,
            kind: 'pdf',
            pages: ['Page 1 intro', 'Page 2 glycolysis', 'Page 3 ATP yield'],
            pageImageBase: null,
            work: {
              attachmentId: 'att-bio',
              lastPage: savedLastPage,
              zoom: 1,
              hasViewState: savedLastPage !== 1,
              pages: savedStrokes.length ? [{ page: 3, notes: '', inkStrokes: savedStrokes, updatedAt: 1 }] : [],
              lessons: [lessonLink],
            },
          };
        }
        if (cmd === 'save_source_work') {
          if (typeof args?.lastPage === 'number') savedLastPage = args.lastPage;
          if (Array.isArray(args?.inkStrokes)) savedStrokes = args.inkStrokes as [number, number][][];
          return {
            attachmentId: 'att-bio',
            lastPage: savedLastPage,
            zoom: 1,
            hasViewState: true,
            pages: savedStrokes.length ? [{ page: 3, notes: '', inkStrokes: savedStrokes, updatedAt: 1 }] : [],
            lessons: [lessonLink],
          };
        }
        if (cmd === 'open_explainer_showing') {
          return {
            token: 'tok',
            url: 'about:blank',
            explainer: { id: 'exp-cell', slug: 'cell-respiration', title: 'Cell Respiration', kind: 'lesson', difficulty: 'intermediate', tags: [], versions: [], links: [], flashcards: [], store: {}, currentVersion: 1, masteryScore: 0.4, dueCards: 0 },
            sources: [sourceLink],
          };
        }
        if (cmd === 'send_chat_message') {
          return { userMessage: { id: 'm1', conversationId: 'c1', role: 'user', content: 'q', reasoning: null, toolCalls: [], attachments: [], createdAt: 0 } };
        }
        return null;
      });

      await act(() => void render(<App />, root));
      await settle();

      // Switch to Library Sources view via LibraryView Kind filter.
      const kindSelect = root.querySelector<HTMLSelectElement>('select[aria-label="Kind"]')!;
      await act(() => {
        kindSelect.value = 'sources';
        kindSelect.dispatchEvent(new Event('change', { bubbles: true }));
      });
      await settle();
      expect(root.querySelector('.library h1')?.textContent).toBe('Sources');
      expect(root.querySelector('.source-card .card-open')?.textContent).toBe('cells.pdf');

      // Open the source and jump directly to page 3 via header page jump input.
      await click('.source-card .card-open');
      const jump = root.querySelector<HTMLInputElement>('.source-page-input')!;
      await act(() => {
        jump.value = '3';
        jump.dispatchEvent(new Event('input', { bubbles: true }));
        jump.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      });
      await settle();
      expect(root.querySelector('.source-page pre')?.textContent).toBe('Page 3 ATP yield');

      // Toggle inline ink canvas, draw strokes, undo one, and submit Check my step with ink.
      await click('.source-ink-toggle');
      const canvas = root.querySelector<HTMLCanvasElement>('.source-ink')!;
      expect(canvas).not.toBeNull();
      const drawStroke = async (x1: number, y1: number, x2: number, y2: number) => {
        await act(async () => {
          canvas.dispatchEvent(new MouseEvent('pointerdown', { clientX: x1, clientY: y1, bubbles: true }));
          canvas.dispatchEvent(new MouseEvent('pointermove', { clientX: x2, clientY: y2, bubbles: true }));
          canvas.dispatchEvent(new MouseEvent('pointerup', { clientX: x2, clientY: y2, bubbles: true }));
        });
        await settle();
      };
      await drawStroke(10, 10, 40, 40);
      await drawStroke(50, 50, 80, 80);
      expect(savedStrokes).toHaveLength(2);
      await click('.source-ink-undo');
      expect(savedStrokes).toHaveLength(1);

      await click(buttonNamed('Check my step'));
      expect(call).toHaveBeenCalledWith(
        'send_chat_message',
        expect.objectContaining({
          sourcePage: { attachmentId: 'att-bio', page: 3 },
          ink: 'data:image/png;base64,iVBORw0KGgo=',
        }),
      );

      // Bidirectional chips: jump from SourceWorkbench page 3 -> derived lesson -> back to page 3.
      const lessonChip = root.querySelector<HTMLButtonElement>('.source-lesson-chip')!;
      expect(lessonChip.textContent).toContain('Cell Respiration');
      await click(lessonChip);
      expect(root.querySelector('iframe')?.title).toBe('Cell Respiration');

      const sourceChip = root.querySelector<HTMLButtonElement>('.source-link-chip')!;
      expect(sourceChip.textContent).toContain('cells.pdf · p. 3');
      await click(sourceChip);
      expect(root.querySelector('.source-page pre')?.textContent).toBe('Page 3 ATP yield');
    } finally {
      HTMLCanvasElement.prototype.getContext = origGetContext;
      HTMLCanvasElement.prototype.toDataURL = origToDataURL;
    }
  });
});
