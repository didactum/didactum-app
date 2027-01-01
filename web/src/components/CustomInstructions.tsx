// How the assistant should answer, in the person's own words. Every kind of window has it.

import { useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { t } from '../i18n';
import { notify } from './ui';

const SAVE_AFTER_MS = 800;
/** As many as the backend keeps. */
const MAX_CHARS = 4_000;

const fail = (reason: unknown) => notify(errorText(reason), 'bad');

/** Saved while typing, and at once when left. */
export function CustomInstructions({ saved }: { saved: string }) {
  const [text, setText] = useState(saved);
  const latest = useRef(saved);
  const stored = useRef(saved);
  const timer = useRef<ReturnType<typeof setTimeout>>();
  const save = () => {
    clearTimeout(timer.current);
    const next = latest.current;
    if (next === stored.current) return;
    const before = stored.current;
    stored.current = next;
    call('update_settings', { customInstructions: next.trim() || null }).catch((reason) => {
      stored.current = before;
      fail(reason);
    });
  };
  useEffect(() => save, []);
  return (
    <label class="instructions">
      <strong>{t('prefs.instructions')}</strong>
      <textarea
        rows={4}
        dir="auto"
        maxLength={MAX_CHARS}
        value={text}
        onInput={(e) => {
          latest.current = e.currentTarget.value;
          setText(latest.current);
          clearTimeout(timer.current);
          timer.current = setTimeout(save, SAVE_AFTER_MS);
        }}
        onBlur={save}
      />
    </label>
  );
}
