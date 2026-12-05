// "Syllabus": the subject and unit names lessons are filed under. The tutor must pick from these,
// never from the wording of a question. Switch syllabi, import your school's, and file the
// lessons that never got a proper home.

import { useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { mimeTypeOf, toBase64 } from '../lib/files';
import { plural } from '../lib/format';
import type { ReclassifyReport, Syllabus, SyllabusList } from '../types';
import { Icon } from './Icons';
import { IconButton, Modal, notify } from './ui';

export const SYLLABUS_ACCEPT = '.pdf,.docx,.txt,.md,.markdown,.png,.jpg,.jpeg,.heic,.heif,.webp,.tif,.tiff';

export function SyllabusModal(props: { tutorName: string; onClose: () => void }) {
  const [list, setList] = useState<SyllabusList | null>(null);
  const [active, setActive] = useState<Syllabus | null>(null);
  const [pasted, setPasted] = useState('');
  const [name, setName] = useState('');
  const [report, setReport] = useState<ReclassifyReport | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const fileInput = useRef<HTMLInputElement>(null);

  const refresh = async () => {
    const [nextList, nextActive] = await Promise.all([
      call<SyllabusList>('syllabus_list'),
      call<Syllabus | null>('syllabus_get_active'),
    ]);
    setList(nextList);
    setActive(nextActive);
  };

  useEffect(() => {
    refresh().catch((reason) => setError(errorText(reason)));
  }, []);

  const run = async (label: string, work: () => Promise<void>) => {
    setBusy(label);
    setError(null);
    try {
      await work();
      await refresh();
    } catch (reason) {
      setError(errorText(reason));
    } finally {
      setBusy(null);
    }
  };

  const choose = (id: string | null) =>
    run('switch', async () => {
      const next = await call<Syllabus | null>('syllabus_set_active', { id });
      notify(next ? `Lessons now file under ${next.name}.` : 'Syllabus off: the tutor may name subjects freely.');
    });

  const imported = (syllabus: Syllabus) => {
    const units = syllabus.subjects.reduce((sum, s) => sum + s.topics.length, 0);
    notify(`${syllabus.name}: ${plural(syllabus.subjects.length, 'subject')}, ${plural(units, 'unit')}.`);
    setPasted('');
    setName('');
  };

  const importText = () =>
    run('import', async () => {
      imported(await call<Syllabus>('syllabus_import_text', { text: pasted, name: name.trim() || undefined }));
    });

  const importFile = (file: File) =>
    run('import', async () => {
      imported(
        await call<Syllabus>('syllabus_import_file', {
          filename: file.name,
          mimeType: mimeTypeOf(file),
          dataBase64: await toBase64(file),
          name: name.trim() || undefined,
        }),
      );
    });

  const remove = (id: string, label: string) =>
    run('delete', async () => {
      await call('syllabus_delete', { id });
      notify(`${label} deleted.`);
    });

  const organize = () =>
    run('organize', async () => {
      const result = await call<ReclassifyReport>('reclassify_uncategorized_explainers');
      setReport(result);
      notify(result.moved.length ? `Filed ${plural(result.moved.length, 'lesson')}.` : 'Nothing to file: every lesson already has a home.');
    });

  const undo = () =>
    run('undo', async () => {
      const { restored } = await call<{ restored: number }>('reclassify_undo', {
        batchId: list?.pendingUndoBatchId ?? undefined,
      });
      setReport(null);
      notify(`Put ${plural(restored, 'lesson')} back where ${restored === 1 ? 'it was' : 'they were'}.`);
    });

  const tutor = props.tutorName === 'Tutor' ? 'Your tutor' : props.tutorName;

  return (
    <Modal label="Syllabus" class="drawer syllabus" onClose={props.onClose}>
      <header class="drawer-head">
        <div>
          <h2>Syllabus</h2>
          <p>Lessons are filed under these subjects and units. {tutor} picks from them, never from the wording of your question.</p>
        </div>
        <IconButton icon="close" label="Close" onClick={props.onClose} />
      </header>

      <div class="drawer-body">
        {error && (
          <p class="notice bad" role="alert">
            <Icon name="alert" />
            <span>{error}</span>
          </p>
        )}
        {list === null ? (
          !error && <p class="rail-hint">Reading your syllabus…</p>
        ) : (
          <>
            <section aria-label="Choose a syllabus">
              <ul class="syllabus-choices">
                {list.syllabi.map((item) => (
                  <li key={item.id}>
                    <button
                      type="button"
                      class="syllabus-choice"
                      aria-pressed={item.isActive}
                      disabled={busy !== null}
                      onClick={() => !item.isActive && void choose(item.id)}
                    >
                      <strong>{item.name}</strong>
                      <span>
                        {item.isBuiltin ? 'Built in · ' : ''}
                        {plural(item.subjectCount, 'subject')}, {plural(item.topicCount, 'unit')}
                      </span>
                    </button>
                    {!item.isBuiltin && (
                      <IconButton icon="trash" label={`Delete ${item.name}`} disabled={busy !== null} onClick={() => void remove(item.id, item.name)} />
                    )}
                  </li>
                ))}
                <li>
                  <button
                    type="button"
                    class="syllabus-choice"
                    aria-pressed={active === null}
                    disabled={busy !== null}
                    onClick={() => active !== null && void choose(null)}
                  >
                    <strong>No syllabus</strong>
                    <span>Any subject name except a pasted question</span>
                  </button>
                </li>
              </ul>
            </section>

            {active && (
              <section aria-label={`${active.name} subjects`}>
                <h3>{active.name}</h3>
                <div class="syllabus-subjects">
                  {active.subjects.map((subject) => (
                    <details key={subject.name}>
                      <summary>
                        {subject.name}
                        <span>{plural(subject.topics.length, 'unit')}</span>
                      </summary>
                      <ul>
                        {subject.topics.map((topic) => (
                          <li key={topic.name} class="tag">
                            {topic.code && !topic.name.startsWith(topic.code) ? `${topic.code} · ` : ''}
                            {topic.name}
                          </li>
                        ))}
                      </ul>
                    </details>
                  ))}
                </div>
              </section>
            )}

            <section aria-label="Unfiled lessons">
              <h3>Unfiled lessons</h3>
              <p class="rail-hint">
                Files lessons with no subject, a “General” subject, or a question for a subject under the matching syllabus unit. Nothing is
                guessed: lessons without a clear match stay where they are.
              </p>
              <div class="panel-actions start">
                <button type="button" class="button primary" disabled={busy !== null || active === null} onClick={() => void organize()}>
                  <Icon name="spark" />
                  {busy === 'organize' ? 'Organizing…' : 'Auto-organize Unfiled Lessons'}
                </button>
                {list.pendingUndoBatchId && (
                  <button type="button" class="button ghost" disabled={busy !== null} onClick={() => void undo()}>
                    <Icon name="history" />
                    Undo
                  </button>
                )}
              </div>
              {report && (report.moved.length > 0 || report.unmatched.length > 0) && (
                <ul class="syllabus-report">
                  {report.moved.map((item) => (
                    <li key={item.explainerId}>
                      <span>{item.title}</span>
                      <Icon name="chevron" size={12} />
                      <span>
                        {item.subjectName}
                        {item.topicName ? ` / ${item.topicName}` : ''}
                      </span>
                    </li>
                  ))}
                  {report.unmatched.length > 0 && <li class="rail-hint">{plural(report.unmatched.length, 'lesson')} left as they were.</li>}
                </ul>
              )}
            </section>

            <section aria-label="Import a syllabus">
              <h3>Import your school's syllabus</h3>
              <p class="rail-hint">Paste the outline or choose a PDF, Word document, text file or photo. Headings, “Unit 1: …” lines and lists become subjects and units; it is read on this Mac.</p>
              <label class="field">
                <span>Name</span>
                <input value={name} placeholder="e.g. Lincoln High AP Biology" maxLength={80} onInput={(e) => setName(e.currentTarget.value)} />
              </label>
              <label class="field">
                <span>Outline</span>
                <textarea
                  rows={7}
                  value={pasted}
                  placeholder={'AP Biology\nUnit 1: Chemistry of Life\nUnit 2: Cell Structure and Function'}
                  onInput={(e) => setPasted(e.currentTarget.value)}
                />
              </label>
              <div class="panel-actions start">
                <button type="button" class="button primary" disabled={busy !== null || !pasted.trim()} onClick={() => void importText()}>
                  {busy === 'import' ? 'Importing…' : 'Import pasted outline'}
                </button>
                <button type="button" class="button ghost" disabled={busy !== null} onClick={() => fileInput.current?.click()}>
                  <Icon name="attach" />
                  Choose a file
                </button>
                <input
                  ref={fileInput}
                  type="file"
                  accept={SYLLABUS_ACCEPT}
                  hidden
                  onChange={(e) => {
                    const file = e.currentTarget.files?.[0];
                    e.currentTarget.value = '';
                    if (file) void importFile(file);
                  }}
                />
              </div>
            </section>
          </>
        )}
      </div>
    </Modal>
  );
}
