import { useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { plural } from '../lib/format';
import { Markdown } from '../lib/markdown';
import type { Flashcard, FlashcardRating } from '../types';
import { Icon } from './Icons';
import { EmptyState, notify, Progress } from './ui';

const RATINGS: [FlashcardRating, string][] = [
  ['again', 'Again'],
  ['hard', 'Hard'],
  ['good', 'Good'],
  ['easy', 'Easy'],
];

const typing = (target: EventTarget | null) =>
  target instanceof HTMLElement && (target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName));

export function ReviewDeck(props: {
  subjectSlug?: string;
  onExit: () => void;
  onOpenExplainer: (id: string) => void;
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
    call<Flashcard[]>('list_due_flashcards', { subjectSlug: props.subjectSlug, limit: 200 }).then(
      (cards) => !stale && setQueue(cards),
      (reason) => !stale && setError(errorText(reason)),
    );
    return () => {
      stale = true;
    };
  }, [props.subjectSlug, attempt]);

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
          ? 'It will come round again shortly.'
          : updated
            ? `Next review in ${plural(updated.intervalDays, 'day')}.`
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
    if (event.key === ' ' && !onButton) {
      event.preventDefault();
      setFlipped((f) => !f);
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
    <section ref={root} class="review" aria-label="Flashcard review" tabIndex={-1}>
      <header class="review-head">
        <h1>Review</h1>
        {total > 0 && <Progress value={(done / total) * 100} label={`${done} of ${total} cards learned`} />}
        {total > 0 && (
          <span class="review-count">
            {done} / {total}
          </span>
        )}
        <button type="button" class="button ghost" onClick={props.onExit}>
          End session
          <kbd>Esc</kbd>
        </button>
      </header>

      {error ? (
        <EmptyState title="Your cards would not load">
          <p>{error}</p>
          <button type="button" class="button" onClick={() => setAttempt((n) => n + 1)}>
            Try again
          </button>
        </EmptyState>
      ) : queue === null ? (
        <div class="board-loading" role="status">
          Gathering today’s cards…
        </div>
      ) : !card ? (
        <div class="celebrate" role="status">
          <svg viewBox="0 0 200 140" width="200" height="140" aria-hidden="true">
            <path class="chalk-stroke" pathLength={1} d="M56 70c14 10 22 20 29 31 15-31 38-58 70-74" />
            <path class="chalk-stroke late" pathLength={1} d="M28 126c48-9 101-9 146-2" />
            <path class="chalk-dust" d="M34 38v12M28 44h12M171 74v10M166 79h10M44 98v6M41 101h6" />
          </svg>
          <h2>{done > 0 ? 'The board is clear' : 'Nothing due today'}</h2>
          <p>
            {done > 0
              ? `${plural(done, 'card')} reviewed${lapses ? `, ${plural(lapses, 'lapse')} caught early` : ' without a lapse'}.`
              : 'Your cards are resting until their next review date.'}
          </p>
          <div class="row">
            <button type="button" class="button primary" onClick={props.onExit}>
              Back to the studio
            </button>
            {done > 0 && (
              <button type="button" class="button" onClick={() => setAttempt((n) => n + 1)}>
                Check for more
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
            aria-label={flipped ? 'Answer. Activate to see the question' : 'Question. Activate to reveal the answer'}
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
              {card.explainerTitle ?? 'Open source'}
            </button>
            {card.hint && !flipped && !hinted && (
              <button type="button" class="link" onClick={() => setHinted(true)}>
                Show hint <kbd>H</kbd>
              </button>
            )}
          </div>
          {flipped ? (
            <div class="rating-bar" role="group" aria-label="How well did you remember it?">
              {RATINGS.map(([rating, label], i) => (
                <button key={rating} type="button" class={`rate rate-${rating}`} disabled={saving} onClick={() => void rate(rating)}>
                  <kbd>{i + 1}</kbd>
                  {label}
                </button>
              ))}
            </div>
          ) : (
            <div class="rating-bar">
              <button type="button" class="button primary wide" onClick={() => setFlipped(true)}>
                Show answer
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
