import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import {
  captureCastNow,
  clearCastSnapshots,
  errorText,
  getCastLatestFrame,
  getCastSnapshot,
  listCastSnapshots,
} from '../api';
import { t, useLocale } from '../i18n';
import type { CastFramePayload, CastSnapshot, CastStatus } from '../types';
import { Icon } from './Icons';
import { IconButton, notify } from './ui';

export interface CastStageProps {
  status: CastStatus;
  frameTick: number;
  tutorName: string;
  onClose: () => void;
  onStop: () => void;
  onToggleSight: (enabled: boolean, intervalSecs?: number) => void;
  onAskAboutScreen: () => void;
  onBuildDeck: () => void;
}

const INTERVAL_OPTIONS = [10, 15, 30] as const;

export function CastStage(props: CastStageProps) {
  useLocale();
  const { status, frameTick } = props;
  const [liveFrame, setLiveFrame] = useState<CastFramePayload | null>(null);
  const [snapshots, setSnapshots] = useState<CastSnapshot[]>([]);
  const [thumbs, setThumbs] = useState<Record<string, string>>({});
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [capturing, setCapturing] = useState(false);
  const [copied, setCopied] = useState(false);
  const fetchedIds = useRef(new Set<string>());

  const refreshLive = useCallback(() => {
    getCastLatestFrame().then(
      (frame) => {
        if (frame) setLiveFrame(frame);
      },
      () => {},
    );
  }, []);

  const refreshSnapshots = useCallback(() => {
    listCastSnapshots().then(
      (list) => {
        setSnapshots(list);
        for (const snap of list) {
          if (fetchedIds.current.has(snap.id)) continue;
          fetchedIds.current.add(snap.id);
          getCastSnapshot(snap.id).then(
            ({ snapshot, dataBase64 }) => {
              const uri = `data:${snapshot.mimeType};base64,${dataBase64}`;
              setThumbs((prev) => ({ ...prev, [snapshot.id]: uri }));
            },
            () => {
              fetchedIds.current.delete(snap.id);
            },
          );
        }
      },
      () => {},
    );
  }, []);

  useEffect(() => {
    refreshLive();
    refreshSnapshots();
  }, [frameTick, status.snapshotCount, refreshLive, refreshSnapshots]);

  const handleCapture = async () => {
    if (capturing) return;
    setCapturing(true);
    try {
      await captureCastNow();
      refreshSnapshots();
      notify(t('cast.captured'));
    } catch (error) {
      notify(errorText(error), 'bad');
    } finally {
      setCapturing(false);
    }
  };

  const handleClear = async () => {
    try {
      await clearCastSnapshots();
      setSnapshots([]);
      setThumbs({});
      fetchedIds.current.clear();
      setSelectedId(null);
    } catch (error) {
      notify(errorText(error), 'bad');
    }
  };

  const handleCopyUrl = async () => {
    if (!status.url) return;
    try {
      await navigator.clipboard.writeText(status.url);
      setCopied(true);
      notify(t('cast.urlCopied'));
      setTimeout(() => setCopied(false), 1800);
    } catch {
      notify(t('stage.copyFailed'), 'bad');
    }
  };

  const selectedSnap = selectedId ? snapshots.find((s) => s.id === selectedId) ?? null : null;
  const activeSrc = selectedSnap
    ? thumbs[selectedSnap.id] ?? null
    : liveFrame
      ? `data:${liveFrame.mimeType};base64,${liveFrame.dataBase64}`
      : null;

  const deviceLabel = status.connectedDevice ?? liveFrame?.deviceName ?? null;
  const sightLabel = status.sightEnabled
    ? t('cast.watchingEvery', { seconds: status.captureIntervalSecs })
    : t('cast.sightPaused');

  return (
    <section class="cast-stage" aria-label={t('cast.receive')}>
      <header class="cast-head">
        <div class="cast-head-left">
          <span class={`cast-pill ${deviceLabel ? 'live' : ''}`}>
            <span class="cast-dot" />
            <span class="ellipsis">{deviceLabel ?? t('cast.waiting')}</span>
          </span>
          <button
            type="button"
            class={`cast-sight-pill ${status.sightEnabled ? 'on' : ''}`}
            aria-pressed={status.sightEnabled}
            onClick={() => props.onToggleSight(!status.sightEnabled)}
          >
            <Icon name="spark" size={13} />
            <span>{sightLabel}</span>
          </button>
          <div class="segmented cast-intervals" role="group" aria-label={t('cast.intervalLabel')}>
            {INTERVAL_OPTIONS.map((sec) => (
              <button
                key={sec}
                type="button"
                aria-pressed={status.captureIntervalSecs === sec}
                onClick={() => props.onToggleSight(status.sightEnabled, sec)}
              >
                {sec}s
              </button>
            ))}
          </div>
        </div>
        <div class="cast-head-right">
          <button
            type="button"
            class="button small"
            disabled={!liveFrame || capturing}
            onClick={() => void handleCapture()}
          >
            {t('cast.captureNow')}
          </button>
          <button type="button" class="button small ghost" onClick={props.onStop}>
            {t('cast.stop')}
          </button>
          <IconButton icon="close" label={t('cast.closeStage')} onClick={props.onClose} />
        </div>
      </header>

      <div class="cast-viewport">
        {activeSrc ? (
          <div class="cast-frame-wrap">
            <img class="cast-frame-img" src={activeSrc} alt={deviceLabel ?? t('cast.receive')} />
            {selectedSnap && (
              <div class="cast-overlay-bar">
                <span>{t('cast.viewingSnapshot', { seq: selectedSnap.seq })}</span>
                <button type="button" class="button small" onClick={() => setSelectedId(null)}>
                  {t('cast.backToLive')}
                </button>
              </div>
            )}
          </div>
        ) : (
          <div class="cast-pair-card">
            {status.qrSvg && (
              <div
                class="cast-qr-large"
                // Safe: deterministic inline SVG generated locally by src-tauri/src/cast.rs.
                dangerouslySetInnerHTML={{ __html: status.qrSvg }}
              />
            )}
            <h2>{t('cast.waiting')}</h2>
            <p class="cast-pair-hint">{t('cast.scanHint')}</p>
            {status.pin && (
              <div class="cast-pin-box">
                <span>{t('cast.pin')}</span>
                <strong dir="ltr">{status.pin}</strong>
              </div>
            )}
            {status.url && (
              <div class="cast-url-row">
                <code dir="ltr" class="ellipsis">
                  {status.url}
                </code>
                <button type="button" class="button small" onClick={() => void handleCopyUrl()}>
                  <Icon name={copied ? 'check' : 'copy'} size={13} />
                  <span>{t('cast.copyUrl')}</span>
                </button>
              </div>
            )}
            <span class="cast-proto-pill">{t('cast.protocols')}</span>
          </div>
        )}
      </div>

      <div class="cast-actions">
        <button
          type="button"
          class="button primary"
          disabled={!activeSrc && snapshots.length === 0}
          onClick={props.onAskAboutScreen}
        >
          <Icon name="spark" size={14} />
          <span>{t('cast.askScreen', { tutor: props.tutorName })}</span>
        </button>
        <button
          type="button"
          class="button"
          disabled={!activeSrc && snapshots.length === 0}
          onClick={props.onBuildDeck}
        >
          <Icon name="lesson" size={14} />
          <span>{t('cast.buildDeck')}</span>
        </button>
      </div>

      <footer class="cast-strip-wrap">
        <div class="cast-strip-head">
          <span>{t('cast.snapshots', { count: snapshots.length })}</span>
          {snapshots.length > 0 && (
            <button type="button" class="button small ghost" onClick={() => void handleClear()}>
              <Icon name="trash" size={12} />
              <span>{t('cast.clearSnapshots')}</span>
            </button>
          )}
        </div>
        {snapshots.length > 0 && (
          <div class="cast-strip" role="list">
            {snapshots.map((snap) => (
              <button
                key={snap.id}
                type="button"
                role="listitem"
                class={`cast-thumb ${selectedId === snap.id ? 'selected' : ''}`}
                onClick={() => setSelectedId((cur) => (cur === snap.id ? null : snap.id))}
                title={`#${snap.seq} · ${snap.deviceName}`}
              >
                {thumbs[snap.id] ? (
                  <img src={thumbs[snap.id]} alt={`#${snap.seq}`} />
                ) : (
                  <span class="cast-thumb-loading">#{snap.seq}</span>
                )}
                <span class="cast-thumb-badge">#{snap.seq}</span>
              </button>
            ))}
          </div>
        )}
      </footer>
    </section>
  );
}
