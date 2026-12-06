import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import {
  analyzeCastSightNow,
  getCastSightStatus,
  listCastSnapshots,
  subscribeEvents,
} from '../api';
import { type MessageKey, t, tn, useLocale } from '../i18n';
import type {
  CastSightState,
  CastSnapshot,
  CastStatus,
  SightBeat,
  SightVerdict,
} from '../types';
import { Icon } from './Icons';
import { IconButton, notify } from './ui';

export interface CastStageProps {
  status: CastStatus;
  frameTick: number;
  tutorName: string;
  onStop: () => void | Promise<void>;
  onClose?: () => void | Promise<void>;
  onToggleSight?: (enabled: boolean, intervalSecs?: number) => void;
  onAskAboutScreen: (prompt?: string) => void;
  onBuildDeck: () => void;
}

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
  const { status, frameTick, onStop } = props;
  const [snapshots, setSnapshots] = useState<CastSnapshot[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [selectedBeat, setSelectedBeat] = useState<SightBeat | null>(null);
  const [copied, setCopied] = useState(false);
  const [showQrPin, setShowQrPin] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [sight, setSight] = useState<CastSightState | null>(null);
  const [nowSec, setNowSec] = useState(() => Math.floor(Date.now() / 1000));
  const imgRef = useRef<HTMLImageElement | null>(null);
  const stoppingRef = useRef(false);

  const targetName = status.displayName?.trim() || 'Didactum';
  const shortUrl = status.url ? status.url.replace(/^https?:\/\//, '') : null;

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

  const handleStop = useCallback(async () => {
    if (stoppingRef.current) return;
    stoppingRef.current = true;
    setStopping(true);
    // CRITICAL WebKit cleanup: sever the live MJPEG stream before backend teardown so no
    // multipart HTTP socket lingers.
    if (imgRef.current) {
      imgRef.current.src = '';
    }
    try {
      await onStop();
    } catch {
      stoppingRef.current = false;
      setStopping(false);
    }
  }, [onStop]);

  const handleSelectMoment = (beat: SightBeat) => {
    const matched =
      (beat.snapshotId ? snapshots.find((s) => s.id === beat.snapshotId) : undefined) ??
      snapshots.find((s) => s.seq === beat.seq) ??
      null;
    if (matched) {
      if (selectedId === matched.id) {
        setSelectedId(null);
        setSelectedBeat(null);
      } else {
        setSelectedId(matched.id);
        setSelectedBeat(beat);
      }
    } else {
      setSelectedBeat(beat);
    }
  };

  const handleAskSelectedMoment = (snap: CastSnapshot | null, beat: SightBeat | null) => {
    const seq = beat?.seq ?? snap?.seq ?? 1;
    const observation = beat?.observation ?? t('cast.viewingSnapshot', { seq });
    props.onAskAboutScreen(t('cast.askMomentPrompt', { seq, observation }));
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
  const selectedSnapSrc = selectedSnap ? snapshotUrl(selectedSnap.id) : null;
  const hasLiveFrame = status.frameSeq > 0 || frameTick > 0;
  const showLiveMjpeg = Boolean(!selectedSnap && hasLiveFrame && liveMjpegUrl && !stopping);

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
  const hasScreen = Boolean(hasLiveFrame || selectedSnap);

  const feedback = sight?.currentFeedback ?? null;
  const timeline = sight?.timeline ?? [];
  const recentUtterances = sight?.recentUtterances ?? [];
  const latestUtterance = recentUtterances[recentUtterances.length - 1] ?? null;
  const sightStatus = sight?.status ?? (status.sightEnabled ? 'watching' : 'idle');
  const isAnalyzing = sightStatus === 'analyzing';
  const showCoachCard =
    hasScreen &&
    (status.sightEnabled ||
      feedback !== null ||
      timeline.length > 0 ||
      recentUtterances.length > 0 ||
      Boolean(sight?.error));

  const freshnessAge = sight?.lastAnalyzedAt
    ? formatFreshnessAge(sight.lastAnalyzedAt, nowSec)
    : t('cast.sightJustNow');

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
        return timeline.length > 0
          ? tn('cast.sightArc', timeline.length, { age: freshnessAge })
          : t('cast.sightCaughtUp', { age: freshnessAge });
      case 'analyzing':
        return t('cast.sightViewing');
      case 'paused':
        return t('cast.sightPausedBadge');
      case 'offline_unavailable':
        return t('cast.sightOffline');
      case 'error':
        return t('cast.sightError');
      default:
        return t('cast.teacherWatching');
    }
  })();

  const hasQrOrPin = Boolean(status.qrSvg || status.pin);

  return (
    <section class={`cast-stage ${hasScreen ? 'live' : 'waiting'}`} aria-label={t('cast.receive')}>
      <header class="cast-head">
        <div class="cast-head-left">
          <span class={`cast-pill ${hasScreen ? 'live' : ''}`}>
            <span class="cast-dot" />
            <span class="cast-target-name ellipsis">{targetName}</span>
            {hasScreen && deviceLabel && deviceLabel !== targetName && (
              <span class="cast-device-sep ellipsis">· {deviceLabel}</span>
            )}
          </span>
        </div>
        <div class="cast-head-right">
          <button
            type="button"
            class="button small cast-stop-btn"
            data-action="stop-casting"
            disabled={stopping}
            onClick={() => void handleStop()}
          >
            <Icon name="stop" size={12} />
            <span>{stopping ? t('cast.stopping') : t('cast.stopCasting')}</span>
          </button>
          <IconButton
            icon="close"
            label={t('cast.closeStage')}
            disabled={stopping}
            onClick={() => void handleStop()}
          />
        </div>
      </header>

      <div class={`cast-viewport ${hasScreen ? 'live' : 'waiting'}`}>
        {selectedSnap && selectedSnapSrc ? (
          <div class="cast-frame-wrap">
            <img
              key={selectedSnap.id}
              class="cast-frame-img"
              src={selectedSnapSrc}
              alt={deviceLabel ?? targetName}
            />
            <div class="cast-overlay-bar">
              <span>{t('cast.viewingSnapshot', { seq: selectedSnap.seq })}</span>
              <div class="cast-overlay-actions">
                <button
                  type="button"
                  class="button small primary"
                  onClick={() => handleAskSelectedMoment(selectedSnap, selectedBeat)}
                >
                  <Icon name="spark" size={12} />
                  <span>{t('cast.askMoment', { tutor: props.tutorName })}</span>
                </button>
                <button
                  type="button"
                  class="button small"
                  onClick={() => {
                    setSelectedId(null);
                    setSelectedBeat(null);
                  }}
                >
                  {t('cast.backToLive')}
                </button>
              </div>
            </div>
          </div>
        ) : hasLiveFrame && liveMjpegUrl ? (
          <div class="cast-frame-wrap">
            <img
              key="live-mjpeg"
              ref={imgRef}
              class="cast-frame-img"
              src={showLiveMjpeg ? liveMjpegUrl : ''}
              alt={deviceLabel ?? targetName}
            />
          </div>
        ) : (
          <div class="cast-pair-card">
            <span class="cast-ready-label">{t('cast.readyAs')}</span>
            <div class="cast-target-badge">
              <Icon name="cast" size={18} />
              <h2>{targetName}</h2>
            </div>

            <div class="cast-doors">
              <div class="cast-door">
                <strong class="cast-door-title">{t('cast.appleLabel')}</strong>
                <p class="cast-door-body">{t('cast.appleHint', { name: targetName })}</p>
              </div>

              <div class="cast-door">
                <strong class="cast-door-title">{t('cast.chromebookLabel')}</strong>
                <p class="cast-door-body">{t('cast.chromebookHint')}</p>
                {status.url && shortUrl && (
                  <button
                    type="button"
                    class="cast-url-button"
                    title={status.url}
                    onClick={() => void handleCopyUrl()}
                  >
                    <code dir="ltr" class="ellipsis">
                      {shortUrl}
                    </code>
                    <span class="cast-url-copy-label">
                      <Icon name={copied ? 'check' : 'copy'} size={13} />
                      <span>{t('cast.copyUrl')}</span>
                    </span>
                  </button>
                )}
                {hasQrOrPin && (
                  <div class="cast-qr-collapse">
                    <button
                      type="button"
                      class="cast-qr-toggle"
                      aria-expanded={showQrPin}
                      onClick={() => setShowQrPin((open) => !open)}
                    >
                      <span>{showQrPin ? t('cast.hideQr') : t('cast.showQr')}</span>
                      <Icon name={showQrPin ? 'down' : 'chevron'} size={13} />
                    </button>
                    {showQrPin && (
                      <div class="cast-qr-drawer">
                        {status.qrSvg && (
                          <div
                            class="cast-qr-large"
                            // Safe: deterministic inline SVG generated locally by src-tauri/src/cast.rs.
                            dangerouslySetInnerHTML={{ __html: status.qrSvg }}
                          />
                        )}
                        {status.pin && (
                          <div class="cast-pin-box">
                            <span>{t('cast.pin')}</span>
                            <strong dir="ltr">{status.pin}</strong>
                          </div>
                        )}
                      </div>
                    )}
                  </div>
                )}
              </div>
            </div>
          </div>
        )}
      </div>

      {showCoachCard && (
        <section
          class={`cast-sight-card ${isAnalyzing ? 'analyzing' : ''}`}
          aria-label={t('cast.sightCoach')}
        >
          <div class="cast-sight-head">
            <span class={`cast-sight-badge ${statusBadgeClass}`}>
              <span class="cast-sight-dot" />
              <span>{statusBadgeText}</span>
            </span>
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
                  <Icon name="spark" size={13} />
                  <span>{t('cast.askTutor', { tutor: props.tutorName })}</span>
                </button>
                <button type="button" class="button small" onClick={props.onBuildDeck}>
                  <Icon name="lesson" size={13} />
                  <span>{t('cast.buildDeckShort')}</span>
                </button>
              </div>
            </div>
          )}

          {!feedback && sight?.error && (
            <p class="cast-sight-error" dir="auto">
              {sight.error}
            </p>
          )}

          {latestUtterance && (
            <div class="cast-voice-strip" role="status" aria-live="polite">
              <Icon name="mic" size={12} />
              <strong>{t('cast.voiceHeard')}:</strong>
              <span class="ellipsis" dir="auto">
                “{latestUtterance.text}”
              </span>
            </div>
          )}

          {timeline.length > 0 && (
            <div class="cast-moment-wrap">
              <span class="cast-moment-label">
                {t('cast.momentTimeline', { count: timeline.length })}
              </span>
              <div class="cast-moment-chips" role="list">
                {[...timeline].reverse().map((beat) => {
                  const snapMatch =
                    (beat.snapshotId
                      ? snapshots.find((s) => s.id === beat.snapshotId)
                      : undefined) ?? snapshots.find((s) => s.seq === beat.seq);
                  const active = Boolean(
                    (snapMatch && selectedId === snapMatch.id) ||
                      (!snapMatch && selectedBeat?.seq === beat.seq),
                  );
                  return (
                    <button
                      key={`${beat.seq}-${beat.capturedAt}`}
                      type="button"
                      role="listitem"
                      class={`cast-moment-chip ${active ? 'active' : ''}`}
                      onClick={() => handleSelectMoment(beat)}
                      title={beat.observation}
                    >
                      <span class={`cast-moment-dot ${beat.verdict}`} />
                      <span class="cast-sight-timeline-seq">#{beat.seq}</span>
                      <span class="cast-moment-text" dir="auto">
                        {beat.observation}
                      </span>
                    </button>
                  );
                })}
              </div>
              {selectedBeat && !selectedSnap && (
                <div class="cast-moment-actions">
                  <button
                    type="button"
                    class="button small primary"
                    onClick={() => handleAskSelectedMoment(null, selectedBeat)}
                  >
                    <Icon name="spark" size={12} />
                    <span>{t('cast.askMoment', { tutor: props.tutorName })}</span>
                  </button>
                </div>
              )}
            </div>
          )}
        </section>
      )}
    </section>
  );
}
