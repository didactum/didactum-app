// "Who's studying?": several learners share one Mac. Switching needs no password, even in Kiosk
// Mode, because the lock and everything machine-wide stay put; only deleting waits for the educator.

import { useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { t } from '../i18n';
import type { ProfilesReply, ProfilesState, ProfileSummary, StudyDigest } from '../types';
import { Icon } from './Icons';
import { WeeklyDigestDrawer } from './LibraryView';
import { ConfirmButton, IconButton, Modal, notify } from './ui';

export const PROFILE_COLORS = ['#4f46e5', '#e11d48', '#16a34a', '#d97706', '#0ea5e9', '#9333ea', '#db2777'];

/** Profile colours come from a file on disk; only plain hex reaches the page. */
export const profileColor = (color: string): string => (/^#[0-9a-f]{6}$/i.test(color) ? color : PROFILE_COLORS[0]);

function Swatches(props: { value: string; onPick: (color: string) => void }) {
  return (
    <div class="profile-swatches" role="radiogroup" aria-label={t('profiles.colour')}>
      {PROFILE_COLORS.map((color) => (
        <button
          key={color}
          type="button"
          role="radio"
          class="profile-swatch"
          aria-checked={props.value === color}
          aria-label={t('profiles.colourSwatch', { color })}
          style={{ background: color }}
          onClick={() => props.onPick(color)}
        />
      ))}
    </div>
  );
}

/** Name and colour, for adding a learner or renaming one. */
function LearnerForm(props: {
  label: string;
  submit: string;
  name?: string;
  color?: string;
  onSave: (name: string, color: string) => Promise<void>;
  onCancel: () => void;
}) {
  const [name, setName] = useState(props.name ?? '');
  const [color, setColor] = useState(props.color ?? PROFILE_COLORS[1]);
  const [busy, setBusy] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => input.current?.focus(), []);
  return (
    <form
      class="profile-form-inline"
      onSubmit={async (event) => {
        event.preventDefault();
        if (!name.trim() || busy) return;
        setBusy(true);
        try {
          await props.onSave(name.trim(), color);
        } catch (error) {
          notify(errorText(error), 'bad');
        } finally {
          setBusy(false);
        }
      }}
    >
      <input
        ref={input}
        aria-label={props.label}
        placeholder={t('profiles.name')}
        maxLength={40}
        value={name}
        onInput={(e) => setName(e.currentTarget.value)}
        onKeyDown={(e) => {
          if (e.key !== 'Escape') return;
          e.preventDefault();
          props.onCancel();
        }}
      />
      <Swatches value={color} onPick={setColor} />
      <div class="panel-actions">
        <button type="button" class="button" onClick={props.onCancel}>
          {t('common.cancel')}
        </button>
        <button type="submit" class="button primary" disabled={!name.trim() || busy}>
          {props.submit}
        </button>
      </div>
    </form>
  );
}

export interface ProfileSwitcherProps {
  state: ProfilesState;
  /** Kiosk Mode is on: learners can switch and add, not delete. */
  locked: boolean;
  onChange: (next: ProfilesState) => void;
  onClose: () => void;
}

/** "Who's studying?": opened from the Studio menu's Switch / Add. */
export function ProfileSwitcher(props: ProfileSwitcherProps) {
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<string | null>(null);
  const [digestEntry, setDigestEntry] = useState<{ profile: ProfileSummary; digest: StudyDigest } | null>(null);
  const [loadingDigestId, setLoadingDigestId] = useState<string | null>(null);
  const { state } = props;
  const only = state.profiles.length <= 1;

  const toggleDigest = async (profile: ProfileSummary) => {
    if (digestEntry?.profile.id === profile.id) {
      setDigestEntry(null);
      return;
    }
    if (loadingDigestId) return;
    setLoadingDigestId(profile.id);
    try {
      const digest = await call<StudyDigest>('get_study_digest', {
        profileId: profile.id,
        tzOffsetSecs: -new Date().getTimezoneOffset() * 60,
      });
      if (digest && typeof digest === 'object' && digest.week) {
        setDigestEntry({ profile, digest });
      }
    } catch (error) {
      notify(errorText(error), 'bad');
    } finally {
      setLoadingDigestId((cur) => (cur === profile.id ? null : cur));
    }
  };

  const run = async (cmd: string, args: Record<string, unknown>) => {
    const reply = await call<ProfilesReply>(cmd, args);
    props.onChange({ activeProfileId: reply.activeProfileId, profiles: reply.profiles });
    return reply;
  };

  const switchTo = async (profile: ProfileSummary) => {
    if (profile.id === state.activeProfileId) return props.onClose();
    try {
      await run('profiles_switch', { id: profile.id });
      props.onClose();
    } catch (error) {
      notify(errorText(error), 'bad');
    }
  };

  const remove = async (profile: ProfileSummary) => {
    try {
      await run('profiles_delete', { id: profile.id });
      notify(t('profiles.deleted', { name: profile.name }));
    } catch (error) {
      notify(errorText(error), 'bad');
    }
  };

  return (
    <Modal label={t('profiles.title')} class={`panel-dialog ${digestEntry ? 'has-digest' : ''}`} onClose={props.onClose}>
      <div class="panel-body">
        <header class="panel-head">
          <span class="panel-badge">
            <Icon name="user" />
          </span>
          <div>
            <h2>{t('profiles.title')}</h2>
            <p>{t('profiles.intro')}</p>
          </div>
          <IconButton icon="close" label={t('common.close')} onClick={props.onClose} />
        </header>

        <ul class="profile-list">
          {state.profiles.map((profile) =>
            editing === profile.id ? (
              <li key={profile.id}>
                <LearnerForm
                  label={t('profiles.renameLabel', { name: profile.name })}
                  submit={t('common.save')}
                  name={profile.name}
                  color={profileColor(profile.color)}
                  onCancel={() => setEditing(null)}
                  onSave={async (name, color) => {
                    await run('profiles_rename', { id: profile.id, name, color });
                    setEditing(null);
                  }}
                />
              </li>
            ) : (
              <li key={profile.id} class="profile-row">
                <button
                  type="button"
                  class="profile-choice"
                  aria-current={profile.id === state.activeProfileId ? 'true' : undefined}
                  onClick={() => void switchTo(profile)}
                >
                  <span class="dot" style={{ background: profileColor(profile.color) }} />
                  <span class="ellipsis">{profile.name}</span>
                  {profile.id === state.activeProfileId && <Icon name="check" size={14} />}
                </button>
                <button
                  type="button"
                  class="button ghost small profile-digest-btn"
                  aria-label={t('digest.openFor', { name: profile.name })}
                  aria-pressed={digestEntry?.profile.id === profile.id}
                  disabled={loadingDigestId === profile.id}
                  onClick={() => void toggleDigest(profile)}
                >
                  {t('digest.short')}
                </button>
                <button type="button" class="button ghost small" onClick={() => setEditing(profile.id)}>
                  {t('profiles.rename')}
                </button>
                {!only && !props.locked && (
                  <ConfirmButton
                    label={t('profiles.deleteLabel', { name: profile.name })}
                    confirmLabel={t('profiles.deleteConfirm', { name: profile.name })}
                    onConfirm={() => void remove(profile)}
                  />
                )}
              </li>
            ),
          )}
        </ul>

        {adding ? (
          <LearnerForm
            label={t('profiles.newName')}
            submit={t('profiles.addAndSwitch')}
            onCancel={() => setAdding(false)}
            onSave={async (name, color) => {
              await run('profiles_create', { name, color, switchTo: true });
              setAdding(false);
              props.onClose();
            }}
          />
        ) : (
          <div class="panel-actions start">
            <button type="button" class="button" onClick={() => setAdding(true)}>
              <Icon name="plus" size={14} />
              <span>{t('profiles.add')}</span>
            </button>
          </div>
        )}
        {props.locked && !only && <p class="field-note">{t('profiles.unlockToDelete')}</p>}
        {digestEntry && (
          <WeeklyDigestDrawer
            id="profile-weekly-digest"
            digest={digestEntry.digest}
            profileId={digestEntry.profile.id}
            learnerName={digestEntry.profile.name}
            onClose={() => setDigestEntry(null)}
          />
        )}
      </div>
    </Modal>
  );
}
