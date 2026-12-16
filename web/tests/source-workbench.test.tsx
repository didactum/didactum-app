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

    await click('.source-next');
    expect(image()).toBe('http://127.0.0.1:1/a/t/p/2');
    const pad = root.querySelector<HTMLTextAreaElement>('.source-desk textarea')!;
    await act(() => {
      pad.value = 'x = 4';
      pad.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click(buttonNamed('Check my step'));
    // No tutor yet: the question waits in the composer.
    const composer = root.querySelector<HTMLTextAreaElement>('.composer textarea')!;
    expect(composer.value).toBe('Check my step on page 2 of sheet.pdf:\nx = 4');

    await click('.composer button[type="submit"]');
    expect(call).toHaveBeenCalledWith('send_chat_message', expect.objectContaining({ sourcePage: { attachmentId: 'att1', page: 2 }, attachmentIds: ['att1'] }));

    // The chip in the chat brings the file back, on the page it was left.
    await click('.source .stage-actions .icon-button[aria-label="Close"]');
    expect(root.querySelector('.source')).toBeNull();
    await click('.msg-user .chip-open');
    expect(image()).toBe('http://127.0.0.1:1/a/t/p/2');
  });
});
