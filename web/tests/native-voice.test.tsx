// @vitest-environment jsdom
// Guards offline dictation: the desktop app's on-device recognizer is used first and streams interim
// text, and a refusal (missing TCC keys, no on-device model) falls back to the web recognizer.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', () => ({ call }));

import { useVoiceInput, type VoiceInputState } from '../src/hooks/useVoiceInput';

let host: HTMLElement;
let voice: VoiceInputState;
const heard: [string, boolean][] = [];

function Probe() {
  voice = useVoiceInput({ lang: 'fr', onTranscript: (text, isFinal) => heard.push([text, isFinal]) });
  return null;
}

const flush = () => act(async () => { await vi.advanceTimersByTimeAsync(250); });

beforeEach(() => {
  vi.useFakeTimers();
  heard.length = 0;
  call.mockReset();
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  host = document.createElement('div');
  render(<Probe />, host);
});

afterEach(() => {
  render(null, host);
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
