// Files that land by AirDrop (or "Open with Didactum") while the app is open. The queue outlives
// any one lesson: a file that arrives mid-answer waits here, or is staged to follow the answer.

import { useEffect, useRef, useState } from 'preact/hooks';
import { errorText } from '../api';
import { t, tn } from '../i18n';
import type { AirDropArrival, AttachmentRecord } from '../types';
import { Icon } from './Icons';
import { notify } from './ui';

const KIND_LABEL = { image: 'airdrop.photo', pdf: 'airdrop.pdf', docx: 'airdrop.docx' } as const;
const kindLabel = (kind: string) => t(KIND_LABEL[kind as keyof typeof KIND_LABEL] ?? 'airdrop.file');

const sizeLabel = (bytes: number): string =>
  bytes >= 1024 * 1024 ? `${(bytes / (1024 * 1024)).toFixed(1)} MB` : `${Math.max(1, Math.round(bytes / 1024))} KB`;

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
  /** The arrival was taken or dismissed. */
  onDone: (id: string) => void;
}

type Action = 'study' | 'queue' | 'interrupt';

export function AirDropToast(props: AirDropToastProps) {
  const [staged, setStaged] = useState<AttachmentRecord[]>([]);
  const [working, setWorking] = useState<Set<string>>(new Set());
  const live = useRef(props);
  live.current = props;

  // Staged files follow the lesson the moment it ends (or is interrupted).
  useEffect(() => {
    if (props.streaming || staged.length === 0) return;
    setStaged([]);
    live.current.study(staged);
  }, [props.streaming, staged]);

  const take = async (arrival: AirDropArrival, action: Action) => {
    setWorking((all) => new Set(all).add(arrival.id));
    try {
      const record = await live.current.ingest(arrival);
      live.current.onDone(arrival.id);
      if (action === 'study' && !live.current.streaming) {
        live.current.study([record]);
      } else {
        setStaged((all) => [...all, record]);
        if (action === 'interrupt') await live.current.stop();
      }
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

  return (
    <aside class="airdrop-queue" aria-label={t('airdrop.label')}>
      {props.arrivals.map((arrival) => {
        const busy = working.has(arrival.id);
        return (
          <div key={arrival.id} class="airdrop-card" role="status">
            <Icon name="airdrop" size={18} />
            <div class="airdrop-text">
              <strong class="ellipsis">{arrival.filename}</strong>
              <small>
                {kindLabel(arrival.kind)} · {sizeLabel(arrival.sizeBytes)}
                {arrival.viaAirdrop ? ' · AirDrop' : ''}
              </small>
            </div>
            <div class="airdrop-actions">
              {props.streaming ? (
                <>
                  <button type="button" class="button primary" disabled={busy} onClick={() => void take(arrival, 'queue')}>
                    {t('airdrop.queue')}
                  </button>
                  <button type="button" class="button" disabled={busy} onClick={() => void take(arrival, 'interrupt')}>
                    {t('airdrop.interrupt')}
                  </button>
                </>
              ) : (
                <button type="button" class="button primary" disabled={busy} onClick={() => void take(arrival, 'study')}>
                  {t('airdrop.study')}
                </button>
              )}
              <button type="button" class="button ghost" disabled={busy} onClick={() => props.onDone(arrival.id)}>
                {t('common.dismiss')}
              </button>
            </div>
          </div>
        );
      })}
      {staged.length > 0 && (
        <p class="airdrop-staged" role="status">
          {t('airdrop.staged', { files: tn('count.file', staged.length) })}
        </p>
      )}
      <p class="airdrop-tip">{t('airdrop.tip')}</p>
    </aside>
  );
}
