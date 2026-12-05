// The learner's "brackets": the nine answers the tutor reads on every turn.
// You change the brackets, never the tutor.

import { LANGUAGES, matchLocale, type MessageKey, t } from '../i18n';
import type { LearnerProfile } from '../types';

export type BracketKey = Exclude<keyof LearnerProfile, 'configured'>;

export interface BracketField {
  key: BracketKey;
  label: MessageKey;
  /** What the tutor uses while the bracket is left blank (the backend default). */
  hint: string;
  /** Suggestions only: any text is accepted. */
  options?: string[];
  /** A fixed choice instead of free text: value and what to show. */
  choices?: readonly { value: string; label: string }[];
}

export const BRACKETS: BracketField[] = [
  { key: 'who', label: 'bracket.who', hint: 'student, late teen, Chicago' },
  { key: 'location', label: 'bracket.location', hint: 'Chicago, IL' },
  { key: 'useCase', label: 'bracket.useCase', hint: 'learning and building deep mastery' },
  { key: 'level', label: 'bracket.level', hint: 'beginner', options: ['beginner', 'intermediate', 'advanced', 'expert'] },
  {
    key: 'answerLength',
    label: 'bracket.answerLength',
    hint: 'short, 5 lines max',
    options: ['short, 5 lines max', 'medium, one screen', 'long, full depth'],
  },
  { key: 'sources', label: 'bracket.sources', hint: 'official sites first' },
  { key: 'hates', label: 'bracket.hates', hint: 'generic answers, old info' },
  {
    key: 'risk',
    label: 'bracket.risk',
    hint: 'medium, tell me the odds',
    options: ['low, play it safe', 'medium, tell me the odds', 'high, show me the edge'],
  },
  {
    key: 'language',
    label: 'bracket.language',
    hint: 'en',
    choices: LANGUAGES.map((l) => ({ value: l.code, label: l.native })),
  },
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

/** One line per bracket, as the tutor will read it. A blank bracket shows the default the tutor falls back to. */
export function bracketPreview(profile: LearnerProfile): { key: BracketKey; label: string; value: string; blank: boolean }[] {
  return BRACKETS.map(({ key, label, hint, choices }) => {
    const value = profile[key].trim();
    const shown = value || hint;
    const choice = choices?.find((c) => c.value === shown);
    return { key, label: t(label), value: choice?.label ?? shown, blank: value === '' };
  });
}

/** The supported language a stored profile names (`English`, `es`, `pt-BR`), as its tag. */
export const profileLanguage = (profile: Pick<LearnerProfile, 'language'>): string =>
  matchLocale(profile.language) ?? 'en';

/** The profile as the editor shows it: a legacy free-text language becomes its tag. */
export const editableProfile = (profile: LearnerProfile): LearnerProfile => ({
  ...profile,
  language: profileLanguage(profile),
});

/** The profile fields as the flat object `update_learner_profile` takes. */
export function profilePayload(profile: LearnerProfile): Record<BracketKey, string> {
  return Object.fromEntries(BRACKETS.map(({ key }) => [key, profile[key].trim()])) as Record<BracketKey, string>;
}
