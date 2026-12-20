// @vitest-environment jsdom
// A dropped worksheet with no tutor running: it opens on the Stage, and the learner's next
// question carries the page they are looking at.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());

vi.mock('../src/api', async (original) => ({
  ...(await original<typeof import('../src/api')>()),
  call,
  subscribeEvents: () => () => {},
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
      omlx_status: { installed: false, running: false, loadedModels: [], activeModel: null, offlineMode: true },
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
    answers.omlx_status = { installed: true, running: true, loadedModels: ['m'], activeModel: 'm', offlineMode: true };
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
      omlx_status: { installed: true, running: true, loadedModels: ['m'], activeModel: 'm', offlineMode: true },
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
});
