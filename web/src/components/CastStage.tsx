import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import {
  analyzeCastSightNow,
  captureCastNow,
  clearCastSnapshots,
  dismissCastSight,
  errorText,
  getCastSightStatus,
  listCastSnapshots,
  recordCastTranscript,
  resetCastTrustedDevices,
  setCastSightPaused,
  subscribeEvents,
} from '../api';
import { useVoiceInput } from '../hooks/useVoiceInput';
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

function firstSentence(text: string): string {
  const trimmed = text.trim();
  const match = trimmed.match(/^[^.!?\n]+[.!?]/);
  return match ? match[0].trim() : trimmed;
}

export function CastStage(props: CastStageProps) {
  const locale = useLocale();
  const { status, frameTick } = props;
  const [snapshots, setSnapshots] = useState<CastSnapshot[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [selectedBeat, setSelectedBeat] = useState<SightBeat | null>(null);
  const [capturing, setCapturing] = useState(false);
  const [copied, setCopied] = useState(false);
  const [sight, setSight] = useState<CastSightState | null>(null);
  const [coachVoiceOn, setCoachVoiceOn] = useState(false);
  const [nowSec, setNowSec] = useState(() => Math.floor(Date.now() / 1000));
  const imgRef = useRef<HTMLImageElement | null>(null);
  const lastSpokenKeyRef = useRef<string | null>(null);

  const voice = useVoiceInput({
    lang: locale,
    onTranscript: (text, isFinal, startedAtMs, endedAtMs) => {
      void recordCastTranscript({
        text,
        source: 'local_mic',
        isFinal,
        startedAtMs,
        endedAtMs,
      }).catch(() => {});
    },
    onError: () => {
      notify(t('chat.micUnavailable'), 'bad');
    },
  });

  const speechSynthAvailable =
    typeof window !== 'undefined' &&
    typeof window.speechSynthesis !== 'undefined' &&
    typeof window.SpeechSynthesisUtterance === 'function';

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

  // Calm on-device Coach Voice (OFF by default, zero cloud, non-intrusive):
  // speaks a concise 1-sentence coaching nudge when Sight spots a misconception, nudge, or milestone.
  useEffect(() => {
    if (!coachVoiceOn || !speechSynthAvailable) {
      if (speechSynthAvailable) {
        try {
          window.speechSynthesis.cancel();
        } catch {
          // Ignore WebKit speechSynthesis errors.
        }
      }
      return;
    }
    const fb = sight?.currentFeedback;
    if (!fb) return;
    const key = `${fb.seq}:${fb.analyzedAt}`;
    if (lastSpokenKeyRef.current === key) return;
    lastSpokenKeyRef.current = key;
    if (fb.verdict !== 'misconception' && fb.verdict !== 'nudge' && fb.verdict !== 'milestone') {
      return;
    }
    try {
      window.speechSynthesis.cancel();
      const line = `${fb.headline}. ${firstSentence(fb.feedback)}`;
      const utt = new window.SpeechSynthesisUtterance(line);
      utt.lang = locale;
      utt.rate = 1.0;
      window.speechSynthesis.speak(utt);
    } catch {
      // Never crash if speech synthesis is unavailable.
    }
  }, [coachVoiceOn, speechSynthAvailable, sight?.currentFeedback, locale]);

  useEffect(() => {
    return () => {
      if (speechSynthAvailable) {
        try {
          window.speechSynthesis.cancel();
        } catch {
          // Ignore cleanup errors.
        }
      }
    };
  }, [speechSynthAvailable]);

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
      setSelectedBeat(null);
    } catch (error) {
      notify(errorText(error), 'bad');
    }
  };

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

  const handleResetPairedDevices = async () => {
    try {
      await resetCastTrustedDevices();
      notify(t('cast.pairedReset'));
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
  const recentUtterances = sight?.recentUtterances ?? [];
  const latestUtterance = recentUtterances[recentUtterances.length - 1] ?? null;
  const sightStatus = sight?.status ?? (status.sightEnabled ? 'watching' : 'idle');
  const isPaused = sightStatus === 'paused';
  const isAnalyzing = sightStatus === 'analyzing';
  const showCoachCard =
    status.sightEnabled ||
    feedback !== null ||
    timeline.length > 0 ||
    recentUtterances.length > 0 ||
    Boolean(sight?.error);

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
          {(status.trustedDeviceCount ?? 0) > 0 && (
            <button
              type="button"
              class="button small ghost"
              onClick={() => void handleResetPairedDevices()}
              title={t('cast.resetPaired')}
            >
              {t('cast.resetPaired')} ({status.trustedDeviceCount})
            </button>
          )}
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
                class={`button small ghost ${voice.listening ? 'mic-active' : ''}`}
                aria-pressed={voice.listening}
                disabled={!voice.supported}
                title={voice.supported ? t('cast.thinkAloudTitle') : t('chat.micUnavailable')}
                onClick={voice.toggle}
              >
                <Icon name="mic" size={13} />
                <span>{voice.listening ? t('cast.thinkAloudOn') : t('cast.thinkAloud')}</span>
              </button>
              {speechSynthAvailable && (
                <button
                  type="button"
                  class={`button small ghost ${coachVoiceOn ? 'voice-active' : ''}`}
                  aria-pressed={coachVoiceOn}
                  title={t('cast.coachVoiceTitle')}
                  onClick={() => {
                    setCoachVoiceOn((on) => {
                      const next = !on;
                      if (next && feedback) {
                        lastSpokenKeyRef.current = `${feedback.seq}:${feedback.analyzedAt}`;
                      }
                      return next;
                    });
                  }}
                >
                  <Icon name="volume" size={13} />
                  <span>{coachVoiceOn ? t('cast.coachVoiceOn') : t('cast.coachVoice')}</span>
                </button>
              )}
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

          {(voice.interim || latestUtterance) && (
            <div class="cast-voice-strip" role="status" aria-live="polite">
              <Icon name="mic" size={12} />
              <strong>{t('cast.voiceHeard')}:</strong>
              <span class="ellipsis" dir="auto">
                “{voice.interim || latestUtterance?.text}”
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
                  onClick={() => {
                    setSelectedBeat(null);
                    setSelectedId((cur) => (cur === snap.id ? null : snap.id));
                  }}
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
