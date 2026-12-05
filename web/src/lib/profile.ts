// The learner's "brackets": the nine answers the tutor reads on every turn.
// You change the brackets, never the tutor.

import type { LearnerProfile } from '../types';

export type BracketKey = Exclude<keyof LearnerProfile, 'configured'>;

export interface BracketField {
  key: BracketKey;
  label: string;
  /** What the tutor uses while the bracket is left blank (the backend default). */
  hint: string;
  /** Suggestions only: any text is accepted. */
  options?: string[];
}

export const BRACKETS: BracketField[] = [
  { key: 'who', label: 'Who I am', hint: 'student, late teen, Chicago' },
  { key: 'location', label: 'Where I live', hint: 'Chicago, IL' },
  { key: 'useCase', label: 'What I use answers for', hint: 'learning and building deep mastery' },
  { key: 'level', label: 'My level', hint: 'beginner', options: ['beginner', 'intermediate', 'advanced', 'expert'] },
  {
    key: 'answerLength',
    label: 'Answer length',
    hint: 'short, 5 lines max',
    options: ['short, 5 lines max', 'medium, one screen', 'long, full depth'],
  },
  { key: 'sources', label: 'Sources I trust', hint: 'official sites first' },
  { key: 'hates', label: 'What I hate in answers', hint: 'generic answers, old info' },
  {
    key: 'risk',
    label: 'Risk appetite',
    hint: 'medium, tell me the odds',
    options: ['low, play it safe', 'medium, tell me the odds', 'high, show me the edge'],
  },
  { key: 'language', label: 'Language', hint: 'English' },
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
  return BRACKETS.map(({ key, label, hint }) => {
    const value = profile[key].trim();
    return { key, label, value: value || hint, blank: value === '' };
  });
}

/** The profile fields as the flat object `update_learner_profile` takes. */
export function profilePayload(profile: LearnerProfile): Record<BracketKey, string> {
  return Object.fromEntries(BRACKETS.map(({ key }) => [key, profile[key].trim()])) as Record<BracketKey, string>;
}
