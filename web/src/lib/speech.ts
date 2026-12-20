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
export const spokenText = (text: string): string =>
  text
    .replace(/!\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
    .replace(/[`*_#>$\\]/g, '')
    .replace(/\s+/g, ' ')
    .trim();

export interface SpeakOptions {
  lang?: string;
  rate?: number;
  /** Called only when the utterance completes naturally (never on stop/replace). */
  onEnd?: () => void;
  /** Called if this utterance is stopped or replaced before completing. */
  onCancel?: () => void;
}

let speechGen = 0;
let speaking = false;
let endTimer: ReturnType<typeof setTimeout> | null = null;
let activeCancel: (() => void) | null = null;
const speechListeners = new Set<(speaking: boolean) => void>();

const setSpeakingState = (next: boolean): void => {
  if (speaking === next) return;
  speaking = next;
  for (const listener of speechListeners) listener(next);
};

export const isSpeaking = (): boolean => speaking;

export function subscribeSpeech(listener: (active: boolean) => void): () => void {
  speechListeners.add(listener);
  return () => void speechListeners.delete(listener);
}

/** Estimates playback duration for async native AVSpeechSynthesizer utterances. */
export function estimateSpeechMs(text: string, rate?: number): number {
  const words = text.split(/\s+/).filter(Boolean).length;
  const base = Math.max(1200, Math.max(words * 380, text.length * 60) + 400);
  return rate && rate > 0 ? Math.max(800, Math.round(base / (rate * 2))) : base;
}

function clearActiveSpeech(notifyCancel: boolean): void {
  speechGen += 1;
  if (endTimer) {
    clearTimeout(endTimer);
    endTimer = null;
  }
  const cancel = activeCancel;
  activeCancel = null;
  setSpeakingState(false);
  if (notifyCancel) cancel?.();
}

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
 * Speaks `text` aloud via the desktop app's native voice on macOS or browser speechSynthesis.
 * Interrupts any active speech cleanly and invokes `onEnd` on natural completion.
 */
export async function speakText(text: string, opts: SpeakOptions = {}): Promise<boolean> {
  const clean = spokenText(text);
  clearActiveSpeech(true);
  if (!clean) return false;

  const myGen = ++speechGen;
  activeCancel = opts.onCancel ?? null;
  setSpeakingState(true);

  if (native()) {
    try {
      const { spoken } = await call<{ spoken: boolean }>('speak_text', {
        text: clean,
        lang: opts.lang,
        ...(opts.rate !== undefined ? { rate: opts.rate } : {}),
      });
      if (myGen !== speechGen) return false;
      if (spoken) {
        endTimer = setTimeout(() => {
          if (myGen !== speechGen) return;
          endTimer = null;
          activeCancel = null;
          setSpeakingState(false);
          opts.onEnd?.();
        }, estimateSpeechMs(clean, opts.rate));
        return true;
      }
      // No voice for this language: let the browser try its own.
    } catch {
      if (myGen !== speechGen) return false;
      // Fall through to the browser voice.
    }
  }

  const synth = typeof window !== 'undefined' ? window.speechSynthesis : undefined;
  const Utterance = typeof SpeechSynthesisUtterance !== 'undefined' ? SpeechSynthesisUtterance : undefined;
  if (!synth || !Utterance) {
    if (myGen === speechGen) {
      activeCancel = null;
      setSpeakingState(false);
    }
    return false;
  }
  if (synth.speaking) synth.cancel();
  const utterance = new Utterance(clean);
  if (opts.lang) utterance.lang = opts.lang;
  if (opts.rate && opts.rate > 0) utterance.rate = opts.rate;
  const finish = () => {
    if (myGen !== speechGen) return;
    activeCancel = null;
    setSpeakingState(false);
    opts.onEnd?.();
  };
  utterance.onend = finish;
  utterance.onerror = finish;
  synth.speak(utterance);
  return true;
}

/** Stops any active native or browser speech and cancels pending beat timers. */
export async function stopSpeech(): Promise<boolean> {
  const wasLocal = speaking;
  clearActiveSpeech(true);

  let nativeWas = false;
  if (native()) {
    try {
      const { wasSpeaking } = await call<{ wasSpeaking: boolean }>('speak_stop');
      nativeWas = wasSpeaking === true;
    } catch {
      // Ignore stop errors.
    }
  }
  const synth = typeof window !== 'undefined' ? window.speechSynthesis : undefined;
  let browserWas = false;
  if (synth?.speaking) {
    browserWas = true;
    synth.cancel();
  }
  return wasLocal || nativeWas || browserWas;
}

/**
 * Reads `text` aloud, or stops the voice when it is already speaking. Uses the system voice through
 * the app on macOS and the browser voice elsewhere.
 */
export async function toggleSpeech(text: string, lang?: string): Promise<boolean> {
  if (await stopSpeech()) return false;
  return speakText(text, { lang });
}
