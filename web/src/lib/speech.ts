import { call } from '../api';

const native = (): boolean => typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

export interface DictationSnapshot {
  seq: number;
  text: string;
  final: boolean;
  state: 'idle' | 'starting' | 'listening' | 'ended' | 'error' | string;
  error: string;
}

/** Strips markdown marks so the voice reads words, not syntax. */
export const spokenText = (text: string): string => text.replace(/[`*_#>$\\]/g, '').trim();

/** On-device dictation is on offer only inside the desktop app, once its bundle may use speech. */
let nativeDictation: Promise<boolean> | null = null;
export function nativeDictationAvailable(): Promise<boolean> {
  if (!native()) return Promise.resolve(false);
  nativeDictation ??= call<{ available: boolean }>('cast_speech_status').then(
    (s) => s.available === true,
    () => false,
  );
  return nativeDictation;
}

/** Starts native capture; false means the page should use the web recognizer instead. */
export async function startNativeDictation(lang: string): Promise<boolean> {
  try {
    const r = await call<{ started: boolean }>('voice_dictation_start', { lang });
    return r.started === true;
  } catch {
    return false;
  }
}

export const pollNativeDictation = (): Promise<DictationSnapshot> =>
  call<DictationSnapshot>('voice_dictation_poll');

export const stopNativeDictation = (): Promise<unknown> => call('voice_dictation_stop').catch(() => {});

/**
 * Reads `text` aloud, or stops the voice when it is already speaking. Uses the system voice through
 * the app on macOS and the browser voice elsewhere.
 */
export async function toggleSpeech(text: string, lang?: string): Promise<void> {
  const clean = spokenText(text);
  if (native()) {
    try {
      const { wasSpeaking } = await call<{ wasSpeaking: boolean }>('speak_stop');
      if (wasSpeaking || !clean) return;
      const { spoken } = await call<{ spoken: boolean }>('speak_text', { text: clean, lang });
      if (spoken) return;
      // No voice for this language: let the browser try its own.
    } catch {
      // Fall through to the browser voice.
    }
  }
  const synth = typeof window !== 'undefined' ? window.speechSynthesis : undefined;
  if (!synth) return;
  if (synth.speaking) return synth.cancel();
  if (!clean) return;
  const utterance = new SpeechSynthesisUtterance(clean);
  if (lang) utterance.lang = lang;
  synth.speak(utterance);
}
