// The learner's study preferences. The stored profile holds more than the editor shows:
// the tutor fills the rest from chat.

import { LANGUAGES, matchLocale, type MessageKey } from '../i18n';
import type { LearnerProfile } from '../types';

export type ProfileKey = Exclude<keyof LearnerProfile, 'configured'>;

export interface Preference {
  key: 'level' | 'answerLength' | 'language' | 'useCase';
  label: MessageKey;
  /** What the tutor uses while the preference is left blank (the backend default). */
  fallback: string;
  /** A fixed choice instead of free text: stored value and what to show (translated when `name`). */
  choices?: readonly { value: string; label?: string; name?: MessageKey }[];
}

export const PREFERENCES: Preference[] = [
  {
    key: 'level',
    label: 'pref.level',
    fallback: 'beginner',
    choices: [
      { value: 'beginner', name: 'level.beginner' },
      { value: 'intermediate', name: 'level.intermediate' },
      { value: 'advanced', name: 'level.advanced' },
      { value: 'expert', name: 'level.expert' },
    ],
  },
  {
    key: 'answerLength',
    label: 'pref.depth',
    fallback: 'short, 5 lines max',
    choices: [
      { value: 'short, 5 lines max', name: 'depth.short' },
      { value: 'medium, one screen', name: 'depth.medium' },
      { value: 'long, full depth', name: 'depth.long' },
    ],
  },
  {
    key: 'language',
    label: 'pref.language',
    fallback: 'en',
    choices: LANGUAGES.map((l) => ({ value: l.code, label: l.native })),
  },
  { key: 'useCase', label: 'pref.goal', fallback: 'learning and building deep mastery' },
];

export const EMPTY_PROFILE: LearnerProfile = {
  configured: false,
  who: '',
  location: '',
  useCase: '',
  level: '',
  answerLength: '',
  sources: '',
  hates: '',
  risk: '',
  language: '',
};

/** The supported language a stored profile names (`English`, `es`, `pt-BR`), as its tag. */
export const profileLanguage = (profile: Pick<LearnerProfile, 'language'>): string =>
  matchLocale(profile.language) ?? 'en';

/** The profile as the editor shows it: a legacy free-text language becomes its tag. */
export const editableProfile = (profile: LearnerProfile): LearnerProfile => ({
  ...profile,
  language: profileLanguage(profile),
});

/** The profile fields as the flat object `update_learner_profile` takes. */
export function profilePayload(profile: LearnerProfile): Record<ProfileKey, string> {
  const keys = Object.keys(EMPTY_PROFILE).filter((key) => key !== 'configured') as ProfileKey[];
  return Object.fromEntries(keys.map((key) => [key, profile[key].trim()])) as Record<ProfileKey, string>;
}
