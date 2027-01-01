// Tasks: one folder, one thing to do in it, and every change shown before it is made.

import type { ComponentChildren } from 'preact';
import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText, subscribeEvents } from '../api';
import { type MessageKey, t, tn } from '../i18n';
import { Markdown } from '../lib/markdown';
import { OFFERS_VISUALS, producersFor, TASKS, useVisuals } from '../lib/visuals';
import type { FolderTask, TaskChange, TaskKind, TaskRefusal, TaskStep } from '../types';
import { Icon, type IconName } from './Icons';
import { notify } from './ui';

const fail = (reason: unknown) => notify(errorText(reason), 'bad');

const KINDS: TaskKind[] = ['summarize', 'organize', 'draft', 'transform'];
/** The rest say enough by themselves. */
const NEEDS_WORDS: TaskKind[] = ['draft', 'transform'];

const STEP: Record<TaskStep['id'], MessageKey> = {
  look: 'tasks.stepLook',
  choose: 'tasks.stepChoose',
  read: 'tasks.stepRead',
  write: 'tasks.stepWrite',
  check: 'tasks.stepCheck',
};

const refusal = (reason: TaskRefusal): string => t(`reason.${reason}`);

function Steps({ steps }: { steps: TaskStep[] }) {
  return (
    <ol class="task-steps" aria-label={t('tasks.steps')}>
      {steps.map((step) => (
        <li key={step.id} data-state={step.state}>
          {step.state === 'running' ? <i class="task-spinner" /> : <Icon name={step.state === 'done' ? 'check' : 'alert'} size={14} />}
          <span>{t(STEP[step.id])}</span>
          <small class="ellipsis" dir="auto">
            {step.path ?? (step.count !== null && step.count > 0 ? step.count : '')}
          </small>
        </li>
      ))}
    </ol>
  );
}

const ACTION: Record<TaskChange['action'], [IconName, MessageKey]> = {
  create: ['plus', 'tasks.create'],
  edit: ['pen', 'tasks.edit'],
  move: ['arrow', 'tasks.move'],
  page: ['board', 'tasks.page'],
};

function Change(props: { change: TaskChange; open: boolean; included: boolean; reviewing: boolean; onInclude: () => void }) {
  const { change, reviewing } = props;
  const [icon, action] = ACTION[change.action];
  const name = (
    <>
      <Icon name={icon} size={14} />
      <span class="task-path" dir="auto">
        {change.from && <s>{change.from}</s>}
        <span>{change.path}</span>
      </span>
      <small>{t(action)}</small>
      {(change.added > 0 || change.removed > 0) && (
        <small class="task-count" dir="ltr">
          {change.added > 0 && <ins>+{change.added}</ins>} {change.removed > 0 && <del>−{change.removed}</del>}
        </small>
      )}
      {change.applied && <Icon name="check" size={14} class="task-applied" />}
    </>
  );
  return (
    <li class="task-change" data-applied={change.applied || undefined}>
      {reviewing && (
        <input
          type="checkbox"
          aria-label={t('tasks.include', { path: change.path })}
          checked={props.included}
          disabled={change.refused !== null}
          onChange={props.onInclude}
        />
      )}
      {change.diff.length > 0 ? (
        <details open={props.open}>
          <summary>{name}</summary>
          <pre class="agent-diff" dir="auto">
            {change.diff.map((line, i) => (
              <span key={i} class={line.sign === '+' ? 'add' : line.sign === '-' ? 'del' : line.sign === '@' ? 'gap' : undefined}>
                {line.sign === '@' ? '⋯' : `${line.sign} ${line.text}`}
                {'\n'}
              </span>
            ))}
          </pre>
        </details>
      ) : (
        <div class="task-line">{name}</div>
      )}
      {change.refused && <p class="work-error">{refusal(change.refused)}</p>}
    </li>
  );
}

export function TasksView({
  header,
  needsModel,
  onGetModel,
}: {
  /** The model at work, as above a chat. */
  header?: ComponentChildren;
  needsModel: boolean;
  onGetModel: () => void;
}) {
  const [task, setTask] = useState<FolderTask | null>(null);
  const [kind, setKind] = useState<TaskKind>('summarize');
  const [words, setWords] = useState('');
  const [left, setLeft] = useState<ReadonlySet<number>>(new Set());
  const [busy, setBusy] = useState(false);
  const [refused, setRefused] = useState<{ args: Record<string, unknown>; message: string } | null>(null);
  const [visuals, toggleVisuals] = useVisuals(TASKS);

  const told = useRef(0);
  const act = useCallback(async (cmd: string, args: Record<string, unknown> = {}) => {
    setBusy(true);
    setRefused(null);
    const before = told.current;
    try {
      const next = await call<FolderTask | null>(cmd, args);
      // An event that came meanwhile is newer than the reply.
      if (next && told.current === before) setTask(next);
    } catch (reason) {
      // A task that never began says so where it was asked for, with the way to ask again.
      if (cmd === 'tasks_run') setRefused({ args, message: errorText(reason) });
      else fail(reason);
    }
    setBusy(false);
  }, []);
  useEffect(() => {
    void act('tasks_state');
    return subscribeEvents({
      task: (next) => {
        told.current += 1;
        setTask(next);
      },
      reconnected: () => void act('tasks_state'),
    });
  }, [act]);

  if (!task) return <section class="code" aria-busy="true" />;
  if (!task.folder)
    return (
      <section class="tasks" aria-label={t('mode.tasks')}>
        {header}
        <div class="tasks-empty">
          <Icon name="folder" size={40} />
          <h1>{t('tasks.title')}</h1>
          <button type="button" class="button primary" disabled={busy} onClick={() => void act('tasks_pick_folder')}>
            {t('tasks.choose')}
          </button>
        </div>
      </section>
    );

  const running = task.status === 'running';
  const reviewing = task.status === 'review';
  const chosen = task.changes.filter((c) => !c.refused && !left.has(c.id)).map((c) => c.id);
  const start = () => {
    if (busy || needsModel || (NEEDS_WORDS.includes(kind) && !words.trim())) return;
    setLeft(new Set());
    void act('tasks_run', { kind, instruction: words.trim(), producers: producersFor(TASKS) });
  };

  return (
    <section class="tasks" aria-label={t('mode.tasks')}>
      <header class="tasks-head">
        {header}
        <button
          type="button"
          class="button small task-folder"
          title={task.folder.path}
          aria-label={`${task.folder.name} · ${t('tasks.change')}`}
          disabled={busy || running}
          onClick={() => void act('tasks_pick_folder')}
        >
          <Icon name="folder" size={14} />
          <span class="ellipsis" dir="auto">
            {task.folder.name}
          </span>
        </button>
      </header>
      <div class="tasks-body">
        {refused && (
          <p class="work-error" role="alert">
            {refused.message}{' '}
            <button type="button" class="button small" disabled={busy} onClick={() => void act('tasks_run', refused.args)}>
              {t('common.tryAgain')}
            </button>
          </p>
        )}
        {task.status === 'ready' ? (
          <form
            class="task-form"
            onSubmit={(event) => {
              event.preventDefault();
              start();
            }}
          >
            <div class="segmented" role="group" aria-label={t('tasks.kind')}>
              {KINDS.map((id) => (
                <button key={id} type="button" aria-pressed={kind === id} onClick={() => setKind(id)}>
                  {t(`tasks.${id}`)}
                </button>
              ))}
            </div>
            <textarea
              rows={3}
              dir="auto"
              aria-label={t('tasks.ask')}
              placeholder={t('tasks.ask')}
              required={NEEDS_WORDS.includes(kind)}
              value={words}
              onInput={(e) => setWords(e.currentTarget.value)}
              onKeyDown={(e) => {
                if (e.key !== 'Enter' || e.shiftKey || e.isComposing) return;
                e.preventDefault();
                start();
              }}
            />
            <div class="work-row">
              {needsModel ? (
                <button type="button" class="button primary" onClick={onGetModel}>
                  {t('code.getModel')}
                </button>
              ) : (
                <button type="submit" class="button primary" disabled={busy || (NEEDS_WORDS.includes(kind) && !words.trim())}>
                  {t('tasks.start')}
                </button>
              )}
              {OFFERS_VISUALS && (
                <button type="button" class="button small ghost visuals" aria-pressed={visuals} onClick={toggleVisuals}>
                  <Icon name="board" size={14} /> {t('work.visuals')}
                </button>
              )}
            </div>
          </form>
        ) : (
          <div class="task-run">
            <p class="task-ask" dir="auto">
              <strong>{task.kind && t(`tasks.${task.kind}`)}</strong> {task.instruction}
            </p>
            <Steps steps={task.steps} />
            {task.error && (
              <p class="work-error" role="alert">
                {task.error}{' '}
                {task.kind && !running && (
                  <button
                    type="button"
                    class="button small"
                    disabled={busy || needsModel}
                    onClick={() => void act('tasks_run', { kind: task.kind, instruction: task.instruction, producers: producersFor(TASKS) })}
                  >
                    {t('common.tryAgain')}
                  </button>
                )}
              </p>
            )}
            {task.answer && <Markdown text={task.answer} streaming={running} copyable={!running} />}
            {task.changes.length > 0 && (
              <ul class="task-changes">
                {task.changes.map((change) => (
                  <Change
                    key={change.id}
                    change={change}
                    open={task.changes.length === 1}
                    reviewing={reviewing}
                    included={!change.refused && !left.has(change.id)}
                    onInclude={() =>
                      setLeft((now) => {
                        const next = new Set(now);
                        if (!next.delete(change.id)) next.add(change.id);
                        return next;
                      })
                    }
                  />
                ))}
              </ul>
            )}
            {task.skipped.length > 0 && (
              <details class="task-skipped">
                <summary>
                  {t('tasks.skipped')} · {task.skipped.length}
                </summary>
                <ul>
                  {task.skipped.map((file, i) => (
                    <li key={i}>
                      <span dir="auto">{file.path}</span> <small>{refusal(file.reason)}</small>
                    </li>
                  ))}
                </ul>
              </details>
            )}
            <div class="work-row task-actions" role="status">
              {running ? (
                <button type="button" class="button" onClick={() => void call('tasks_stop').catch(fail)}>
                  {t('chat.stop')}
                </button>
              ) : (
                <>
                  {reviewing && task.changes.some((c) => !c.refused && !c.applied) && (
                    <button type="button" class="button primary" disabled={busy || !chosen.length} onClick={() => void act('tasks_apply', { changes: chosen })}>
                      {tn('tasks.apply', chosen.length)}
                    </button>
                  )}
                  {task.status === 'applied' && (task.changes.length === 0 || task.changes.some((c) => c.applied)) && (
                    <strong>{t('tasks.applied')}</strong>
                  )}
                  {task.status === 'stopped' && <strong>{t('tasks.stopped')}</strong>}
                  {task.canUndo && (
                    <button type="button" class="button" disabled={busy} onClick={() => void act('tasks_undo')}>
                      {t('common.undo')}
                    </button>
                  )}
                  <button
                    type="button"
                    class="button ghost"
                    disabled={busy}
                    onClick={() => {
                      // What went wrong is worth another try with the same words.
                      if (task.status !== 'failed' && task.status !== 'stopped') setWords('');
                      void act('tasks_clear');
                    }}
                  >
                    {t('tasks.new')}
                  </button>
                </>
              )}
            </div>
          </div>
        )}
      </div>
    </section>
  );
}
