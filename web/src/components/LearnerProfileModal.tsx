// "My Profile": the brackets the tutor reads on every turn. You change the brackets, never the tutor.

import { useEffect, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { BRACKETS, bracketPreview, profilePayload } from '../lib/profile';
import type { LearnerProfile } from '../types';
import { Icon } from './Icons';
import { IconButton, Modal, notify } from './ui';

export function LearnerProfileModal(props: { tutorName: string; onClose: () => void }) {
  const [saved, setSaved] = useState<LearnerProfile | null>(null);
  const [draft, setDraft] = useState<LearnerProfile | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    call<LearnerProfile>('get_learner_profile').then(
      (profile) => {
        setSaved(profile);
        setDraft(profile);
      },
      (reason) => setError(errorText(reason)),
    );
  }, []);

  const save = async (next: LearnerProfile, done: string) => {
    setBusy(true);
    setError(null);
    try {
      const stored = await call<LearnerProfile>('update_learner_profile', { ...profilePayload(next), configured: true });
      setSaved(stored);
      setDraft(stored);
      notify(done);
    } catch (reason) {
      setError(errorText(reason));
    } finally {
      setBusy(false);
    }
  };

  const dirty = draft !== null && saved !== null && BRACKETS.some(({ key }) => draft[key] !== saved[key]);

  return (
    <Modal label="My Profile" class="drawer" onClose={props.onClose}>
      <header class="drawer-head">
        <div>
          <h2>My Profile</h2>
          <p>
            These brackets tell {props.tutorName === 'Tutor' ? 'your tutor' : props.tutorName} who it is teaching. You change the
            brackets, never the tutor.
          </p>
        </div>
        <IconButton icon="close" label="Close" onClick={props.onClose} />
      </header>

      <div class="drawer-body">
        {error && (
          <p class="notice bad" role="alert">
            <Icon name="alert" />
            <span>{error}</span>
          </p>
        )}
        {draft === null ? (
          !error && <p class="rail-hint">Reading your profile…</p>
        ) : (
          <>
            <form
              class="profile-form"
              onSubmit={(e) => {
                e.preventDefault();
                if (dirty && !busy) void save(draft, 'Profile saved.');
              }}
            >
              {BRACKETS.map((field) => (
                <label key={field.key} class="field">
                  <span>{field.label}</span>
                  <input
                    value={draft[field.key]}
                    placeholder={field.hint}
                    maxLength={240}
                    list={field.options ? `bracket-${field.key}` : undefined}
                    onInput={(e) => setDraft({ ...draft, [field.key]: e.currentTarget.value })}
                  />
                  {field.options && (
                    <datalist id={`bracket-${field.key}`}>
                      {field.options.map((option) => (
                        <option key={option} value={option} />
                      ))}
                    </datalist>
                  )}
                </label>
              ))}
              <div class="panel-actions">
                <button
                  type="button"
                  class="button ghost"
                  disabled={busy}
                  title="Blank brackets fall back to the defaults shown in grey"
                  onClick={() => void save({ ...draft, ...Object.fromEntries(BRACKETS.map((f) => [f.key, ''])) }, 'Brackets reset to defaults.')}
                >
                  Reset to defaults
                </button>
                <button type="submit" class="button primary" disabled={busy || !dirty}>
                  {busy ? 'Saving…' : 'Save profile'}
                </button>
              </div>
            </form>

            <section class="bracket-preview" aria-label="Bracket preview">
              <h3>What the tutor reads</h3>
              <dl>
                {bracketPreview(draft).map((row) => (
                  <div key={row.key}>
                    <dt>{row.label}</dt>
                    <dd class={row.blank ? 'blank' : undefined}>
                      <span class="bracket">[</span>
                      {row.value}
                      <span class="bracket">]</span>
                    </dd>
                  </div>
                ))}
              </dl>
              {!draft.configured && <p class="rail-hint">Not saved yet: the tutor will ask you three quick questions in chat, or save here.</p>}
            </section>
          </>
        )}
      </div>
    </Modal>
  );
}
