/** What the content server injects as `window.__DIDACTUM__`. */
export interface IframeBootstrap {
  protocol: number;
  appOrigins: string[];
  explainerId: string;
  slug: string;
  version: number;
  theme: string;
  skin?: string;
  state: unknown;
  store: Record<string, unknown>;
  /** BCP 47 language tag, when the app set one. */
  locale?: string;
  dir?: 'ltr' | 'rtl';
  /** An exported file: no app behind the page, the store lives in `localStorage`. */
  offline?: boolean;
}

export interface TrapMiss {
  concept: string;
  wrongBelief: string;
  correction: string;
}

export interface ConceptScore {
  right: number;
  total: number;
}

export type ProgressReport =
  | {
      kind: 'quiz_submit';
      score: number;
      correctCount: number;
      totalCount: number;
      missedConcepts: string[];
      traps?: TrapMiss[];
      source?: string;
      byConcept?: Record<string, ConceptScore>;
    }
  | { kind: 'flashcard_rate'; cardId: string; front: string; rating: 'again' | 'hard' | 'good' | 'easy' }
  | { kind: 'step_complete'; step: number; total: number };

export interface ActionResult {
  ok: true;
  id: string;
  result?: unknown;
}

export interface StoreApi {
  get: (key: string) => any;
  set: (key: string, value: unknown) => void;
  delete: (key: string) => void;
  all: () => Record<string, any>;
}

export interface DeckState {
  slideIndex: number;
  slideCount: number;
  buildStep: number;
  buildCount: number;
  title: string;
  notes: string;
}

/** What the learner is looking at, merged from whichever widgets are on the page. */
export interface StageContext {
  step?: number;
  stepCount?: number;
  params?: Record<string, number>;
  missedConcepts?: string[];
}

export type DeckCommandAction = 'next' | 'prev' | 'overview' | 'notes';

export interface DidactumSdk {
  readonly id: string;
  readonly slug: string;
  readonly version: number;
  readonly theme: string;
  readonly skin: string;
  readonly revision: number;
  readonly state: any;
  readonly store: StoreApi;
  onState: (cb: (state: any) => void) => () => void;
  action: (type: string, payload?: unknown) => Promise<ActionResult>;
  reportProgress: (report: ProgressReport) => Promise<ActionResult>;
  askTutor: (prompt: string, context?: Record<string, unknown>) => Promise<ActionResult>;
  reportFault: (message: string) => void;
  reportDeckState?: (state: DeckState | null) => void;
  reportStageContext?: (patch: StageContext) => void;
  reportReadableText?: (text: string) => void;
}
