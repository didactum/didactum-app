// "My Profile": the brackets the tutor reads on every turn. You change the brackets, never the tutor.

import { useEffect, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { t } from '../i18n';
import { isGenericTutor } from '../lib/format';
import { BRACKETS, bracketPreview, editableProfile, profilePayload } from '../lib/profile';
import type { LearnerProfile } from '../types';
import { Icon } from './Icons';
import { IconButton, Modal, notify } from './ui';

export function LearnerProfileModal(props: {
  tutorName: string;
  onClose: () => void;
  /** The profile as stored, after every save: the app follows its language. */
  onSaved?: (profile: LearnerProfile) => void;
}) {
  const [saved, setSaved] = useState<LearnerProfile | null>(null);
  const [draft, setDraft] = useState<LearnerProfile | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    call<LearnerProfile>('get_learner_profile').then(
      (stored) => {
        const profile = editableProfile(stored);
        setSaved(profile);
        setDraft(profile);
      },
      (reason) => setError(errorText(reason)),
    );
  }, []);

  const save = async (next: LearnerProfile, done: 'profile.saved' | 'profile.resetDone') => {
    setBusy(true);
    setError(null);
    try {
      const stored = editableProfile(
        await call<LearnerProfile>('update_learner_profile', { ...profilePayload(next), configured: true }),
      );
      setSaved(stored);
      setDraft(stored);
      props.onSaved?.(stored);
      notify(t(done));
    } catch (reason) {
      setError(errorText(reason));
    } finally {
      setBusy(false);
    }
  };

  const dirty = draft !== null && saved !== null && BRACKETS.some(({ key }) => draft[key] !== saved[key]);

  return (
    <Modal label={t('profile.title')} class="drawer" onClose={props.onClose}>
      <header class="drawer-head">
        <div>
          <h2>{t('profile.title')}</h2>
          <p>{t('profile.intro', { tutor: isGenericTutor(props.tutorName) ? t('profile.yourTutor') : props.tutorName })}</p>
        </div>
        <IconButton icon="close" label={t('common.close')} onClick={props.onClose} />
      </header>

      <div class="drawer-body">
        {error && (
          <p class="notice bad" role="alert">
            <Icon name="alert" />
            <span>{error}</span>
          </p>
        )}
        {draft === null ? (
          !error && <p class="rail-hint">{t('profile.reading')}</p>
        ) : (
          <>
            <form
              class="profile-form"
              onSubmit={(e) => {
                e.preventDefault();
                if (dirty && !busy) void save(draft, 'profile.saved');
              }}
            >
              {BRACKETS.map((field) => (
                <label key={field.key} class="field">
                  <span>{t(field.label)}</span>
                  {field.choices ? (
                    <select
                      value={draft[field.key] || field.hint}
                      onChange={(e) => setDraft({ ...draft, [field.key]: e.currentTarget.value })}
                    >
                      {field.choices.map((choice) => (
                        <option key={choice.value} value={choice.value} lang={choice.value}>
                          {choice.label}
                        </option>
                      ))}
                    </select>
                  ) : (
                    <input
                      value={draft[field.key]}
                      placeholder={field.hint}
                      maxLength={240}
                      dir="auto"
                      list={field.options ? `bracket-${field.key}` : undefined}
                      onInput={(e) => setDraft({ ...draft, [field.key]: e.currentTarget.value })}
                    />
                  )}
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
                  title={t('profile.resetTitle')}
                  onClick={() => void save({ ...draft, ...Object.fromEntries(BRACKETS.filter((f) => !f.choices).map((f) => [f.key, ''])) }, 'profile.resetDone')}
                >
                  {t('profile.reset')}
                </button>
                <button type="submit" class="button primary" disabled={busy || !dirty}>
                  {busy ? t('profile.saving') : t('profile.save')}
                </button>
              </div>
            </form>

            <section class="bracket-preview" aria-label={t('profile.preview')}>
              <h3>{t('profile.reads')}</h3>
              <dl>
                {bracketPreview(draft).map((row) => (
                  <div key={row.key}>
                    <dt>{row.label}</dt>
                    <dd class={row.blank ? 'blank' : undefined} dir="auto">
                      <span class="bracket">[</span>
                      {row.value}
                      <span class="bracket">]</span>
                    </dd>
                  </div>
                ))}
              </dl>
              {!draft.configured && <p class="rail-hint">{t('profile.notSaved')}</p>}
            </section>
          </>
        )}
      </div>
    </Modal>
  );
}
