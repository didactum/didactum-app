// "My Profile": how the learner wants to be taught.

import { useEffect, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { t } from '../i18n';
import { isGenericTutor } from '../lib/format';
import { editableProfile, PREFERENCES, profilePayload } from '../lib/profile';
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

  const dirty = draft !== null && saved !== null && PREFERENCES.some(({ key }) => draft[key] !== saved[key]);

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
              {PREFERENCES.map((field) => {
                const value = draft[field.key];
                const set = (next: string) => setDraft({ ...draft, [field.key]: next });
                return (
                  <label key={field.key} class="field">
                    <span>{t(field.label)}</span>
                    {field.choices ? (
                      <select value={value || field.fallback} onChange={(e) => set(e.currentTarget.value)}>
                        {/* Something the learner told the tutor in their own words stays selectable. */}
                        {value && !field.choices.some((c) => c.value === value) && <option value={value}>{value}</option>}
                        {field.choices.map((choice) => (
                          <option key={choice.value} value={choice.value} lang={choice.label ? choice.value : undefined}>
                            {choice.name ? t(choice.name) : choice.label}
                          </option>
                        ))}
                      </select>
                    ) : (
                      <input
                        value={value === field.fallback ? '' : value}
                        placeholder={t('profile.goalExample')}
                        maxLength={240}
                        dir="auto"
                        onInput={(e) => set(e.currentTarget.value)}
                      />
                    )}
                  </label>
                );
              })}
              <div class="panel-actions">
                <button
                  type="button"
                  class="button ghost"
                  disabled={busy}
                  onClick={() =>
                    void save(
                      { ...draft, who: '', location: '', useCase: '', level: '', answerLength: '', sources: '', hates: '', risk: '' },
                      'profile.resetDone',
                    )
                  }
                >
                  {t('profile.reset')}
                </button>
                <button type="submit" class="button primary" disabled={busy || !dirty}>
                  {busy ? t('profile.saving') : t('profile.save')}
                </button>
              </div>
            </form>
          </>
        )}
      </div>
    </Modal>
  );
}
