import { useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { type MessageKey, t, tn } from '../i18n';
import { Markdown } from '../lib/markdown';
import type { Flashcard, FlashcardRating } from '../types';
import { Icon } from './Icons';
import { EmptyState, notify, Progress } from './ui';

const RATINGS: [FlashcardRating, MessageKey][] = [
  ['again', 'rate.again'],
  ['hard', 'rate.hard'],
  ['good', 'rate.good'],
  ['easy', 'rate.easy'],
];

/** The interval each rating would give next: the same classic SM-2 as `crates/db/src/sm2.rs`. */
export function sm2Interval(card: Pick<Flashcard, 'easeFactor' | 'intervalDays' | 'repetitions'>, rating: FlashcardRating): number {
  const { easeFactor: ease, intervalDays: days, repetitions: reps } = card;
  switch (rating) {
    case 'again':
      return 1;
    case 'hard':
      return reps === 0 ? 1 : reps === 1 ? 3 : Math.max(Math.round(days * 1.2), days + 1);
    case 'good':
      return reps === 0 ? 1 : reps === 1 ? 6 : Math.max(Math.round(days * ease), 1);
    case 'easy':
      return reps === 0 ? 4 : reps === 1 ? 8 : Math.max(Math.round(days * ease * 1.3), days + 1);
  }
}

/** `<1d` for a card that comes straight back; otherwise days, months or years. */
export function intervalLabel(days: number, rating: FlashcardRating): string {
  if (rating === 'again') return t('review.intervalSoon');
  if (days >= 365) return t('review.intervalYears', { n: Math.round(days / 365) });
  if (days >= 30) return t('review.intervalMonths', { n: Math.round(days / 30) });
  return t('review.intervalDays', { n: days });
}

const typing = (target: EventTarget | null) =>
  target instanceof HTMLElement && (target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName));

export function ReviewDeck(props: {
  subjectSlug?: string;
  topicId?: string;
  explainerId?: string;
  tutorName: string;
  onExit: () => void;
  onOpenExplainer: (id: string) => void;
  /** Stuck on a card: hand its front and back to the tutor, against its own lesson. */
  onAskTutor: (card: Flashcard) => void;
  onRated: () => void;
}) {
  const [queue, setQueue] = useState<Flashcard[] | null>(null);
  const [done, setDone] = useState(0);
  const [lapses, setLapses] = useState(0);
  const [flipped, setFlipped] = useState(false);
  const [hinted, setHinted] = useState(false);
  const [saving, setSaving] = useState(false);
  const [next, setNext] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const root = useRef<HTMLElement>(null);

  useEffect(() => {
    let stale = false;
    setError(null);
    setQueue(null);
    const { subjectSlug, topicId, explainerId } = props;
    call<Flashcard[]>('list_due_flashcards', { subjectSlug, topicId, explainerId, limit: 200 }).then(
      // A backend that does not narrow by lesson still must not show another lesson's cards.
      (cards) => !stale && setQueue(explainerId ? cards.filter((c) => c.explainerId === explainerId) : cards),
      (reason) => !stale && setError(errorText(reason)),
    );
    return () => {
      stale = true;
    };
  }, [props.subjectSlug, props.topicId, props.explainerId, attempt]);

  useEffect(() => root.current?.focus(), []);

  const card = queue?.[0];

  const rate = async (rating: FlashcardRating) => {
    if (!card || saving) return;
    setSaving(true);
    try {
      const { card: updated } = await call<{ card?: Flashcard }>('rate_flashcard', { cardId: card.id, rating });
      // A forgotten card comes round again before the session ends.
      if (rating === 'again') {
        setLapses((n) => n + 1);
        setQueue((q) => [...q!.slice(1), card]);
      } else {
        setDone((n) => n + 1);
        setQueue((q) => q!.slice(1));
      }
      setNext(
        rating === 'again'
          ? t('review.comesBack')
          : updated
            ? t('review.nextIn', { days: tn('count.day', updated.intervalDays) })
            : '',
      );
      setFlipped(false);
      setHinted(false);
      props.onRated();
      root.current?.focus();
    } catch (reason) {
      notify(errorText(reason), 'bad');
    } finally {
      setSaving(false);
    }
  };

  const keys = useRef<(event: KeyboardEvent) => void>(() => {});
  keys.current = (event) => {
    if (event.metaKey || event.ctrlKey || event.altKey || typing(event.target)) return;
    if (document.querySelector('dialog[open]')) return;
    if (event.key === 'Escape') return props.onExit();
    if (!card) return;
    // Space on a focused button already clicks it.
    const onButton = event.target instanceof HTMLButtonElement;
    if ((event.key === ' ' || (event.key === 'Enter' && !flipped)) && !onButton) {
      event.preventDefault();
      setFlipped((f) => !f);
    } else if (event.key.toLowerCase() === 'a') {
      props.onAskTutor(card);
    } else if (event.key.toLowerCase() === 'h' && card.hint) {
      setHinted(true);
    } else if (flipped && /^[1-4]$/.test(event.key)) {
      void rate(RATINGS[Number(event.key) - 1]![0]);
    }
  };
  useEffect(() => {
    const listener = (event: KeyboardEvent) => keys.current(event);
    document.addEventListener('keydown', listener);
    return () => document.removeEventListener('keydown', listener);
  }, []);

  const total = done + (queue?.length ?? 0);

  return (
    <section ref={root} class="review" aria-label={t('review.label')} tabIndex={-1}>
      <header class="review-head">
        <h1>{t('app.review')}</h1>
        {total > 0 && <Progress value={(done / total) * 100} label={t('review.progress', { done, total })} />}
        {total > 0 && (
          <span class="review-count">
            {done} / {total}
          </span>
        )}
        <button type="button" class="button ghost" onClick={props.onExit}>
          {t('review.end')}
          <kbd>Esc</kbd>
        </button>
      </header>

      {error ? (
        <EmptyState title={t('review.loadFailed')}>
          <p>{error}</p>
          <button type="button" class="button" onClick={() => setAttempt((n) => n + 1)}>
            {t('common.tryAgain')}
          </button>
        </EmptyState>
      ) : queue === null ? (
        <div class="board-loading" role="status">
          {t('review.gathering')}
        </div>
      ) : !card ? (
        <div class="celebrate" role="status">
          <svg viewBox="0 0 200 140" width="200" height="140" aria-hidden="true">
            <path class="chalk-stroke" pathLength={1} d="M56 70c14 10 22 20 29 31 15-31 38-58 70-74" />
            <path class="chalk-stroke late" pathLength={1} d="M28 126c48-9 101-9 146-2" />
            <path class="chalk-dust" d="M34 38v12M28 44h12M171 74v10M166 79h10M44 98v6M41 101h6" />
          </svg>
          <h2>{t(done > 0 ? 'review.clear' : 'review.nothingDue')}</h2>
          <p>
            {done > 0
              ? lapses
                ? t('review.doneLapses', { cards: tn('count.card', done), lapses: tn('count.lapse', lapses) })
                : t('review.doneClean', { cards: tn('count.card', done) })
              : t('review.resting')}
          </p>
          <div class="row">
            <button type="button" class="button primary" onClick={props.onExit}>
              {t('review.back')}
            </button>
            {done > 0 && (
              <button type="button" class="button" onClick={() => setAttempt((n) => n + 1)}>
                {t('review.more')}
              </button>
            )}
          </div>
        </div>
      ) : (
        <div class="deck">
          <button
            type="button"
            key={card.id}
            class={`flashcard ${flipped ? 'flipped' : ''}`}
            aria-label={flipped ? t('review.answerSide') : t('review.questionSide')}
            onClick={() => setFlipped(!flipped)}
          >
            <span class="face front" aria-hidden={flipped}>
              <Markdown text={card.front} />
              {hinted && card.hint && <span class="hint">{card.hint}</span>}
            </span>
            <span class="face back" aria-hidden={!flipped}>
              <Markdown text={card.back} />
            </span>
          </button>
          <div class="deck-meta">
            <button type="button" class="link" onClick={() => props.onOpenExplainer(card.explainerId)}>
              <Icon name="link" size={13} />
              {card.explainerTitle ?? t('review.openSource')}
            </button>
            <button type="button" class="link" onClick={() => props.onAskTutor(card)}>
              {t('review.askTutor', { tutor: props.tutorName })} <kbd>A</kbd>
            </button>
            {card.hint && !flipped && !hinted && (
              <button type="button" class="link" onClick={() => setHinted(true)}>
                {t('review.showHint')} <kbd>H</kbd>
              </button>
            )}
          </div>
          {flipped ? (
            <div class="rating-bar" role="group" aria-label={t('review.howWell')}>
              {RATINGS.map(([rating, label], i) => (
                <button key={rating} type="button" class={`rate rate-${rating}`} disabled={saving} onClick={() => void rate(rating)}>
                  <kbd>{i + 1}</kbd>
                  {t(label)}
                  <span class="rate-next">· {intervalLabel(sm2Interval(card, rating), rating)}</span>
                </button>
              ))}
            </div>
          ) : (
            <div class="rating-bar">
              <button type="button" class="button primary wide" onClick={() => setFlipped(true)}>
                {t('review.showAnswer')}
                <kbd>Space</kbd>
              </button>
            </div>
          )}
          <p class="next-review" aria-live="polite">
            {next}
          </p>
        </div>
      )}
    </section>
  );
}
