// Files that land by AirDrop (or "Open with Didactum") while the app is open. A single file
// offers one-click study; multiple files group into a multi-file inspection card so a batch
// (e.g. a multi-page worksheet) can be inspected and studied together in one turn.

import { useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { t, tn } from '../i18n';
import type { AirDropArrival, AttachmentRecord } from '../types';
import { Icon } from './Icons';
import type { ArchiveMergeReport } from '../types';
import { mergeSummary } from './ProfileSwitcher';
import { notify } from './ui';

const KIND_LABEL = {
  image: 'airdrop.photo',
  pdf: 'airdrop.pdf',
  docx: 'airdrop.docx',
  apkg: 'airdrop.apkg',
  archive: 'airdrop.archive',
} as const;
const kindLabel = (kind: string) => t(KIND_LABEL[kind as keyof typeof KIND_LABEL] ?? 'airdrop.file');
const isApkg = (arrival: AirDropArrival) => arrival.kind === 'apkg' || /\.apkg$/i.test(arrival.filename);
const isDeckText = (arrival: AirDropArrival) => /\.(tsv|csv)$/i.test(arrival.filename);

export const sizeLabel = (bytes: number): string =>
  bytes >= 1024 * 1024 ? `${(bytes / (1024 * 1024)).toFixed(1)} MB` : `${Math.max(1, Math.round(bytes / 1024))} KB`;

const arrivalTitle = (arrival: AirDropArrival): string => arrival.title?.trim() || arrival.filename;

export function arrivalMeta(arrival: AirDropArrival, includeAirdrop = false): string {
  const title = arrival.title?.trim();
  const detail = title
    ? title.toLowerCase() !== arrival.filename.toLowerCase()
      ? arrival.filename
      : ''
    : sizeLabel(arrival.sizeBytes);
  return [
    kindLabel(arrival.kind),
    ...(detail ? [detail] : []),
    ...(includeAirdrop && arrival.viaAirdrop ? ['AirDrop'] : []),
  ].join(' · ');
}

export interface AirDropToastProps {
  arrivals: AirDropArrival[];
  /** The tutor is answering in the open chat. */
  streaming: boolean;
  /** Reads the file on the backend and attaches it to the open chat. */
  ingest: (arrival: AirDropArrival) => Promise<AttachmentRecord>;
  /** Starts a lesson on these attachments. */
  study: (records: AttachmentRecord[]) => void;
  /** Stops the answer in progress. */
  stop: () => unknown;
  /** Imports an `.apkg` / `.tsv` / `.csv` arrival directly into ReviewDeck without requiring AI. */
  onImportDeck?: (arrival: AirDropArrival) => Promise<void>;
  /** The arrival was taken or dismissed. */
  onDone: (id: string) => void;
}

type Action = 'study' | 'queue' | 'interrupt';

export function AirDropToast(props: AirDropToastProps) {
  const [staged, setStaged] = useState<AttachmentRecord[]>([]);
  const [working, setWorking] = useState<Set<string>>(new Set());
  const [deselected, setDeselected] = useState<Set<string>>(new Set());
  const live = useRef(props);
  live.current = props;

  // Prune deselected ids that are no longer present in arrivals.
  useEffect(() => {
    setDeselected((prev) => {
      if (prev.size === 0) return prev;
      const present = new Set(props.arrivals.map((a) => a.id));
      let changed = false;
      const next = new Set<string>();
      for (const id of prev) {
        if (present.has(id)) next.add(id);
        else changed = true;
      }
      return changed ? next : prev;
    });
  }, [props.arrivals]);

  // Staged files follow the lesson the moment it ends (or is interrupted).
  useEffect(() => {
    if (props.streaming || staged.length === 0) return;
    setStaged([]);
    live.current.study(staged);
  }, [props.streaming, staged]);

  const takeMany = async (batch: AirDropArrival[], action: Action) => {
    if (batch.length === 0) return;
    const ids = batch.map((a) => a.id);
    setWorking((all) => {
      const next = new Set(all);
      for (const id of ids) next.add(id);
      return next;
    });
    const records: AttachmentRecord[] = [];
    const doneIds: string[] = [];
    try {
      for (const arrival of batch) {
        try {
          const record = await live.current.ingest(arrival);
          records.push(record);
          doneIds.push(arrival.id);
        } catch (error) {
          notify(t('airdrop.unreadable', { file: arrival.filename, error: errorText(error) }), 'bad');
        }
      }
      if (records.length === 0) return;
      if (action === 'study' && !live.current.streaming) {
        for (const id of doneIds) live.current.onDone(id);
        live.current.study(records);
      } else {
        setStaged((all) => [...all, ...records]);
        for (const id of doneIds) live.current.onDone(id);
        if (action === 'interrupt') await live.current.stop();
      }
    } finally {
      setWorking((all) => {
        const next = new Set(all);
        for (const id of ids) next.delete(id);
        return next;
      });
    }
  };

  const toggleSelected = (id: string) =>
    setDeselected((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });

  const importArrival = async (arrival: AirDropArrival) => {
    if (!live.current.onImportDeck) return;
    setWorking((all) => new Set(all).add(arrival.id));
    try {
      await live.current.onImportDeck(arrival);
      live.current.onDone(arrival.id);
    } catch (error) {
      notify(t('airdrop.unreadable', { file: arrival.filename, error: errorText(error) }), 'bad');
    } finally {
      setWorking((all) => {
        const next = new Set(all);
        next.delete(arrival.id);
        return next;
      });
    }
  };

  if (props.arrivals.length === 0 && staged.length === 0) return null;

  // A learner archive is merged into the library, never studied: it keeps its own card.
  const archives = props.arrivals.filter((a) => a.kind === 'archive');
  const files = props.arrivals.filter((a) => a.kind !== 'archive');
  const mergeArchive = async (arrival: AirDropArrival) => {
    setWorking((all) => new Set(all).add(arrival.id));
    try {
      notify(mergeSummary(await call<ArchiveMergeReport>('profile_archive_merge', { path: arrival.path })));
      props.onDone(arrival.id);
    } catch (error) {
      notify(errorText(error), 'bad');
    } finally {
      setWorking((all) => {
        const next = new Set(all);
        next.delete(arrival.id);
        return next;
      });
    }
  };

  const isMulti = files.length >= 2;
  const selectedArrivals = files.filter((a) => !deselected.has(a.id));
  const anyBusy = files.some((a) => working.has(a.id));
  const totalBytes = files.reduce((sum, a) => sum + a.sizeBytes, 0);

  return (
    <aside class="airdrop-queue" aria-label={t('airdrop.label')}>
      {archives.map((arrival) => (
        <div key={arrival.id} class="airdrop-card" role="status">
          <Icon name="airdrop" size={18} />
          <div class="airdrop-text">
            <strong class="ellipsis">{arrival.filename}</strong>
            <small>{arrivalMeta(arrival, true)}</small>
          </div>
          <div class="airdrop-actions">
            <button type="button" class="button primary" disabled={working.has(arrival.id)} onClick={() => void mergeArchive(arrival)}>
              {t('airdrop.merge')}
            </button>
            <button type="button" class="button ghost" disabled={working.has(arrival.id)} onClick={() => props.onDone(arrival.id)}>
              {t('common.dismiss')}
            </button>
          </div>
        </div>
      ))}
      {isMulti ? (
        <div class="airdrop-card airdrop-batch" role="region" aria-label={t('airdrop.batchTitle', { files: tn('count.file', files.length) })}>
          <Icon name="airdrop" size={18} />
          <div class="airdrop-text">
            <strong>{t('airdrop.batchTitle', { files: tn('count.file', files.length) })}</strong>
            <small>
              {sizeLabel(totalBytes)}
              {files.some((a) => a.viaAirdrop) ? ' · AirDrop' : ''}
            </small>
          </div>
          <ul class="airdrop-batch-list">
            {files.map((arrival) => {
              const busy = working.has(arrival.id);
              const checked = !deselected.has(arrival.id);
              const displayName = arrivalTitle(arrival);
              return (
                <li key={arrival.id} class="airdrop-batch-row">
                  <label class="airdrop-batch-pick">
                    <input
                      type="checkbox"
                      checked={checked}
                      disabled={busy}
                      onChange={() => toggleSelected(arrival.id)}
                    />
                    <span class="airdrop-text">
                      <strong class="ellipsis">{displayName}</strong>
                      <small>{arrivalMeta(arrival)}</small>
                    </span>
                  </label>
                  <div class="airdrop-row-actions">
                    {(isApkg(arrival) || isDeckText(arrival)) && props.onImportDeck && (
                      <button type="button" class="button ghost small" disabled={busy} onClick={() => void importArrival(arrival)}>
                        {t('deck.importStudy')}
                      </button>
                    )}
                    {!isApkg(arrival) &&
                      (props.streaming ? (
                        <button type="button" class="button ghost small" disabled={busy} onClick={() => void takeMany([arrival], 'queue')}>
                          {t('airdrop.queue')}
                        </button>
                      ) : (
                        <button type="button" class="button ghost small" disabled={busy} onClick={() => void takeMany([arrival], 'study')}>
                          {t('airdrop.study')}
                        </button>
                      ))}
                    <button
                      type="button"
                      class="button ghost small"
                      disabled={busy}
                      aria-label={`${t('common.dismiss')} ${displayName}`}
                      onClick={() => props.onDone(arrival.id)}
                    >
                      ×
                    </button>
                  </div>
                </li>
              );
            })}
          </ul>
          <div class="airdrop-actions">
            {props.streaming ? (
              <>
                <button
                  type="button"
                  class="button primary"
                  disabled={anyBusy || selectedArrivals.length === 0}
                  onClick={() => void takeMany(selectedArrivals, 'queue')}
                >
                  {t('airdrop.queueAll', { count: selectedArrivals.length })}
                </button>
                <button
                  type="button"
                  class="button"
                  disabled={anyBusy || selectedArrivals.length === 0}
                  onClick={() => void takeMany(selectedArrivals, 'interrupt')}
                >
                  {t('airdrop.interrupt')}
                </button>
              </>
            ) : (
              <button
                type="button"
                class="button primary"
                disabled={anyBusy || selectedArrivals.length === 0}
                onClick={() => void takeMany(selectedArrivals, 'study')}
              >
                {t('airdrop.studyAll', { count: selectedArrivals.length })}
              </button>
            )}
            <button
              type="button"
              class="button ghost"
              disabled={anyBusy}
              onClick={() => {
                for (const a of files) props.onDone(a.id);
              }}
            >
              {t('airdrop.dismissAll')}
            </button>
          </div>
        </div>
      ) : (
        files.map((arrival) => {
          const busy = working.has(arrival.id);
          return (
            <div key={arrival.id} class="airdrop-card" role="status">
              <Icon name="airdrop" size={18} />
              <div class="airdrop-text">
                <strong class="ellipsis">{arrivalTitle(arrival)}</strong>
                <small>{arrivalMeta(arrival, true)}</small>
              </div>
              <div class="airdrop-actions">
                {isApkg(arrival) && props.onImportDeck ? (
                  <button type="button" class="button primary" disabled={busy} onClick={() => void importArrival(arrival)}>
                    {t('deck.importStudy')}
                  </button>
                ) : (
                  <>
                    {isDeckText(arrival) && props.onImportDeck && (
                      <button type="button" class="button primary" disabled={busy} onClick={() => void importArrival(arrival)}>
                        {t('deck.importStudy')}
                      </button>
                    )}
                    {props.streaming ? (
                      <>
                        <button type="button" class="button primary" disabled={busy} onClick={() => void takeMany([arrival], 'queue')}>
                          {t('airdrop.queue')}
                        </button>
                        <button type="button" class="button" disabled={busy} onClick={() => void takeMany([arrival], 'interrupt')}>
                          {t('airdrop.interrupt')}
                        </button>
                      </>
                    ) : (
                      <button
                        type="button"
                        class={isDeckText(arrival) && props.onImportDeck ? 'button' : 'button primary'}
                        disabled={busy}
                        onClick={() => void takeMany([arrival], 'study')}
                      >
                        {t('airdrop.study')}
                      </button>
                    )}
                  </>
                )}
                <button type="button" class="button ghost" disabled={busy} onClick={() => props.onDone(arrival.id)}>
                  {t('common.dismiss')}
                </button>
              </div>
            </div>
          );
        })
      )}
      {staged.length > 0 && (
        <p class="airdrop-staged" role="status">
          {t('airdrop.staged', { files: tn('count.file', staged.length) })}
        </p>
      )}
    </aside>
  );
}
