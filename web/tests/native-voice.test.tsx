// @vitest-environment jsdom
// Guards offline dictation and native voice playback across ExplainerStage, SourceWorkbench, and ChatPane.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
  subscribeEvents: () => () => {},
  recordCastTranscript: vi.fn(async () => ({})),
  startPhoneDrop: vi.fn(),
  stopPhoneDrop: vi.fn(async () => ({ ok: true })),
}));

import { ChatPane } from '../src/components/ChatPane';
import { ExplainerStage } from '../src/components/ExplainerStage';
import { SourceWorkbench } from '../src/components/SourceWorkbench';
import type { Chat } from '../src/hooks/useChat';
import { useVoiceInput, type VoiceInputState } from '../src/hooks/useVoiceInput';
import { setLocale } from '../src/i18n';
import { stopSpeech } from '../src/lib/speech';
import type { ExplainerDetail } from '../src/types';

let host: HTMLElement;
let voice: VoiceInputState;
const heard: [string, boolean][] = [];

function Probe() {
  voice = useVoiceInput({ lang: 'fr', onTranscript: (text, isFinal) => heard.push([text, isFinal]) });
  return null;
}

const flush = (ms = 250) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });

beforeEach(() => {
  vi.useFakeTimers();
  setLocale('en');
  heard.length = 0;
  call.mockReset();
  Element.prototype.scrollTo = vi.fn() as never;
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  host = document.createElement('div');
  document.body.appendChild(host);
  render(<Probe />, host);
});

afterEach(async () => {
  await stopSpeech();
  render(null, host);
  host.remove();
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  delete (window as unknown as Record<string, unknown>).webkitSpeechRecognition;
  vi.useRealTimers();
});

describe('native dictation', () => {
  it('streams interim then final text from the on-device recognizer', async () => {
    const snaps = [
      { seq: 2, text: 'bonjour', final: false, state: 'listening', error: '' },
      { seq: 3, text: 'bonjour tout le monde', final: true, state: 'ended', error: '' },
    ];
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'cast_speech_status') return { available: true };
      if (cmd === 'voice_dictation_start') return { started: true };
      if (cmd === 'voice_dictation_poll') return snaps.shift() ?? snaps[0];
      return {};
    });
    await flush();
    expect(voice.supported).toBe(true);
    await act(async () => voice.toggle());
    await flush();
    expect(call).toHaveBeenCalledWith('voice_dictation_start', { lang: 'fr' });
    await flush();
    await flush();
    expect(heard).toEqual([
      ['bonjour', false],
      ['bonjour tout le monde', true],
    ]);
    expect(voice.listening).toBe(false);
    expect(call).toHaveBeenCalledWith('voice_dictation_stop');
  });

  it('falls back to the web recognizer when the app refuses to listen', async () => {
    const started = vi.fn();
    (window as unknown as Record<string, unknown>).webkitSpeechRecognition = class {
      start = started;
      stop() {}
    };
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'cast_speech_status') return { available: true };
      if (cmd === 'voice_dictation_start') return { started: false };
      return {};
    });
    await flush();
    await act(async () => voice.toggle());
    await flush();
    expect(started).toHaveBeenCalledTimes(1);
    expect(voice.listening).toBe(true);
  });
});

describe('study surface voice playback', () => {
  it('ExplainerStage reads deck slide notes via speak_text and advances slides when each beat finishes', async () => {
    const detail = {
      id: 'exp-deck',
      slug: 'orbits',
      title: 'Orbital Mechanics',
      kind: 'lesson',
      difficulty: 'intermediate',
      summary: '',
      subjectId: null,
      subjectName: null,
      subjectColor: null,
      topicId: null,
      topicName: null,
      tags: [],
      pinned: false,
      masteryScore: 0,
      currentVersion: 1,
      dueCards: 0,
      createdAt: 0,
      updatedAt: 0,
      lastStudiedAt: null,
      state: {},
      stateRevision: 0,
      store: {},
      versions: [{ version: 1, note: '', createdAt: 0 }],
      flashcards: [],
      links: [],
    } as unknown as ExplainerDetail;

    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'open_explainer_showing') return { token: 't', url: 'about:blank', explainer: detail };
      if (cmd === 'speak_text') return { spoken: true };
      if (cmd === 'speak_stop') return { wasSpeaking: true };
      return {};
    });

    const stageHost = document.createElement('div');
    document.body.appendChild(stageHost);
    render(
      <ExplainerStage
        target={{ idOrSlug: 'exp-deck' }}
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
        onShortcut={() => {}}
        onOpenLink={() => {}}
        onReview={() => {}}
      />,
      stageHost,
    );
    await flush(20);

    const iframe = stageHost.querySelector('iframe')!;
    let pagePort: MessagePort | null = null;
    const frameWin = {
      postMessage: (_data: unknown, _target: string, ports?: MessagePort[]) => {
        if (ports?.[0]) pagePort = ports[0];
      },
      close: () => {},
    };
    Object.defineProperty(iframe, 'contentWindow', { value: frameWin, configurable: true });
    const receivedCmds: string[] = [];
    window.dispatchEvent(new MessageEvent('message', { source: frameWin as unknown as Window, data: { type: 'didactum:hello', explainerId: 'exp-deck' } }));
    expect(pagePort).not.toBeNull();
    pagePort!.onmessage = (ev) => {
      if (ev.data?.type === 'didactum:deck_cmd') receivedCmds.push(ev.data.action);
    };

    // Report slide 1 of 2
    pagePort!.postMessage({
      type: 'didactum:deck_state',
      state: { slideIndex: 0, slideCount: 2, buildStep: 0, buildCount: 0, title: 'Launch', notes: 'Ignite first stage.' },
    });
    await flush(20);

    const listenBtn = stageHost.querySelector<HTMLButtonElement>('.stage-listen')!;
    expect(listenBtn).not.toBeNull();
    await act(() => void listenBtn.click());
    await flush(20);
    expect(listenBtn.getAttribute('aria-pressed')).toBe('true');
    expect(call).toHaveBeenCalledWith('speak_text', { text: 'Ignite first stage.', lang: 'en' });

    // Beat 1 finishes -> advances deck to next slide
    await flush(3000);
    expect(receivedCmds).toEqual(['next']);

    // Frame reports slide 2 of 2 -> automatically speaks slide 2 notes
    pagePort!.postMessage({
      type: 'didactum:deck_state',
      state: { slideIndex: 1, slideCount: 2, buildStep: 0, buildCount: 0, title: 'Orbit', notes: 'Circularize.' },
    });
    await flush(20);
    expect(call).toHaveBeenCalledWith('speak_text', { text: 'Circularize.', lang: 'en' });

    // Final slide finishes -> stops listening without advancing further
    await flush(3000);
    expect(receivedCmds).toEqual(['next']);
    expect(listenBtn.getAttribute('aria-pressed')).toBe('false');

    // Non-deck readable text fallback via bridge
    pagePort!.postMessage({ type: 'didactum:deck_state', state: null });
    pagePort!.postMessage({ type: 'didactum:readable_text', text: 'Active stepper section prose.' });
    await flush(20);
    await act(() => void listenBtn.click());
    await flush(20);
    expect(call).toHaveBeenCalledWith('speak_text', { text: 'Active stepper section prose.', lang: 'en' });
    await act(() => void listenBtn.click());
    await flush(20);
    expect(call).toHaveBeenCalledWith('speak_stop');

    render(null, stageHost);
    stageHost.remove();
  });

  it('SourceWorkbench speaks shown.pages[page - 1] and cancels cleanly on page turn or close', async () => {
    const kept = new Map<string, string>();
    vi.stubGlobal('localStorage', { getItem: (k: string) => kept.get(k) ?? null, setItem: (k: string, v: string) => void kept.set(k, v) });
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'open_attachment_showing') {
        return {
          attachment: { id: 'att1', conversationId: 'c1', messageId: null, filename: 'notes.pdf', mimeType: 'application/pdf', byteSize: 4, pageCount: 2, createdAt: 0 },
          kind: 'pdf',
          pages: ['Page one explanation.', 'Page two summary.'],
        };
      }
      if (cmd === 'speak_text') return { spoken: true };
      if (cmd === 'speak_stop') return { wasSpeaking: true };
      return {};
    });

    const onClose = vi.fn();
    const wbHost = document.createElement('div');
    document.body.appendChild(wbHost);
    render(<SourceWorkbench attachmentId="att1" tutorName="Tutor" onAsk={() => {}} onClose={onClose} />, wbHost);
    await flush(20);

    const speakBtn = () => wbHost.querySelector<HTMLButtonElement>('.source-speak')!;
    expect(speakBtn()).not.toBeNull();
    await act(() => void speakBtn().click());
    await flush(20);
    expect(speakBtn().getAttribute('aria-pressed')).toBe('true');
    expect(call).toHaveBeenCalledWith('speak_text', { text: 'Page one explanation.', lang: 'en' });

    // Turning the page cancels active speech cleanly.
    call.mockClear();
    await act(() => void wbHost.querySelector<HTMLButtonElement>('.source-next')!.click());
    await flush(20);
    expect(call).toHaveBeenCalledWith('speak_stop');
    expect(speakBtn().getAttribute('aria-pressed')).toBe('false');

    // Speak page 2, then close cancels speech cleanly.
    call.mockClear();
    await act(() => void speakBtn().click());
    await flush(20);
    expect(call).toHaveBeenCalledWith('speak_text', { text: 'Page two summary.', lang: 'en' });
    await act(() => void wbHost.querySelector<HTMLButtonElement>('.stage-actions [aria-label="Close"]')!.click());
    await flush(20);
    expect(call).toHaveBeenCalledWith('speak_stop');
    expect(onClose).toHaveBeenCalledTimes(1);

    render(null, wbHost);
    wbHost.remove();
  });

  it('ChatPane auto-submits dictated questions on final pause, speaks tutor reply, and cancels on typing or Stop', async () => {
    const snaps = [{ seq: 2, text: 'Why is the sky blue?', final: true, state: 'ended', error: '' }];
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'cast_speech_status') return { available: true };
      if (cmd === 'voice_dictation_start') return { started: true };
      if (cmd === 'voice_dictation_poll') return snaps.shift() ?? snaps[0];
      if (cmd === 'speak_text') return { spoken: true };
      if (cmd === 'speak_stop') return { wasSpeaking: true };
      return {};
    });

    const chatHost = document.createElement('div');
    document.body.appendChild(chatHost);
    const send = vi.fn(async () => {});
    const stop = vi.fn(async () => {});
    const setDraft = vi.fn();
    const baseChat = {
      conversations: [],
      activeId: 'c1',
      messages: [],
      turn: undefined,
      draft: '',
      attachments: [],
      focusRequest: 0,
      setDraft,
      prefill: vi.fn(),
      select: vi.fn(async () => {}),
      remove: vi.fn(async () => {}),
      addFiles: vi.fn(async () => {}),
      removeAttachment: vi.fn(),
      ingestAirDrop: vi.fn(),
      send,
      retry: vi.fn(),
      stop,
      handleEvent: vi.fn(() => null),
      refresh: vi.fn(async () => {}),
      resync: vi.fn(async () => {}),
      refreshConversations: vi.fn(async () => {}),
    } as unknown as Chat;

    const renderPane = (over: Partial<Chat> = {}) =>
      render(
        <ChatPane
          chat={{ ...baseChat, ...over }}
          aiReady
          tutorName="Tutor"
          activeExplainer={null}
          onOpenExplainer={() => {}}
          thinking={false}
          onThinking={() => {}}
        />,
        chatHost,
      );

    renderPane();
    await flush(250);

    // Start dictation -> final transcript -> pause auto-submits.
    const micBtn = chatHost.querySelector<HTMLButtonElement>('button[title="Mic"]')!;
    await act(() => void micBtn.click());
    await flush(250);
    await flush(250);
    expect(setDraft).toHaveBeenCalledWith('Why is the sky blue?');
    expect(send).not.toHaveBeenCalled();

    await flush(1050);
    expect(send).toHaveBeenCalledWith('Why is the sky blue?', expect.objectContaining({ fromComposer: true }));

    // Tutor reply finishes -> spoken aloud via speak_text.
    renderPane({
      turn: { turnId: 't', status: 'done', text: 'Rayleigh scattering scatters shorter blue wavelengths.', thinking: '', tools: [], error: null },
    });
    await flush(20);
    expect(call).toHaveBeenCalledWith('speak_text', {
      text: 'Rayleigh scattering scatters shorter blue wavelengths.',
      lang: 'en',
    });

    // Pressing Stop while reply is speaking cancels speech immediately.
    const stopSpeakBtn = chatHost.querySelector<HTMLButtonElement>('button[aria-label="Stop speaking"]')!;
    expect(stopSpeakBtn).not.toBeNull();
    call.mockClear();
    await act(() => void stopSpeakBtn.click());
    await flush(20);
    expect(call).toHaveBeenCalledWith('speak_stop');

    // Dictate another question, let reply start speaking, then typing cancels speech immediately.
    snaps.push({ seq: 3, text: 'What about sunsets?', final: true, state: 'ended', error: '' });
    send.mockClear();
    await act(() => void micBtn.click());
    await flush(250);
    await flush(250);
    await flush(1050);
    expect(send).toHaveBeenCalledWith('What about sunsets?', expect.objectContaining({ fromComposer: true }));

    renderPane({ turn: { turnId: 't', status: 'streaming', text: 'At sunset', thinking: '', tools: [], error: null } });
    renderPane({ turn: { turnId: 't', status: 'done', text: 'Red light travels farther through the atmosphere.', thinking: '', tools: [], error: null } });
    await flush(20);
    expect(call).toHaveBeenCalledWith('speak_text', {
      text: 'Red light travels farther through the atmosphere.',
      lang: 'en',
    });

    call.mockClear();
    const area = chatHost.querySelector('textarea')!;
    await act(() => {
      area.value = 'Actually';
      area.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await flush(20);
    expect(call).toHaveBeenCalledWith('speak_stop');

    render(null, chatHost);
    chatHost.remove();
  });
});
