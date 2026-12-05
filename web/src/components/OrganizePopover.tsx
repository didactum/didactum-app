import { useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { DIFFICULTY_LABEL, KIND_LABEL } from '../lib/format';
import type { Difficulty, ExplainerDetail, ExplainerKind, Subject } from '../types';
import { notify } from './ui';

const parseTags = (text: string) => [...new Set(text.split(',').map((t) => t.trim()).filter(Boolean))];

export function OrganizePopover(props: {
  explainer: ExplainerDetail;
  subjects: Subject[];
  onSaved: (explainer: ExplainerDetail) => void;
  onDeleted: () => void;
  onClose: () => void;
}) {
  const { explainer } = props;
  const [subject, setSubject] = useState(explainer.subjectName ?? '');
  const [topic, setTopic] = useState(explainer.topicName ?? '');
  const [kind, setKind] = useState<ExplainerKind>(explainer.kind);
  const [difficulty, setDifficulty] = useState<Difficulty>(explainer.difficulty);
  const [tags, setTags] = useState(explainer.tags.join(', '));
  const [busy, setBusy] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const ref = useRef<HTMLFormElement>(null);

  useEffect(() => {
    ref.current?.querySelector('input')?.focus();
    const outside = (event: MouseEvent) => {
      // The parent also holds the toggle button, which closes it by itself.
      if (!ref.current?.parentElement?.contains(event.target as Node)) props.onClose();
    };
    // Registered after this click has finished.
    const timer = setTimeout(() => document.addEventListener('mousedown', outside));
    return () => {
      clearTimeout(timer);
      document.removeEventListener('mousedown', outside);
    };
  }, []);

  const topics = props.subjects.find((s) => s.name.toLowerCase() === subject.trim().toLowerCase())?.topics ?? [];

  const save = async (event: Event) => {
    event.preventDefault();
    const changes: Record<string, unknown> = {};
    if (subject.trim() !== (explainer.subjectName ?? '')) changes.subject = subject.trim();
    // Moving subject drops the old topic, so the topic is sent along with it.
    if (topic.trim() !== (explainer.topicName ?? '') || 'subject' in changes) changes.topic = topic.trim();
    if (kind !== explainer.kind) changes.kind = kind;
    if (difficulty !== explainer.difficulty) changes.difficulty = difficulty;
    if (JSON.stringify(parseTags(tags)) !== JSON.stringify(explainer.tags)) changes.tags = parseTags(tags);
    if (Object.keys(changes).length === 0) return props.onClose();
    setBusy(true);
    try {
      props.onSaved(await call<ExplainerDetail>('organize_explainer', { explainerId: explainer.id, ...changes }));
      props.onClose();
    } catch (error) {
      setBusy(false);
      notify(errorText(error), 'bad');
    }
  };

  const remove = async () => {
    if (!confirming) return setConfirming(true);
    try {
      await call('delete_explainer', { explainerId: explainer.id });
      props.onDeleted();
    } catch (error) {
      notify(errorText(error), 'bad');
    }
  };

  return (
    <form
      ref={ref}
      class="popover organize"
      aria-label="Organize explainer"
      onSubmit={save}
      onKeyDown={(e) => e.key === 'Escape' && (e.stopPropagation(), props.onClose())}
    >
      <label>
        Subject
        <input list="subject-names" value={subject} maxLength={80} placeholder="Unfiled" onInput={(e) => setSubject(e.currentTarget.value)} />
        <datalist id="subject-names">
          {props.subjects.map((s) => (
            <option key={s.id} value={s.name} />
          ))}
        </datalist>
      </label>
      <label>
        Topic
        <input list="topic-names" value={topic} maxLength={80} placeholder="None" onInput={(e) => setTopic(e.currentTarget.value)} />
        <datalist id="topic-names">
          {topics.map((t) => (
            <option key={t.id} value={t.name} />
          ))}
        </datalist>
      </label>
      <div class="field-pair">
        <label>
          Kind
          <select value={kind} onChange={(e) => setKind(e.currentTarget.value as ExplainerKind)}>
            {Object.entries(KIND_LABEL).map(([value, label]) => (
              <option key={value} value={value}>
                {label}
              </option>
            ))}
          </select>
        </label>
        <label>
          Difficulty
          <select value={difficulty} onChange={(e) => setDifficulty(e.currentTarget.value as Difficulty)}>
            {Object.entries(DIFFICULTY_LABEL).map(([value, label]) => (
              <option key={value} value={value}>
                {label}
              </option>
            ))}
          </select>
        </label>
      </div>
      <label>
        Tags, separated by commas
        <input value={tags} placeholder="exam, optics" onInput={(e) => setTags(e.currentTarget.value)} />
      </label>
      <footer>
        <button type="button" class="button danger" onClick={() => void remove()}>
          {confirming ? 'Delete for good?' : 'Delete'}
        </button>
        <button type="button" class="button ghost" onClick={props.onClose}>
          Cancel
        </button>
        <button type="submit" class="button primary" disabled={busy}>
          Save
        </button>
      </footer>
    </form>
  );
}
