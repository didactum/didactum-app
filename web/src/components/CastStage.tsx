import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import {
  analyzeCastSightNow,
  call,
  discoverCastPeers,
  errorText,
  getCastSightStatus,
  listCastSnapshots,
  setCastSightPaused,
  subscribeEvents,
} from '../api';
import { type MessageKey, t, tn, useLocale } from '../i18n';
import { ReadAloud } from './ReadAloud';
import type {
  CastDiscoveryResult,
  CastSendStatus,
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
  focus?: boolean;
  onToggleFocus?: () => void;
  onStop: () => void | Promise<void>;
  onClose?: () => void | Promise<void>;
  onToggleSight?: (enabled: boolean, intervalSecs?: number) => void;
  onAskAboutScreen: (prompt?: string) => void;
  onBuildDeck: () => void;
  onOpenLesson?: (explainerId: string) => void;
  initialMode?: 'receive' | 'send';
}


const NOTHING_FOUND: CastDiscoveryResult = {
  peers: [],
  airplayDisplays: [],
  localNetworkBlocked: false,
  diagnostic: null,
};

function openSettingsPane(pane: 'local_network' | 'screen_recording' | 'displays') {
  void call('open_privacy_settings', { pane }).catch((err) => notify(errorText(err), 'bad'));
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
  const { status, frameTick, onStop, onClose } = props;
  const [mode, setMode] = useState<'receive' | 'send'>(props.initialMode ?? 'receive');
  const [snapshots, setSnapshots] = useState<CastSnapshot[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [selectedBeat, setSelectedBeat] = useState<SightBeat | null>(null);
  const [copied, setCopied] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [sightOpen, setSightOpen] = useState(false);
  const [sight, setSight] = useState<CastSightState | null>(null);
  const [nowSec, setNowSec] = useState(() => Math.floor(Date.now() / 1000));

  // Unified Send Cast state.
  const [sendStatus, setSendStatus] = useState<CastSendStatus | null>(null);
  const [found, setFound] = useState<CastDiscoveryResult>(NOTHING_FOUND);
  const [scanningPeers, setScanningPeers] = useState(false);
  const [manualAddress, setManualAddress] = useState('');
  const [pinInput, setPinInput] = useState('');
  const [pendingTarget, setPendingTarget] = useState<{ url: string; name?: string } | null>(null);
  const [sendBusy, setSendBusy] = useState(false);
  const [sendError, setSendError] = useState<string | null>(null);

  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const addressInputRef = useRef<HTMLInputElement | null>(null);
  const pinInputRef = useRef<HTMLInputElement | null>(null);
  const fetchAbortRef = useRef<AbortController | null>(null);
  const inFlightRef = useRef(false);
  const pendingFetchRef = useRef(false);
  const reqSeqRef = useRef(0);
  const peerScanSeqRef = useRef(0);
  const snapRefreshSeqRef = useRef(0);
  const copiedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const stoppingRef = useRef(false);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (copiedTimerRef.current !== null) {
        clearTimeout(copiedTimerRef.current);
        copiedTimerRef.current = null;
      }
    };
  }, []);

  const targetName = status.displayName?.trim() || 'Didactum';
  const shortUrl = status.url ? status.url.replace(/^https?:\/\//, '') : null;

  const loopbackBaseUrl = status.loopbackBaseUrl;
  const streamToken = status.streamToken;
  const liveFrameBaseUrl =
    loopbackBaseUrl && streamToken
      ? `${loopbackBaseUrl}/loopback/${encodeURIComponent(streamToken)}/frame.jpg`
      : null;

  const snapshotUrl = useCallback(
    (id: string): string | null =>
      loopbackBaseUrl && streamToken
        ? `${loopbackBaseUrl}/loopback/${encodeURIComponent(streamToken)}/snap/${encodeURIComponent(id)}`
        : null,
    [loopbackBaseUrl, streamToken],
  );

  const clearCanvas = useCallback(() => {
    fetchAbortRef.current?.abort();
    fetchAbortRef.current = null;
    inFlightRef.current = false;
    pendingFetchRef.current = false;
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext('2d');
    if (ctx) {
      ctx.clearRect(0, 0, canvas.width, canvas.height);
    }
  }, []);

  const refreshSnapshots = useCallback(() => {
    const seq = ++snapRefreshSeqRef.current;
    listCastSnapshots().then(
      (list) => {
        if (mountedRef.current && seq === snapRefreshSeqRef.current) setSnapshots(list);
      },
      () => {},
    );
  }, []);

  useEffect(() => {
    refreshSnapshots();
  }, [status.snapshotCount, status.frameSeq, refreshSnapshots]);

  // Self-subscribe to live Proactive Teacher Sight updates + Send Cast status.
  useEffect(() => {
    let active = true;
    getCastSightStatus().then(
      (st) => {
        if (active) setSight(st);
      },
      () => {},
    );
    call<CastSendStatus>('cast_send_status').then(
      (st) => {
        if (active && st && typeof st.sending === 'boolean') {
          setSendStatus(st);
          if (st.sending) setMode('send');
        }
      },
      () => {},
    );
    const unsub = subscribeEvents({
      castSightUpdate: (next) => {
        if (active) setSight(next);
      },
      castSendStatus: (next) => {
        if (!active) return;
        setSendStatus(next);
        if (next.sending) {
          setMode('send');
          setSendError(null);
          setPinInput('');
        } else if (next.needsPin && next.targetUrl) {
          setPendingTarget({ url: next.targetUrl, name: next.targetName ?? undefined });
        }
      },
      reconnected: () => {
        getCastSightStatus().then(
          (st) => {
            if (active) setSight(st);
          },
          () => {},
        );
        call<CastSendStatus>('cast_send_status').then(
          (st) => {
            if (active && st && typeof st.sending === 'boolean') setSendStatus(st);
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
  // any lagging frame right away. Guarded against unmount.
  useEffect(() => {
    let active = true;
    const syncOnReturn = () => {
      if (!active) return;
      if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
      setNowSec(Math.floor(Date.now() / 1000));
      getCastSightStatus().then(
        (st) => {
          if (!active) return;
          setSight(st);
          if (
            st.enabled &&
            st.status !== 'paused' &&
            st.status !== 'analyzing' &&
            st.lagFrames > 0
          ) {
            void analyzeCastSightNow().then(
              (updated) => {
                if (active) setSight(updated);
              },
              () => {},
            );
          }
        },
        () => {},
      );
    };
    window.addEventListener('focus', syncOnReturn);
    document.addEventListener('visibilitychange', syncOnReturn);
    return () => {
      active = false;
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

  // Auto-scan nearby Macs and AirPlay displays whenever the user opens Send mode while idle.
  const scanPeers = useCallback(async () => {
    const seq = ++peerScanSeqRef.current;
    setScanningPeers(true);
    try {
      const next = await discoverCastPeers();
      if (mountedRef.current && seq === peerScanSeqRef.current) setFound(next);
    } catch {
      if (mountedRef.current && seq === peerScanSeqRef.current) setFound(NOTHING_FOUND);
    } finally {
      if (mountedRef.current && seq === peerScanSeqRef.current) setScanningPeers(false);
    }
  }, []);

  const isSending = Boolean(sendStatus?.sending);

  useEffect(() => {
    if (mode === 'send' && !isSending) {
      void scanPeers();
    }
  }, [mode, isSending, scanPeers]);

  const { peers, airplayDisplays, localNetworkBlocked } = found;

  // Coming back from System Settings, look again so a granted permission clears the card.
  useEffect(() => {
    if (mode !== 'send' || isSending || !localNetworkBlocked) return;
    const rescan = () => void scanPeers();
    window.addEventListener('focus', rescan);
    return () => window.removeEventListener('focus', rescan);
  }, [mode, isSending, localNetworkBlocked, scanPeers]);

  // If a sender disconnects cleanly, clear any selected snapshot and live canvas immediately.
  useEffect(() => {
    if (!status.connectedDevice) {
      setSelectedId(null);
      setSelectedBeat(null);
      clearCanvas();
    } else if (!isSending) {
      setMode('receive');
    }
  }, [status.connectedDevice, isSending, clearCanvas]);

  const selectedSnap = selectedId ? snapshots.find((s) => s.id === selectedId) ?? null : null;
  const selectedSnapSrc = selectedSnap ? snapshotUrl(selectedSnap.id) : null;
  // Gate live display strictly on active connectedDevice so sender-stop immediately clears view.
  const hasLiveFrame = Boolean(status.connectedDevice && (status.frameSeq > 0 || frameTick > 0));
  const showLiveCanvas = Boolean(
    mode === 'receive' && !selectedSnap && hasLiveFrame && liveFrameBaseUrl && !stopping,
  );

  // Flicker-free latest-frame-wins live <canvas> renderer driven by frame.jpg?seq=N + 500ms poll.
  const drawLatestFrame = useCallback(() => {
    if (!showLiveCanvas || !liveFrameBaseUrl) return;
    if (inFlightRef.current) {
      pendingFetchRef.current = true;
      return;
    }
    inFlightRef.current = true;
    pendingFetchRef.current = false;
    const seq = ++reqSeqRef.current;
    const ctrl = typeof AbortController === 'function' ? new AbortController() : null;
    fetchAbortRef.current = ctrl;

    const url = `${liveFrameBaseUrl}?seq=${seq}`;
    fetch(url, { cache: 'no-store', signal: ctrl?.signal })
      .then(async (res) => {
        if (!res.ok || !mountedRef.current || seq !== reqSeqRef.current) return;
        const blob = await res.blob();
        if (!mountedRef.current || ctrl?.signal.aborted || seq !== reqSeqRef.current) return;
        const canvas = canvasRef.current;
        if (!canvas) return;
        const ctx = canvas.getContext('2d');
        if (!ctx) return;

        if (typeof createImageBitmap === 'function') {
          const bmp = await createImageBitmap(blob);
          if (!mountedRef.current || ctrl?.signal.aborted || seq !== reqSeqRef.current) {
            bmp.close?.();
            return;
          }
          if (canvas.width !== bmp.width || canvas.height !== bmp.height) {
            canvas.width = bmp.width;
            canvas.height = bmp.height;
          }
          ctx.drawImage(bmp, 0, 0);
          bmp.close?.();
        } else if (typeof URL !== 'undefined' && typeof URL.createObjectURL === 'function') {
          const objUrl = URL.createObjectURL(blob);
          try {
            await new Promise<void>((resolve, reject) => {
              const img = new Image();
              img.onload = () => {
                if (mountedRef.current && !ctrl?.signal.aborted && seq === reqSeqRef.current && canvasRef.current) {
                  const target = canvasRef.current;
                  const c = target.getContext('2d');
                  if (c) {
                    if (target.width !== img.naturalWidth || target.height !== img.naturalHeight) {
                      target.width = img.naturalWidth || 1280;
                      target.height = img.naturalHeight || 720;
                    }
                    c.drawImage(img, 0, 0);
                  }
                }
                resolve();
              };
              img.onerror = () => reject(new Error('image decode failed'));
              img.src = objUrl;
            });
          } finally {
            URL.revokeObjectURL(objUrl);
          }
        }
      })
      .catch(() => {})
      .finally(() => {
        if (seq !== reqSeqRef.current) return;
        inFlightRef.current = false;
        if (pendingFetchRef.current && mountedRef.current && !ctrl?.signal.aborted) {
          pendingFetchRef.current = false;
          drawLatestFrame();
        }
      });
  }, [showLiveCanvas, liveFrameBaseUrl]);

  useEffect(() => {
    if (!showLiveCanvas || !liveFrameBaseUrl) {
      clearCanvas();
      return;
    }
    drawLatestFrame();
    const poll = window.setInterval(drawLatestFrame, 250);
    return () => {
      window.clearInterval(poll);
      fetchAbortRef.current?.abort();
      fetchAbortRef.current = null;
      inFlightRef.current = false;
      pendingFetchRef.current = false;
    };
  }, [showLiveCanvas, liveFrameBaseUrl, drawLatestFrame, clearCanvas]);

  // Trigger a latest-frame-wins redraw on incoming frame ticks WITHOUT aborting an in-flight fetch.
  useEffect(() => {
    if (!showLiveCanvas || !liveFrameBaseUrl) return;
    drawLatestFrame();
  }, [showLiveCanvas, liveFrameBaseUrl, status.frameSeq, frameTick, drawLatestFrame]);

  // Always clean up canvas & abort fetches on unmount.
  useEffect(() => () => clearCanvas(), [clearCanvas]);

  const handleStopReceive = useCallback(async () => {
    if (stoppingRef.current) return;
    stoppingRef.current = true;
    setStopping(true);
    clearCanvas();
    try {
      await onStop();
    } catch {
      stoppingRef.current = false;
      setStopping(false);
    }
  }, [onStop, clearCanvas]);

  const handleStopSend = useCallback(async () => {
    if (stoppingRef.current) return;
    stoppingRef.current = true;
    setStopping(true);
    try {
      const next = await call<CastSendStatus>('cast_send_stop');
      if (mountedRef.current) {
        setSendStatus(next && typeof next.sending === 'boolean' ? next : null);
        setPendingTarget(null);
        setPinInput('');
        setSendError(null);
      }
    } catch (err) {
      if (mountedRef.current) setSendError(errorText(err));
    } finally {
      stoppingRef.current = false;
      if (mountedRef.current) setStopping(false);
    }
  }, []);

  const handleCloseStage = useCallback(async () => {
    if (stoppingRef.current) return;
    if (onClose) {
      clearCanvas();
      await onClose();
      return;
    }
    stoppingRef.current = true;
    setStopping(true);
    clearCanvas();
    try {
      if (isSending) {
        await call<CastSendStatus>('cast_send_stop').catch(() => {});
      }
      await onStop();
    } catch {
      stoppingRef.current = false;
      setStopping(false);
    }
  }, [onClose, isSending, onStop, clearCanvas]);

  const cancelPin = useCallback(() => {
    setPendingTarget(null);
    setPinInput('');
    setSendError(null);
    setSendStatus((prev) => (prev ? { ...prev, needsPin: false, error: null } : prev));
    addressInputRef.current?.focus();
  }, []);

  const handleStartSend = useCallback(
    async (targetUrl: string, name?: string, explicitPin?: string) => {
      const cleanUrl = targetUrl.trim();
      if (!cleanUrl || sendBusy) return;
      setSendBusy(true);
      setSendError(null);
      try {
        const res = await call<CastSendStatus>('cast_send_start', {
          url: cleanUrl,
          targetName: name,
          pin: explicitPin?.trim() || undefined,
        });
        if (!mountedRef.current) return;
        setSendStatus(res);
        if (res.needsPin) {
          setPendingTarget({ url: cleanUrl, name: res.targetName ?? name });
          setSendError(res.error);
        } else if (res.sending) {
          setPendingTarget(null);
          setPinInput('');
          setSendError(null);
        } else if (res.error) {
          setSendError(res.error);
        }
      } catch (err) {
        if (mountedRef.current) setSendError(errorText(err));
      } finally {
        if (mountedRef.current) setSendBusy(false);
      }
    },
    [sendBusy],
  );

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

  const handleCopyUrl = async (url: string) => {
    try {
      await navigator.clipboard.writeText(url);
      setCopied(true);
      notify(t('cast.urlCopied'));
      if (copiedTimerRef.current !== null) clearTimeout(copiedTimerRef.current);
      copiedTimerRef.current = setTimeout(() => {
        copiedTimerRef.current = null;
        if (mountedRef.current) setCopied(false);
      }, 1800);
    } catch {
      notify(t('stage.copyFailed'), 'bad');
    }
  };

  const handleToggleSightPause = async () => {
    const nextPaused = sightStatus !== 'paused';
    try {
      const updated = await setCastSightPaused(nextPaused);
      if (mountedRef.current) setSight(updated);
    } catch {}
  };

  const handleCheckNow = async () => {
    try {
      const updated = await analyzeCastSightNow();
      if (mountedRef.current) setSight(updated);
    } catch {}
  };

  const deviceLabel = status.connectedDevice ?? null;
  const hasScreen = Boolean(mode === 'receive' && (hasLiveFrame || selectedSnap));
  const showModeToggle = !hasScreen && !isSending;

  const feedback = sight?.currentFeedback ?? null;
  const timeline = sight?.timeline ?? [];
  const recentUtterances = sight?.recentUtterances ?? [];
  const latestUtterance = recentUtterances[recentUtterances.length - 1] ?? null;
  const sightStatus = sight?.status ?? (status.sightEnabled ? 'watching' : 'idle');
  const isAnalyzing = sightStatus === 'analyzing';
  const showCoachCard =
    mode === 'receive' &&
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
  const needsPin = Boolean(sendStatus?.needsPin && pendingTarget);
  const activeSendTarget = sendStatus?.targetName ?? sendStatus?.targetUrl ?? 'Didactum';
  const pillLive = hasScreen || isSending;
  const pillTitle = isSending ? t('cast.castingTo', { target: activeSendTarget }) : targetName;

  useEffect(() => {
    if (needsPin) pinInputRef.current?.focus();
  }, [needsPin]);

  return (
    <section
      class={`cast-stage ${hasScreen ? 'live' : 'cast-idle'}`}
      aria-label={t('cast.receive')}
    >
      <header class="cast-head">
        <div class="cast-head-left">
          <span class={`cast-pill ${pillLive ? 'live' : ''}`}>
            <span class="cast-dot" />
            <span class="cast-target-name ellipsis" title={pillTitle}>
              {pillTitle}
            </span>
            {hasScreen && deviceLabel && deviceLabel !== targetName && (
              <span class="cast-device-sep ellipsis" title={deviceLabel}>
                · {deviceLabel}
              </span>
            )}
          </span>
          {showModeToggle && (
            <span class="segmented cast-mode-toggle" role="group" aria-label={t('cast.modeLabel')}>
              <button
                type="button"
                aria-pressed={mode === 'receive'}
                onClick={() => setMode('receive')}
              >
                {t('cast.modeReceive')}
              </button>
              <button
                type="button"
                aria-pressed={mode === 'send'}
                onClick={() => setMode('send')}
              >
                {t('cast.modeSend')}
              </button>
            </span>
          )}
        </div>
        <div class="cast-head-right">
          {(mode === 'receive' || isSending) && (
            <button
              type="button"
              class="button small cast-stop-btn"
              data-action="stop-casting"
              disabled={stopping}
              onClick={() => void (isSending ? handleStopSend() : handleStopReceive())}
            >
              <Icon name="stop" size={12} />
              <span>{stopping ? t('cast.stopping') : t('cast.stopCasting')}</span>
            </button>
          )}
          {props.onToggleFocus && (
            <IconButton
              icon={props.focus ? 'unfocus' : 'focus'}
              label={props.focus ? t('stage.leaveFocus') : t('stage.focus')}
              pressed={Boolean(props.focus)}
              onClick={props.onToggleFocus}
            />
          )}
          <IconButton
            icon="close"
            label={t('cast.closeStage')}
            disabled={stopping}
            onClick={() => void handleCloseStage()}
          />
        </div>
      </header>

      <div class={`cast-viewport ${hasScreen ? 'live' : 'cast-idle'}`}>
        {mode === 'send' ? (
          isSending ? (
            <div class="cast-send-live-card" data-testid="cast-send-live">
              <div class="cast-send-live-head">
                <span class="cast-send-live-dot" aria-hidden="true" />
                <h2>{t('cast.castingTo', { target: activeSendTarget })}</h2>
              </div>
            </div>
          ) : (
            <div class="cast-send-card" data-testid="cast-send-panel">
              <div class="cast-send-head">
                <h2>{t('cast.sendTitle')}</h2>
              </div>

              {localNetworkBlocked && (
                <div class="cast-permission-card" role="alert">
                  <p>{t('cast.localNetworkBlocked')}</p>
                  <button
                    type="button"
                    class="button small primary cast-privacy-btn"
                    onClick={() => openSettingsPane('local_network')}
                  >
                    {t('cast.openLocalNetwork')}
                  </button>
                </div>
              )}

              <div class="cast-send-section">
                <div class="cast-send-section-head">
                  <span class="cast-send-section-label">{t('cast.nearbyDevices')}</span>
                  <button
                    type="button"
                    class="button small ghost"
                    disabled={scanningPeers}
                    aria-busy={scanningPeers}
                    onClick={() => void scanPeers()}
                  >
                    <Icon name="reload" size={12} class={scanningPeers ? 'cast-spin' : undefined} />
                    <span>{t('cast.refreshPeers')}</span>
                  </button>
                </div>

                {scanningPeers && peers.length === 0 ? (
                  <p class="cast-peer-empty cast-peer-scanning" role="status" aria-live="polite">
                    <span>{t('cast.scanning')}</span>
                  </p>
                ) : peers.length > 0 ? (
                  <div class="cast-peer-list" role="list" aria-busy={scanningPeers}>
                    {peers.map((peer) => (
                      <button
                        key={peer.url}
                        type="button"
                        role="listitem"
                        class="cast-peer-item"
                        title={`${peer.host}:${peer.port}`}
                        disabled={sendBusy}
                        onClick={() => void handleStartSend(peer.url, peer.name)}
                      >
                        <span class="cast-peer-name ellipsis" dir="auto">
                          {peer.name}
                        </span>
                        <Icon name="cast" size={14} />
                      </button>
                    ))}
                  </div>
                ) : localNetworkBlocked ? null : (
                  <div class="cast-peer-empty-row">
                    <p class="cast-peer-empty" role="status" aria-live="polite">
                      {t('cast.noPeers')}
                    </p>
                    <button
                      type="button"
                      class="link cast-privacy-link"
                      onClick={() => openSettingsPane('local_network')}
                    >
                      {t('cast.openLocalNetwork')}
                    </button>
                  </div>
                )}

                {needsPin && pendingTarget && (
                  <form
                    class="cast-send-form cast-send-pin-form"
                    data-testid="cast-send-pin-form"
                    onSubmit={(e) => {
                      e.preventDefault();
                      if (sendBusy || pinInput.length !== 6) return;
                      void handleStartSend(pendingTarget.url, pendingTarget.name, pinInput);
                    }}
                    onKeyDown={(e) => {
                      if (e.key === 'Escape') {
                        e.preventDefault();
                        e.stopPropagation();
                        cancelPin();
                      }
                    }}
                  >
                    <label class="cast-send-section-label" for="cast-send-pin">
                      {t('cast.pinRequired')}
                    </label>
                    <input
                      ref={pinInputRef}
                      id="cast-send-pin"
                      type="text"
                      inputMode="numeric"
                      maxLength={6}
                      class="cast-send-pin-input"
                      dir="ltr"
                      value={pinInput}
                      placeholder={t('cast.pinPlaceholder')}
                      onInput={(e) => {
                        const digits = e.currentTarget.value.replace(/\D/g, '').slice(0, 6);
                        setPinInput(digits);
                      }}
                    />
                    <button
                      type="submit"
                      class="button small primary"
                      disabled={sendBusy || pinInput.length !== 6}
                    >
                      {sendBusy ? t('cast.connecting') : t('cast.startSending')}
                    </button>
                    <button
                      type="button"
                      class="button small ghost"
                      disabled={sendBusy}
                      onClick={cancelPin}
                    >
                      {t('common.cancel')}
                    </button>
                  </form>
                )}

                {(sendError || sendStatus?.error) && (() => {
                  const activeErr = sendError || sendStatus?.error || '';
                  // The card above already offers Local Network recovery.
                  const needsLocalNet =
                    !localNetworkBlocked && /local network|no route to host|os error 65/i.test(activeErr);
                  const needsScreenRec = /screen recording/i.test(activeErr);
                  return (
                    <div class="cast-send-error-wrap" role="alert">
                      <p class="cast-send-error">{activeErr}</p>
                      {(needsLocalNet || needsScreenRec) && (
                        <button
                          type="button"
                          class="button small cast-privacy-btn"
                          onClick={() => openSettingsPane(needsScreenRec ? 'screen_recording' : 'local_network')}
                        >
                          {needsScreenRec ? t('cast.openScreenRecording') : t('cast.openLocalNetwork')}
                        </button>
                      )}
                    </div>
                  );
                })()}
              </div>

              {airplayDisplays.length > 0 && (
                <div class="cast-send-section cast-airplay">
                  <span class="cast-send-section-label">{t('cast.airplayDisplays')}</span>
                  <p class="cast-peer-empty">{t('cast.airplayHint')}</p>
                  <div class="cast-peer-list" role="list">
                    {airplayDisplays.map((display) => (
                      <button
                        key={display.name}
                        type="button"
                        role="listitem"
                        class="cast-peer-item"
                        title={display.host}
                        onClick={() => openSettingsPane('displays')}
                      >
                        <span class="cast-peer-name ellipsis" dir="auto">
                          {display.name}
                        </span>
                        <Icon name="settings" size={14} />
                      </button>
                    ))}
                  </div>
                </div>
              )}

              <details class="cast-send-section cast-send-manual">
                <summary class="cast-send-section-label">{t('cast.manualAddress')}</summary>
                <form
                  class="cast-send-form"
                  onSubmit={(e) => {
                    e.preventDefault();
                    void handleStartSend(manualAddress);
                  }}
                >
                  <input
                    ref={addressInputRef}
                    type="text"
                    id="cast-send-address"
                    class="cast-send-input"
                    aria-label={t('cast.manualAddress')}
                    dir="ltr"
                    value={manualAddress}
                    placeholder={t('cast.addressPlaceholder')}
                    onInput={(e) => setManualAddress(e.currentTarget.value)}
                  />
                  <button
                    type="submit"
                    class="button small primary"
                    disabled={sendBusy || !manualAddress.trim()}
                  >
                    {sendBusy ? t('cast.connecting') : t('cast.startSending')}
                  </button>
                </form>
              </details>
            </div>
          )
        ) : selectedSnap && selectedSnapSrc ? (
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
        ) : hasLiveFrame && liveFrameBaseUrl ? (
          <div class="cast-frame-wrap">
            <canvas
              key="live-canvas"
              ref={canvasRef}
              class="cast-frame-canvas"
              role="img"
              aria-label={deviceLabel ?? targetName}
              data-live-frame-url={liveFrameBaseUrl}
            />
          </div>
        ) : status.study ? (
          <div class="cast-pair-card">
            <button type="button" class="button ghost cast-target-badge cast-back" onClick={() => props.onOpenLesson?.(status.study!.explainerId)}>
              <Icon name="chevron" size={16} />
              <h2 dir="auto">{status.study.title}</h2>
            </button>
            <div
              class="cast-qr-large"
              // Safe: deterministic inline SVG generated locally by src-tauri/src/cast.rs.
              dangerouslySetInnerHTML={{ __html: status.study.qrSvg }}
            />
            <button type="button" class="cast-url-button" title={status.study.url} onClick={() => void handleCopyUrl(status.study!.url)}>
              <code dir="ltr" class="ellipsis">
                {status.study.url.replace(/^https?:\/\//, '')}
              </code>
              <span class="cast-url-copy-label">
                <Icon name={copied ? 'check' : 'copy'} size={13} />
                <span>{t('cast.copyUrl')}</span>
              </span>
            </button>
          </div>
        ) : (
          <div class="cast-pair-card">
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
                    onClick={() => void handleCopyUrl(status.url!)}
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
            </div>
          </div>
        )}
      </div>

      {showCoachCard && (
        <section
          class={`cast-sight-card ${isAnalyzing ? 'analyzing' : ''}`}
          aria-label={t('cast.sightCoach')}
        >
          <div class="cast-sight-strip">
            <button
              type="button"
              class="cast-sight-toggle"
              aria-expanded={sightOpen}
              onClick={() => setSightOpen((open) => !open)}
            >
              <Icon name="chevron" size={12} />
              <span class={`cast-sight-badge ${statusBadgeClass}`}>
                <span class="cast-sight-dot" />
                <span>{statusBadgeText}</span>
              </span>
              {!sightOpen && feedback && (
                <>
                  <span class={`cast-sight-verdict ${feedback.verdict}`}>{verdictLabel(feedback.verdict)}</span>
                  <span class="cast-sight-peek ellipsis" dir="auto">
                    {feedback.headline}
                  </span>
                </>
              )}
              {!sightOpen && !feedback && sight?.error && (
                <span class="cast-sight-peek ellipsis" dir="auto">
                  {sight.error}
                </span>
              )}
            </button>
            {sightOpen && (
              <div class="cast-sight-controls">
                <button
                  type="button"
                  class="button small ghost"
                  onClick={() => void handleToggleSightPause()}
                >
                  {sightStatus === 'paused' ? t('cast.sightResume') : t('cast.sightPause')}
                </button>
                <button
                  type="button"
                  class="button small ghost"
                  disabled={isAnalyzing}
                  onClick={() => void handleCheckNow()}
                >
                  {t('cast.sightCheckNow')}
                </button>
              </div>
            )}
          </div>

          {sightOpen && (
            <div class="cast-sight-panel">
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
                      props.onAskAboutScreen(
                        feedback.wrongBelief
                          ? t('cast.askMisconceptionPrompt', { belief: feedback.wrongBelief })
                          : (feedback.suggestedPrompt ?? t('cast.askPrompt')),
                      )
                    }
                  >
                    <Icon name="spark" size={13} />
                    <span>{t('cast.askTutor', { tutor: props.tutorName })}</span>
                  </button>
                  <button type="button" class="button small" onClick={props.onBuildDeck}>
                    <Icon name="lesson" size={13} />
                    <span>{t('cast.buildDeckShort')}</span>
                  </button>
                  <ReadAloud class="button small ghost" text={`${feedback.headline}. ${feedback.feedback}`} />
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
            </div>
          )}
        </section>
      )}
    </section>
  );
}
