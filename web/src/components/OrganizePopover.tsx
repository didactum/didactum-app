import type { ComponentChildren, RefObject } from 'preact';
import { useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { t } from '../i18n';
import { DIFFICULTIES, difficultyLabel, EXPLAINER_KINDS, kindLabel } from '../lib/format';
import type { Difficulty, ExplainerDetail, ExplainerKind, Subject } from '../types';
import { notify } from './ui';

const parseTags = (text: string) => [...new Set(text.split(',').map((t) => t.trim()).filter(Boolean))];

/** A popover under its toggle: takes the focus on opening, and a press outside closes it. */
function usePopover(ref: RefObject<HTMLElement>, onClose: () => void) {
  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => {
    // A tool, not a text field: opening the menu must not raise a keyboard.
    ref.current?.querySelector<HTMLElement>('button:not(:disabled)')?.focus();
    const outside = (event: MouseEvent) => {
      // The parent also holds the toggle button, which closes it by itself.
      if (!ref.current?.parentElement?.contains(event.target as Node)) close.current();
    };
    // Registered after this click has finished.
    const timer = setTimeout(() => document.addEventListener('mousedown', outside));
    return () => {
      clearTimeout(timer);
      document.removeEventListener('mousedown', outside);
    };
  }, []);
}

export function LessonMenu(props: { label: string; onClose: () => void; children: ComponentChildren }) {
  const ref = useRef<HTMLDivElement>(null);
  usePopover(ref, props.onClose);
  return (
    <div
      ref={ref}
      class="popover lesson-menu"
      role="group"
      aria-label={props.label}
      onKeyDown={(e) => e.key === 'Escape' && (e.stopPropagation(), props.onClose())}
    >
      {props.children}
    </div>
  );
}

export function OrganizePopover(props: {
  explainer: ExplainerDetail;
  subjects: Subject[];
  onSaved: (explainer: ExplainerDetail) => void;
  onDeleted: () => void;
  onRestored?: () => void;
  onClose: () => void;
}) {
  const { explainer } = props;
  const [title, setTitle] = useState(explainer.title);
  const [subject, setSubject] = useState(explainer.subjectName ?? '');
  const [topic, setTopic] = useState(explainer.topicName ?? '');
  const [kind, setKind] = useState<ExplainerKind>(explainer.kind);
  const [difficulty, setDifficulty] = useState<Difficulty>(explainer.difficulty);
  const [tags, setTags] = useState(explainer.tags.join(', '));
  const [busy, setBusy] = useState(false);
  const ref = useRef<HTMLFormElement>(null);

  usePopover(ref, props.onClose);

  const topics = props.subjects.find((s) => s.name.toLowerCase() === subject.trim().toLowerCase())?.topics ?? [];

  const save = async (event: Event) => {
    event.preventDefault();
    const changes: Record<string, unknown> = {};
    if (title.trim() && title.trim() !== explainer.title) changes.title = title.trim();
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
    setBusy(true);
    try {
      await call('delete_explainer', { explainerId: explainer.id });
      const onRestored = props.onRestored;
      props.onDeleted();
      notify(t('trash.deleted', { title: explainer.title }), 'note', [
        {
          label: t('common.undo'),
          run: () => {
            void call('restore_explainer', { explainerId: explainer.id }).then(
              () => onRestored?.(),
              (error) => notify(errorText(error), 'bad'),
            );
          },
        },
      ]);
    } catch (error) {
      setBusy(false);
      notify(errorText(error), 'bad');
    }
  };

  return (
    <form
      ref={ref}
      class="popover organize"
      aria-label={t('organize.label')}
      onSubmit={save}
      onKeyDown={(e) => e.key === 'Escape' && (e.stopPropagation(), props.onClose())}
    >
      <label>
        {t('organize.title')}
        <input value={title} maxLength={200} dir="auto" onInput={(e) => setTitle(e.currentTarget.value)} />
      </label>
      <label>
        {t('organize.subject')}
        <input list="subject-names" value={subject} maxLength={80} placeholder={t('common.unfiled')} dir="auto" onInput={(e) => setSubject(e.currentTarget.value)} />
        <datalist id="subject-names">
          {props.subjects.map((s) => (
            <option key={s.id} value={s.name} />
          ))}
        </datalist>
      </label>
      <label>
        {t('organize.topic')}
        <input list="topic-names" value={topic} maxLength={80} placeholder={t('organize.none')} dir="auto" onInput={(e) => setTopic(e.currentTarget.value)} />
        <datalist id="topic-names">
          {topics.map((t) => (
            <option key={t.id} value={t.name} />
          ))}
        </datalist>
      </label>
      <div class="field-pair">
        <label>
          {t('library.kind')}
          <select value={kind} onChange={(e) => setKind(e.currentTarget.value as ExplainerKind)}>
            {EXPLAINER_KINDS.map((value) => (
              <option key={value} value={value}>
                {kindLabel(value)}
              </option>
            ))}
          </select>
        </label>
        <label>
          {t('organize.difficulty')}
          <select value={difficulty} onChange={(e) => setDifficulty(e.currentTarget.value as Difficulty)}>
            {DIFFICULTIES.map((value) => (
              <option key={value} value={value}>
                {difficultyLabel(value)}
              </option>
            ))}
          </select>
        </label>
      </div>
      <label>
        {t('organize.tags')}
        <input value={tags} placeholder={t('organize.tagsExample')} dir="auto" onInput={(e) => setTags(e.currentTarget.value)} />
      </label>
      <footer>
        <button type="button" class="button danger" disabled={busy} onClick={() => void remove()}>
          {t('common.delete')}
        </button>
        <button type="button" class="button ghost" onClick={props.onClose}>
          {t('common.cancel')}
        </button>
        <button type="submit" class="button primary" disabled={busy}>
          {t('common.save')}
        </button>
      </footer>
    </form>
  );
}
