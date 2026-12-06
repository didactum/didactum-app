import { useCallback, useEffect, useRef, useState } from 'preact/hooks';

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
 * Guarded, zero-cloud Web Speech API input hook.
 * Degrades cleanly to `supported: false` on WebViews/browsers without SpeechRecognition.
 */
const FATAL_SPEECH_ERRORS = new Set([
  'not-allowed',
  'service-not-allowed',
  'audio-capture',
  'language-not-supported',
  'network',
]);
const MAX_CONSECUTIVE_EMPTY_RESTARTS = 3;

export function useVoiceInput(options: VoiceInputOptions): VoiceInputState {
  const ctor = getSpeechRecognitionCtor();
  const supported = ctor !== null;
  const [listening, setListening] = useState(false);
  const [interim, setInterim] = useState('');
  const recRef = useRef<SpeechRecognitionLike | null>(null);
  const activeRef = useRef(false);
  const startedAtRef = useRef(0);
  const emptyRestartsRef = useRef(0);
  const callbacksRef = useRef(options);
  callbacksRef.current = options;

  const stop = useCallback(() => {
    activeRef.current = false;
    startedAtRef.current = 0;
    emptyRestartsRef.current = 0;
    setListening(false);
    setInterim('');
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

  const start = useCallback(() => {
    const Ctor = getSpeechRecognitionCtor();
    if (!Ctor) return;
    stop();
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

  const toggle = useCallback(() => {
    if (activeRef.current) stop();
    else start();
  }, [start, stop]);

  useEffect(() => stop, [stop]);

  return { supported, listening, interim, toggle, stop };
}
