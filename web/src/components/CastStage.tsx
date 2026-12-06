import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import {
  analyzeCastSightNow,
  captureCastNow,
  clearCastSnapshots,
  dismissCastSight,
  errorText,
  getCastSightStatus,
  listCastSnapshots,
  setCastSightPaused,
  subscribeEvents,
} from '../api';
import { type MessageKey, t, useLocale } from '../i18n';
import type {
  CastSightState,
  CastSnapshot,
  CastStatus,
  SightVerdict,
} from '../types';
import { Icon } from './Icons';
import { IconButton, notify } from './ui';

export interface CastStageProps {
  status: CastStatus;
  frameTick: number;
  tutorName: string;
  onClose: () => void;
  onStop: () => void;
  onToggleSight: (enabled: boolean, intervalSecs?: number) => void;
  onAskAboutScreen: (prompt?: string) => void;
  onBuildDeck: () => void;
}

const INTERVAL_OPTIONS = [10, 15, 30] as const;

function formatFreshnessAge(analyzedAtSec: number, nowSec: number): string {
  const diff = Math.max(0, nowSec - analyzedAtSec);
  if (diff < 3) return t('cast.sightJustNow');
  if (diff < 60) return `${diff}s`;
  const mins = Math.floor(diff / 60);
  return `${mins}m`;
}

function verdictLabel(verdict: SightVerdict): string {
  return t(`cast.sightVerdict.${verdict}` as MessageKey);
}

export function CastStage(props: CastStageProps) {
  useLocale();
  const { status, frameTick } = props;
  const [snapshots, setSnapshots] = useState<CastSnapshot[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [capturing, setCapturing] = useState(false);
  const [copied, setCopied] = useState(false);
  const [sight, setSight] = useState<CastSightState | null>(null);
  const [nowSec, setNowSec] = useState(() => Math.floor(Date.now() / 1000));
  const imgRef = useRef<HTMLImageElement | null>(null);

  const loopbackBaseUrl = status.loopbackBaseUrl;
  const streamToken = status.streamToken;
  const liveMjpegUrl =
    loopbackBaseUrl && streamToken
      ? `${loopbackBaseUrl}/loopback/${encodeURIComponent(streamToken)}/stream.mjpeg`
      : null;

  const snapshotUrl = useCallback(
    (id: string): string | null =>
      loopbackBaseUrl && streamToken
        ? `${loopbackBaseUrl}/loopback/${encodeURIComponent(streamToken)}/snap/${encodeURIComponent(id)}`
        : null,
    [loopbackBaseUrl, streamToken],
  );

  const refreshSnapshots = useCallback(() => {
    listCastSnapshots().then(
      (list) => {
        setSnapshots(list);
      },
      () => {},
    );
  }, []);

  useEffect(() => {
    refreshSnapshots();
  }, [status.snapshotCount, status.frameSeq, refreshSnapshots]);

  // Self-subscribe to live Proactive Teacher Sight updates + initial load.
  useEffect(() => {
    let active = true;
    getCastSightStatus().then(
      (st) => {
        if (active) setSight(st);
      },
      () => {},
    );
    const unsub = subscribeEvents({
      castSightUpdate: (next) => {
        if (active) setSight(next);
      },
      reconnected: () => {
        getCastSightStatus().then(
          (st) => {
            if (active) setSight(st);
          },
          () => {},
        );
      },
    });
    return () => {
      active = false;
      unsub();
    };
  }, []);

  // When the learner returns to Didactum from another device, sync immediately and catch up
  // any lagging frame right away.
  useEffect(() => {
    const syncOnReturn = () => {
      if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
      setNowSec(Math.floor(Date.now() / 1000));
      getCastSightStatus().then(
        (st) => {
          setSight(st);
          if (
            st.enabled &&
            st.status !== 'paused' &&
            st.status !== 'analyzing' &&
            st.lagFrames > 0
          ) {
            void analyzeCastSightNow().then(setSight, () => {});
          }
        },
        () => {},
      );
    };
    window.addEventListener('focus', syncOnReturn);
    document.addEventListener('visibilitychange', syncOnReturn);
    return () => {
      window.removeEventListener('focus', syncOnReturn);
      document.removeEventListener('visibilitychange', syncOnReturn);
    };
  }, []);

  // Lightweight 1s freshness ticker while a proactive note timestamp is displayed.
  useEffect(() => {
    if (!sight?.lastAnalyzedAt) return;
    setNowSec(Math.floor(Date.now() / 1000));
    const timer = window.setInterval(() => {
      setNowSec(Math.floor(Date.now() / 1000));
    }, 1000);
    return () => window.clearInterval(timer);
  }, [sight?.lastAnalyzedAt]);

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

  const handleTogglePause = async () => {
    const nextPaused = sight?.status !== 'paused';
    try {
      setSight(await setCastSightPaused(nextPaused));
    } catch (error) {
      notify(errorText(error), 'bad');
    }
  };

  const handleAnalyzeNow = async () => {
    try {
      setSight(await analyzeCastSightNow());
    } catch (error) {
      notify(errorText(error), 'bad');
    }
  };

  const handleDismissFeedback = async () => {
    try {
      setSight(await dismissCastSight());
    } catch (error) {
      notify(errorText(error), 'bad');
    }
  };

  const selectedSnap = selectedId ? snapshots.find((s) => s.id === selectedId) ?? null : null;
  const selectedSnapSrc = selectedSnap ? snapshotUrl(selectedSnap.id) : null;
  const hasLiveFrame = status.frameSeq > 0 || frameTick > 0;
  const showLiveMjpeg = Boolean(!selectedSnap && hasLiveFrame && liveMjpegUrl);

  // CRITICAL WebKit cleanup: explicitly clear `img.src = ''` on unmount or when switching
  // away from the live MJPEG stream so WebKit immediately closes the multipart HTTP socket
  // instead of pinning one of its 6 per-origin connections.
  useEffect(() => {
    const img = imgRef.current;
    if (!showLiveMjpeg || !liveMjpegUrl) {
      if (img) {
        img.src = '';
      }
      return;
    }
    if (img && img.getAttribute('src') !== liveMjpegUrl) {
      img.src = liveMjpegUrl;
    }
    return () => {
      if (img) {
        img.src = '';
      }
    };
  }, [showLiveMjpeg, liveMjpegUrl]);

  const deviceLabel = status.connectedDevice ?? snapshots[snapshots.length - 1]?.deviceName ?? null;
  const sightLabel = status.sightEnabled
    ? t('cast.watchingEvery', { seconds: status.captureIntervalSecs })
    : t('cast.sightPaused');

  const feedback = sight?.currentFeedback ?? null;
  const timeline = sight?.timeline ?? [];
  const sightStatus = sight?.status ?? (status.sightEnabled ? 'watching' : 'idle');
  const isPaused = sightStatus === 'paused';
  const isAnalyzing = sightStatus === 'analyzing';
  const showCoachCard =
    status.sightEnabled || feedback !== null || timeline.length > 0 || Boolean(sight?.error);

  const statusBadgeClass =
    sightStatus === 'caught_up'
      ? 'caught-up'
      : isAnalyzing
        ? 'analyzing'
        : sightStatus === 'offline_unavailable' || sightStatus === 'error'
          ? 'warn'
          : '';

  const statusBadgeText = (() => {
    switch (sightStatus) {
      case 'caught_up':
        return t('cast.sightCaughtUp', {
          age: sight?.lastAnalyzedAt
            ? formatFreshnessAge(sight.lastAnalyzedAt, nowSec)
            : t('cast.sightJustNow'),
        });
      case 'analyzing':
        return t('cast.sightViewing');
      case 'paused':
        return t('cast.sightPausedBadge');
      case 'offline_unavailable':
        return t('cast.sightOffline');
      case 'error':
        return t('cast.sightError');
      default:
        return t('cast.sightWatching');
    }
  })();

  const hasScreen = Boolean(hasLiveFrame || snapshots.length > 0);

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
            disabled={!hasLiveFrame || capturing}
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
        {selectedSnap && selectedSnapSrc ? (
          <div class="cast-frame-wrap">
            <img
              key={selectedSnap.id}
              class="cast-frame-img"
              src={selectedSnapSrc}
              alt={deviceLabel ?? t('cast.receive')}
            />
            <div class="cast-overlay-bar">
              <span>{t('cast.viewingSnapshot', { seq: selectedSnap.seq })}</span>
              <button type="button" class="button small" onClick={() => setSelectedId(null)}>
                {t('cast.backToLive')}
              </button>
            </div>
          </div>
        ) : showLiveMjpeg && liveMjpegUrl ? (
          <div class="cast-frame-wrap">
            <img
              key="live-mjpeg"
              ref={imgRef}
              class="cast-frame-img"
              src={liveMjpegUrl}
              alt={deviceLabel ?? t('cast.receive')}
            />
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

      {showCoachCard && (
        <section
          class={`cast-sight-card ${isAnalyzing ? 'analyzing' : ''}`}
          aria-label={t('cast.sightCoach')}
        >
          <div class="cast-sight-head">
            <div class="cast-sight-status-group">
              <span class={`cast-sight-badge ${statusBadgeClass}`}>
                <span class="cast-sight-dot" />
                <span>{statusBadgeText}</span>
              </span>
            </div>
            <div class="cast-sight-controls">
              <button
                type="button"
                class="button small ghost"
                onClick={() => void handleTogglePause()}
              >
                {isPaused ? t('cast.sightResume') : t('cast.sightPause')}
              </button>
              <IconButton
                icon="reload"
                label={t('cast.sightAnalyzeNow')}
                disabled={!hasScreen || isAnalyzing}
                onClick={() => void handleAnalyzeNow()}
              />
              {feedback && (
                <IconButton
                  icon="close"
                  label={t('cast.sightDismiss')}
                  onClick={() => void handleDismissFeedback()}
                />
              )}
            </div>
          </div>

          {feedback && (
            <div class="cast-sight-body">
              <div class="cast-sight-meta">
                <span class={`cast-sight-verdict ${feedback.verdict}`}>
                  {verdictLabel(feedback.verdict)}
                </span>
                {feedback.topic && <span class="cast-sight-topic">{feedback.topic}</span>}
              </div>
              <h3 class="cast-sight-headline" dir="auto">
                {feedback.headline}
              </h3>
              <p class="cast-sight-feedback" dir="auto">
                {feedback.feedback}
              </p>
              <div class="cast-sight-chips">
                <button
                  type="button"
                  class="button small primary"
                  onClick={() =>
                    props.onAskAboutScreen(feedback.suggestedPrompt ?? t('cast.askPrompt'))
                  }
                >
                  <Icon name="chat" size={13} />
                  <span>{t('cast.sightDiscuss')}</span>
                </button>
                <button
                  type="button"
                  class="button small"
                  onClick={() => props.onAskAboutScreen(t('cast.sightExplainPrompt'))}
                >
                  <Icon name="spark" size={13} />
                  <span>{t('cast.sightExplainStep')}</span>
                </button>
                <button
                  type="button"
                  class="button small"
                  onClick={() => props.onAskAboutScreen(t('cast.sightQuizPrompt'))}
                >
                  <Icon name="quiz" size={13} />
                  <span>{t('cast.sightQuizMe')}</span>
                </button>
              </div>
            </div>
          )}

          {!feedback && sight?.error && (
            <p class="cast-sight-error" dir="auto">
              {sight.error}
            </p>
          )}

          {timeline.length > 0 && (
            <details class="cast-sight-timeline">
              <summary>{t('cast.sightTimeline', { count: timeline.length })}</summary>
              <ol class="cast-sight-timeline-list">
                {[...timeline].reverse().map((beat) => (
                  <li key={`${beat.seq}-${beat.capturedAt}`} class="cast-sight-timeline-item">
                    <span class="cast-sight-timeline-seq">#{beat.seq}</span>
                    <span dir="auto">{beat.observation}</span>
                  </li>
                ))}
              </ol>
            </details>
          )}
        </section>
      )}

      <div class="cast-actions">
        <button
          type="button"
          class="button primary"
          disabled={!hasScreen}
          onClick={() => props.onAskAboutScreen()}
        >
          <Icon name="spark" size={14} />
          <span>{t('cast.askScreen', { tutor: props.tutorName })}</span>
        </button>
        <button
          type="button"
          class="button"
          disabled={!hasScreen}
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
            {snapshots.map((snap) => {
              const thumbSrc = snapshotUrl(snap.id);
              return (
                <button
                  key={snap.id}
                  type="button"
                  role="listitem"
                  class={`cast-thumb ${selectedId === snap.id ? 'selected' : ''}`}
                  onClick={() => setSelectedId((cur) => (cur === snap.id ? null : snap.id))}
                  title={`#${snap.seq} · ${snap.deviceName}`}
                >
                  {thumbSrc ? (
                    <img src={thumbSrc} alt={`#${snap.seq}`} loading="lazy" />
                  ) : (
                    <span class="cast-thumb-loading">#{snap.seq}</span>
                  )}
                  <span class="cast-thumb-badge">#{snap.seq}</span>
                </button>
              );
            })}
          </div>
        )}
      </footer>
    </section>
  );
}
