// "Syllabus": the subject and unit names lessons are filed under. The tutor must pick from these,
// never from the wording of a question. Switch syllabi, import your school's, and file the
// lessons that never got a proper home.

import { useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { t, tn } from '../i18n';
import { acceptList, mimeTypeOf, toBase64 } from '../lib/files';
import { targetDateIso } from '../lib/format';
import type { ReclassifyReport, Syllabus, SyllabusList } from '../types';
import { Icon } from './Icons';
import { IconButton, Modal, notify } from './ui';

const counts = (subjects: number, units: number) =>
  t('syllabus.counts', { subjects: tn('count.subject', subjects), units: tn('count.unit', units) });

export const SYLLABUS_ACCEPT = acceptList('pdf', 'docx', 'pptx', 'image', 'txt', 'md', 'markdown');

export function SyllabusModal(props: { onClose: () => void; onLibraryChanged?: () => void }) {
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
      props.onLibraryChanged?.();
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
      notify(next ? t('syllabus.filedUnder', { name: next.name }) : t('syllabus.off'));
    });

  const imported = (syllabus: Syllabus) => {
    const units = syllabus.subjects.reduce((sum, s) => sum + s.topics.length, 0);
    notify(t('syllabus.imported', { name: syllabus.name, counts: counts(syllabus.subjects.length, units) }));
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
      notify(t('syllabus.deleted', { name: label }));
    });

  const setTargetDate = (id: string, date: string) =>
    run('targetDate', async () => {
      await call<Syllabus | null>('syllabus_set_target_date', {
        id,
        targetDate: date || null,
      });
      notify(date ? t('syllabus.targetDateSaved', { date }) : t('syllabus.targetDateCleared'));
    });

  const organize = () =>
    run('organize', async () => {
      const result = await call<ReclassifyReport>('reclassify_uncategorized_explainers');
      setReport(result);
      notify(
        result.moved.length
          ? t('syllabus.filed', { lessons: tn('count.lesson', result.moved.length) })
          : t('syllabus.nothingToFile'),
      );
    });

  const undo = () =>
    run('undo', async () => {
      const { restored } = await call<{ restored: number }>('reclassify_undo', {
        batchId: list?.pendingUndoBatchId ?? undefined,
      });
      setReport(null);
      notify(tn('syllabus.undone', restored));
    });

  return (
    <Modal label={t('syllabus.title')} class="drawer syllabus" onClose={props.onClose}>
      <header class="drawer-head">
        <h2>{t('syllabus.title')}</h2>
        <IconButton icon="close" label={t('common.close')} onClick={props.onClose} />
      </header>

      <div class="drawer-body">
        {error && (
          <p class="notice bad" role="alert">
            <Icon name="alert" />
            <span>{error}</span>
          </p>
        )}
        {list === null ? (
          !error && <p class="rail-hint">{t('syllabus.reading')}</p>
        ) : (
          <>
            <section aria-label={t('syllabus.choose')}>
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
                        {item.isBuiltin ? `${t('syllabus.builtIn')} · ` : ''}
                        {counts(item.subjectCount, item.topicCount)}
                        {item.targetDate ? ` · ${targetDateIso(item.targetDate)}` : ''}
                      </span>
                    </button>
                    {!item.isBuiltin && (
                      <IconButton icon="trash" label={t('syllabus.deleteLabel', { name: item.name })} disabled={busy !== null} onClick={() => void remove(item.id, item.name)} />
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
                    <strong>{t('syllabus.none')}</strong>
                  </button>
                </li>
              </ul>
            </section>

            {active && (
              <section aria-label={t('syllabus.subjectsOf', { name: active.name })}>
                <h3>{active.name}</h3>
                <label class="field syllabus-target-date">
                  <span>{t('syllabus.targetDate')}</span>
                  <div class="syllabus-date-row">
                    <input
                      type="date"
                      value={targetDateIso(active.targetDate)}
                      disabled={busy !== null}
                      onChange={(e) => void setTargetDate(active.id, e.currentTarget.value)}
                    />
                    {active.targetDate != null && (
                      <button
                        type="button"
                        class="button ghost small"
                        disabled={busy !== null}
                        onClick={() => void setTargetDate(active.id, '')}
                      >
                        {t('syllabus.targetDateClear')}
                      </button>
                    )}
                  </div>
                </label>
                <div class="syllabus-subjects">
                  {active.subjects.map((subject) => (
                    <details key={subject.name}>
                      <summary>
                        {subject.name}
                        <span>{tn('count.unit', subject.topics.length)}</span>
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

            <section aria-label={t('syllabus.unfiled')}>
              <h3>{t('syllabus.unfiled')}</h3>
              <div class="panel-actions start">
                <button type="button" class="button primary" disabled={busy !== null || active === null} onClick={() => void organize()}>
                  <Icon name="spark" />
                  {busy === 'organize' ? t('syllabus.organizing') : t('syllabus.organize')}
                </button>
                {list.pendingUndoBatchId && (
                  <button type="button" class="button ghost" disabled={busy !== null} onClick={() => void undo()}>
                    <Icon name="history" />
                    {t('syllabus.undo')}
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
                  {report.unmatched.length > 0 && <li class="rail-hint">{t('syllabus.leftAlone', { lessons: tn('count.lesson', report.unmatched.length) })}</li>}
                </ul>
              )}
            </section>

            <section aria-label={t('syllabus.import')}>
              <h3>{t('syllabus.import')}</h3>
              <label class="field">
                <span>{t('syllabus.name')}</span>
                <input value={name} placeholder={t('syllabus.namePlaceholder')} maxLength={80} onInput={(e) => setName(e.currentTarget.value)} />
              </label>
              <label class="field">
                <span>{t('syllabus.outline')}</span>
                <textarea
                  rows={7}
                  value={pasted}
                  placeholder={t('syllabus.outlinePlaceholder')}
                  onInput={(e) => setPasted(e.currentTarget.value)}
                />
              </label>
              <div class="panel-actions start">
                <button type="button" class="button primary" disabled={busy !== null || !pasted.trim()} onClick={() => void importText()}>
                  {busy === 'import' ? t('syllabus.importing') : t('syllabus.importPasted')}
                </button>
                <button type="button" class="button ghost" disabled={busy !== null} onClick={() => fileInput.current?.click()}>
                  <Icon name="attach" />
                  {t('syllabus.chooseFile')}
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
