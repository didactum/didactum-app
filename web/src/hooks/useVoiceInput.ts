import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import {
  nativeDictationAvailable,
  pollNativeDictation,
  startNativeDictation,
  stopNativeDictation,
} from '../lib/speech';

interface SpeechRecognitionAlternativeLike {
  transcript?: string;
}

interface SpeechRecognitionResultLike {
  isFinal: boolean;
  length: number;
  [index: number]: SpeechRecognitionAlternativeLike | undefined;
}

interface SpeechRecognitionEventLike {
  resultIndex: number;
  results: {
    length: number;
    [index: number]: SpeechRecognitionResultLike | undefined;
  };
}

interface SpeechRecognitionLike {
  continuous: boolean;
  interimResults: boolean;
  lang: string;
  onresult: ((event: SpeechRecognitionEventLike) => void) | null;
  onerror: ((event: { error?: string }) => void) | null;
  onend: (() => void) | null;
  start(): void;
  stop(): void;
}

type SpeechRecognitionCtor = new () => SpeechRecognitionLike;

function getSpeechRecognitionCtor(): SpeechRecognitionCtor | null {
  if (typeof window === 'undefined') return null;
  const win = window as unknown as {
    SpeechRecognition?: SpeechRecognitionCtor;
    webkitSpeechRecognition?: SpeechRecognitionCtor;
  };
  return win.SpeechRecognition ?? win.webkitSpeechRecognition ?? null;
}

export interface VoiceInputOptions {
  lang?: string;
  onTranscript: (text: string, isFinal: boolean, startedAtMs: number, endedAtMs: number) => void;
  onError?: (message: string) => void;
}

export interface VoiceInputState {
  supported: boolean;
  listening: boolean;
  interim: string;
  toggle: () => void;
  stop: () => void;
}

/**
 * Voice input that prefers the Mac's on-device recognizer (through the desktop app) and falls back
 * to the Web Speech API. Degrades cleanly to `supported: false` where neither exists.
 */
const NATIVE_POLL_MS = 200;
const FATAL_SPEECH_ERRORS = new Set([
  'not-allowed',
  'service-not-allowed',
  'audio-capture',
  'language-not-supported',
  'network',
]);
const MAX_CONSECUTIVE_EMPTY_RESTARTS = 3;

export function useVoiceInput(options: VoiceInputOptions): VoiceInputState {
  const [nativeReady, setNativeReady] = useState(false);
  const supported = nativeReady || getSpeechRecognitionCtor() !== null;
  const [listening, setListening] = useState(false);
  const [interim, setInterim] = useState('');
  const recRef = useRef<SpeechRecognitionLike | null>(null);
  const activeRef = useRef(false);
  const startedAtRef = useRef(0);
  const emptyRestartsRef = useRef(0);
  const sessionRef = useRef<object | null>(null);
  const callbacksRef = useRef(options);
  callbacksRef.current = options;
  const nativeTimer = useRef<ReturnType<typeof setInterval> | null>(null);

  useEffect(() => {
    let live = true;
    void nativeDictationAvailable().then((ok) => live && setNativeReady(ok));
    return () => {
      live = false;
    };
  }, []);

  const stop = useCallback(() => {
    activeRef.current = false;
    sessionRef.current = null;
    startedAtRef.current = 0;
    emptyRestartsRef.current = 0;
    setListening(false);
    setInterim('');
    if (nativeTimer.current !== null) {
      clearInterval(nativeTimer.current);
      nativeTimer.current = null;
      void stopNativeDictation();
    }
    const rec = recRef.current;
    recRef.current = null;
    if (rec) {
      rec.onend = null;
      rec.onresult = null;
      rec.onerror = null;
      try {
        rec.stop();
      } catch {
        // Ignore stop errors if already stopped.
      }
    }
  }, []);

  const startWeb = useCallback(() => {
    const Ctor = getSpeechRecognitionCtor();
    if (!Ctor) {
      callbacksRef.current.onError?.('service-not-allowed');
      stop();
      return;
    }
    try {
      const rec = new Ctor();
      rec.continuous = true;
      rec.interimResults = true;
      rec.lang = callbacksRef.current.lang || (typeof navigator !== 'undefined' ? navigator.language : 'en-US');
      recRef.current = rec;
      activeRef.current = true;
      emptyRestartsRef.current = 0;
      setListening(true);

      rec.onresult = (event) => {
        emptyRestartsRef.current = 0;
        let interimText = '';
        let finalText = '';
        for (let i = event.resultIndex; i < event.results.length; i++) {
          const res = event.results[i];
          const seg = res?.[0]?.transcript ?? '';
          if (res?.isFinal) finalText += `${seg} `;
          else interimText += seg;
        }
        const now = Date.now();
        if (!startedAtRef.current && (interimText || finalText)) {
          startedAtRef.current = now;
        }
        const cleanFinal = finalText.trim();
        const cleanInterim = interimText.trim();
        if (cleanFinal) {
          const started = startedAtRef.current || now;
          startedAtRef.current = cleanInterim ? now : 0;
          setInterim(cleanInterim);
          callbacksRef.current.onTranscript(cleanFinal, true, started, now);
          if (cleanInterim) {
            callbacksRef.current.onTranscript(cleanInterim, false, now, now);
          }
        } else if (cleanInterim) {
          setInterim(cleanInterim);
          callbacksRef.current.onTranscript(cleanInterim, false, startedAtRef.current || now, now);
        }
      };

      rec.onerror = (event) => {
        const code = event?.error;
        if (code && FATAL_SPEECH_ERRORS.has(code)) {
          callbacksRef.current.onError?.(code);
          stop();
        }
      };

      rec.onend = () => {
        if (activeRef.current && recRef.current === rec) {
          if (emptyRestartsRef.current >= MAX_CONSECUTIVE_EMPTY_RESTARTS) {
            stop();
            return;
          }
          emptyRestartsRef.current += 1;
          try {
            rec.start();
          } catch {
            stop();
          }
        }
      };

      rec.start();
    } catch {
      stop();
    }
  }, [stop]);

  const startNative = useCallback(
    (token: object) => {
      let lastSeq = -1;
      let delivered = '';
      const finish = (text: string, from: number) => {
        if (text && text !== delivered) {
          delivered = text;
          callbacksRef.current.onTranscript(text, true, from, Date.now());
        }
        stop();
      };
      nativeTimer.current = setInterval(() => {
        void pollNativeDictation().then((snap) => {
          if (!activeRef.current || sessionRef.current !== token || snap.seq === lastSeq) return;
          lastSeq = snap.seq;
          const text = (snap.text ?? '').trim();
          const now = Date.now();
          if (text && !startedAtRef.current) startedAtRef.current = now;
          if (snap.state === 'error' && snap.error !== 'no-speech') {
            callbacksRef.current.onError?.(snap.error);
            return stop();
          }
          if (snap.final || snap.state === 'ended' || snap.state === 'idle') {
            return finish(text, startedAtRef.current || now);
          }
          if (text) {
            setInterim(text);
            callbacksRef.current.onTranscript(text, false, startedAtRef.current || now, now);
          }
        }, () => stop());
      }, NATIVE_POLL_MS);
    },
    [stop],
  );

  const start = useCallback(() => {
    stop();
    const token = {};
    sessionRef.current = token;
    activeRef.current = true;
    setListening(true);
    const lang = callbacksRef.current.lang || (typeof navigator !== 'undefined' ? navigator.language : 'en-US');
    void nativeDictationAvailable().then(async (ok) => {
      const started = ok && (await startNativeDictation(lang));
      if (!activeRef.current || sessionRef.current !== token) {
        if (started) void stopNativeDictation();
        return;
      }
      if (started) startNative(token);
      else startWeb();
    });
  }, [startNative, startWeb, stop]);

  const toggle = useCallback(() => {
    if (activeRef.current) stop();
    else start();
  }, [start, stop]);

  useEffect(() => stop, [stop]);

  return { supported, listening, interim, toggle, stop };
}
