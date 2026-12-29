use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use didactum_desktop_lib::cast::{
    CastReceiver, CastSnapshot, ENV_CAST_BIND, ENV_CAST_NO_DISCOVERY, MAJOR_SCENE_JUMP_BITS,
};
use didactum_desktop_lib::cast_sight::{
    build_sight_user_prompt, ocr_jaccard, parse_sight_analysis_output, should_skip_vlm_semantic,
    AppSightAnalyzer, AudioChunk, AudioGate, AudioGateEvent, AudioTranscriber,
    AudioTranscriberError, BoxFuture, CastRecap, CastSightEngine, MisconceptionNote,
    PlatformAudioTranscriber, SensoryTimeline,
    SightAnalysisOutput, SightAnalysisRequest, SightAnalyzeError, SightAnalyzer, SightBeat,
    SightStatus, SightVerdict, AUDIO_SOURCE_CAST_SENDER, MAX_TIMELINE_BEATS,
};
use didactum_desktop_lib::commands::{cast_build_deck_prompt, dispatch_command};
use didactum_desktop_lib::state::{AppEvent, AppState, AppStateConfig};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tutor::{CancelToken, ChatCompletionMessage, InklingClient, InklingClientConfig};

static TEST_ENV_INIT: Once = Once::new();

fn init_test_env() {
    TEST_ENV_INIT.call_once(|| {
        std::env::set_var(ENV_CAST_BIND, "127.0.0.1:0");
        std::env::set_var(ENV_CAST_NO_DISCOVERY, "1");
    });
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("didactum-cast-sight-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn make_slide_bytes(seed: u8) -> Vec<u8> {
    let width = 32u32;
    let height = 32u32;
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8);
    ihdr.push(6);
    ihdr.push(0);
    ihdr.push(0);
    ihdr.push(0);
    push_png_chunk(&mut png, b"IHDR", &ihdr);

    let mut raw = Vec::with_capacity((height as usize) * (1 + (width as usize) * 4));
    for y in 0..height {
        raw.push(0);
        for x in 0..width {
            let stripe = ((x.wrapping_mul(u32::from(seed) + 3)
                ^ y.wrapping_mul(u32::from(seed) + 7))
                + u32::from(seed) * 19) as u8;
            let r = stripe.wrapping_add(seed.wrapping_mul(17));
            let g = (x as u8).wrapping_mul(7).wrapping_add(seed.wrapping_mul(31));
            let b = (y as u8).wrapping_mul(9).wrapping_add(seed.wrapping_mul(53));
            raw.extend_from_slice(&[r, g, b, 255]);
        }
    }

    let mut zlib = Vec::with_capacity(raw.len() + 16);
    zlib.push(0x78);
    zlib.push(0x01);
    zlib.push(0x01);
    let len = raw.len() as u16;
    zlib.extend_from_slice(&len.to_le_bytes());
    zlib.extend_from_slice(&(!len).to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    png
}

fn write_synthetic_snapshot(dir: &Path, seq: u64, change_score: u32) -> CastSnapshot {
    write_synthetic_snapshot_with_tile(dir, seq, change_score, 0)
}

fn write_synthetic_snapshot_with_tile(
    dir: &Path,
    seq: u64,
    change_score: u32,
    tile_max_delta: u8,
) -> CastSnapshot {
    let bytes = make_slide_bytes((seq as u8).wrapping_mul(13).wrapping_add(5));
    let path = dir.join(format!("snap-{seq:05}.png"));
    std::fs::write(&path, &bytes).expect("write synthetic snapshot");
    CastSnapshot {
        id: format!("snap-{seq}"),
        seq,
        captured_at: 1_700_000_000 + seq as i64,
        device_name: "Student iPad".to_string(),
        mime_type: "image/png".to_string(),
        size_bytes: bytes.len(),
        change_score,
        tile_max_delta,
        path: path.display().to_string(),
        width: Some(32),
        height: Some(32),
        dhash: 0,
        ocr_text: None,
    }
}

struct MockCall {
    seq: u64,
    timeline: Vec<SightBeat>,
    ocr_text: Option<String>,
    prompt: String,
}

struct MockAnalyzer {
    delay: Duration,
    calls: Mutex<Vec<MockCall>>,
    cancelled_seqs: Mutex<Vec<u64>>,
    started_notify: Notify,
    yield_flag: AtomicBool,
    in_flight: AtomicUsize,
    max_concurrent: AtomicUsize,
    ocr_override: Mutex<Option<String>>,
    fail: AtomicBool,
}

impl MockAnalyzer {
    fn new(delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            delay,
            calls: Mutex::new(Vec::new()),
            cancelled_seqs: Mutex::new(Vec::new()),
            started_notify: Notify::new(),
            yield_flag: AtomicBool::new(false),
            in_flight: AtomicUsize::new(0),
            max_concurrent: AtomicUsize::new(0),
            ocr_override: Mutex::new(None),
            fail: AtomicBool::new(false),
        })
    }

    fn set_ocr_override(&self, text: Option<&str>) {
        *self.ocr_override.lock().unwrap() = text.map(str::to_string);
    }

    fn analyzed_seqs(&self) -> Vec<u64> {
        self.calls.lock().unwrap().iter().map(|c| c.seq).collect()
    }

    fn cancelled_seqs(&self) -> Vec<u64> {
        self.cancelled_seqs.lock().unwrap().clone()
    }
}

impl SightAnalyzer for MockAnalyzer {
    fn should_yield(&self) -> bool {
        self.yield_flag.load(Ordering::SeqCst)
    }

    fn extract_ocr<'a>(&'a self, _image_bytes: Vec<u8>) -> BoxFuture<'a, Option<String>> {
        let ocr = self.ocr_override.lock().unwrap().clone();
        Box::pin(async move { ocr })
    }

    fn analyze<'a>(
        &'a self,
        req: SightAnalysisRequest,
        cancel: CancelToken,
    ) -> BoxFuture<'a, Result<SightAnalysisOutput, SightAnalyzeError>> {
        Box::pin(async move {
            let current = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_concurrent.fetch_max(current, Ordering::SeqCst);

            let seq = req.snapshot.seq;
            let prompt = build_sight_user_prompt(&req, req.ocr_text.as_deref());
            self.calls.lock().unwrap().push(MockCall {
                seq,
                timeline: req.timeline.clone(),
                ocr_text: req.ocr_text.clone(),
                prompt,
            });
            self.started_notify.notify_waiters();

            let outcome = if self.fail.load(Ordering::SeqCst) {
                Err(SightAnalyzeError::Failed("boom".to_string()))
            } else if !self.delay.is_zero() {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => {
                        self.cancelled_seqs.lock().unwrap().push(seq);
                        Err(SightAnalyzeError::Cancelled)
                    }
                    () = tokio::time::sleep(self.delay) => {
                        Ok(SightAnalysisOutput {
                            verdict: SightVerdict::OnTrack,
                            headline: format!("Step {seq} looks solid"),
                            feedback: format!("Great work on frame {seq}. Keep going to the next step."),
                            observation: format!("Observed work on frame #{seq}"),
                            suggested_prompt: Some(format!("Walk me through step {seq}")),
                            topic: Some("Algebra".to_string()),
                            misconception: None,
                        })
                    }
                }
            } else {
                Ok(SightAnalysisOutput {
                    verdict: SightVerdict::OnTrack,
                    headline: format!("Step {seq} looks solid"),
                    feedback: format!("Great work on frame {seq}. Keep going to the next step."),
                    observation: format!("Observed work on frame #{seq}"),
                    suggested_prompt: Some(format!("Walk me through step {seq}")),
                    topic: Some("Algebra".to_string()),
                    misconception: None,
                })
            };

            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            outcome
        })
    }
}

async fn wait_for<F>(timeout: Duration, mut pred: F)
where
    F: FnMut() -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if pred() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(pred(), "timed out waiting for expected CastSightEngine state");
}

#[tokio::test]
async fn dwell_settle_debounces_rapid_burst_into_single_final_frame_analysis() {
    init_test_env();
    let dir = temp_dir("debounce");
    let (tx, _rx) = tokio::sync::broadcast::channel(128);
    let receiver = Arc::new(CastReceiver::new(dir.join("cast_snapshots"), tx.clone()));
    // 90ms settle delay so a 5-frame burst over ~40ms settles ONLY on the final crisp frame.
    receiver.set_timing(Duration::from_secs(60), Duration::from_secs(60));
    receiver.set_settle_timing(Duration::from_millis(90), Duration::from_millis(500));

    let engine = CastSightEngine::new(Arc::clone(&receiver), tx);
    let mock = MockAnalyzer::new(Duration::from_millis(10));
    engine.start(mock.clone()).await;

    // Rapid burst of 5 distinct changing frames within ~40ms.
    for (i, seed) in [5u8, 29, 67, 113, 197].into_iter().enumerate() {
        let bytes = make_slide_bytes(seed);
        receiver
            .ingest_frame("Student iPad", Some("image/png"), bytes)
            .expect("ingest burst frame");
        if i < 4 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    // Wait for settle + single analysis to finish.
    wait_for(Duration::from_secs(2), || {
        engine.status().status == SightStatus::CaughtUp
    })
    .await;

    // Give extra time to ensure no delayed duplicate analyses fire.
    tokio::time::sleep(Duration::from_millis(120)).await;

    let calls = mock.analyzed_seqs();
    assert_eq!(
        calls.len(),
        1,
        "rapid 5-frame burst should trigger exactly 1 analysis after settle, got {:?}",
        calls
    );
    let st = engine.status();
    assert_eq!(st.status, SightStatus::CaughtUp);
    assert_eq!(st.lag_frames, 0);
    assert_eq!(st.last_analyzed_seq, st.latest_settled_seq);
    assert!(st.current_feedback.is_some());

    engine.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn single_flight_latest_frame_wins_drops_intermediate_frames_zero_backlog() {
    init_test_env();
    let dir = temp_dir("singleflight");
    let (tx, _rx) = tokio::sync::broadcast::channel(128);
    let receiver = Arc::new(CastReceiver::new(dir.join("cast_snapshots"), tx.clone()));
    let engine = CastSightEngine::new(Arc::clone(&receiver), tx);
    // 120ms simulated inference latency.
    let mock = MockAnalyzer::new(Duration::from_millis(120));
    engine.start(mock.clone()).await;

    // Publish frame #1 (minor change score < 20 so later minor updates don't preempt).
    let s1 = write_synthetic_snapshot(&dir, 1, 12);
    receiver.publish_settled_snapshot(s1);

    // Wait until frame #1 has started analyzing.
    wait_for(Duration::from_secs(1), || mock.analyzed_seqs().contains(&1)).await;

    // While #1 is in-flight, frames #2, #3, #4 arrive rapidly (minor incremental edits < 20).
    let s2 = write_synthetic_snapshot(&dir, 2, 10);
    let s3 = write_synthetic_snapshot(&dir, 3, 11);
    let s4 = write_synthetic_snapshot(&dir, 4, 12);
    receiver.publish_settled_snapshot(s2);
    tokio::time::sleep(Duration::from_millis(10)).await;
    receiver.publish_settled_snapshot(s3);
    tokio::time::sleep(Duration::from_millis(10)).await;
    receiver.publish_settled_snapshot(s4);

    // Wait until caught up on frame #4.
    wait_for(Duration::from_secs(2), || {
        let st = engine.status();
        st.last_analyzed_seq == 4 && st.status == SightStatus::CaughtUp
    })
    .await;

    let analyzed = mock.analyzed_seqs();
    assert_eq!(
        analyzed,
        vec![1, 4],
        "intermediate frames #2 and #3 must be dropped; expected [1, 4], got {:?}",
        analyzed
    );
    assert_eq!(
        mock.max_concurrent.load(Ordering::SeqCst),
        1,
        "must enforce strict single-flight concurrency"
    );
    let st = engine.status();
    assert_eq!(st.last_analyzed_seq, 4);
    assert_eq!(st.latest_settled_seq, 4);
    assert_eq!(st.lag_frames, 0);

    engine.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn major_scene_jump_preempts_in_flight_stale_analysis() {
    init_test_env();
    let dir = temp_dir("preempt");
    let (tx, _rx) = tokio::sync::broadcast::channel(128);
    let receiver = Arc::new(CastReceiver::new(dir.join("cast_snapshots"), tx.clone()));
    let engine = CastSightEngine::new(Arc::clone(&receiver), tx);

    // Slow analyzer (600ms) so we can reliably preempt mid-flight.
    let mock = MockAnalyzer::new(Duration::from_millis(600));
    engine.start(mock.clone()).await;

    let s1 = write_synthetic_snapshot(&dir, 1, 14);
    receiver.publish_settled_snapshot(s1);
    wait_for(Duration::from_secs(1), || mock.analyzed_seqs().contains(&1)).await;

    // 25ms later, a major scene jump (>= 20 bits) arrives: must cancel frame #1 immediately!
    tokio::time::sleep(Duration::from_millis(25)).await;
    let s2 = write_synthetic_snapshot(&dir, 2, MAJOR_SCENE_JUMP_BITS + 12);
    receiver.publish_settled_snapshot(s2);

    // Confirm #1 was cancelled well before its 600ms delay would have finished.
    wait_for(Duration::from_millis(250), || {
        mock.cancelled_seqs().contains(&1)
    })
    .await;

    // Wait for #2 to complete.
    wait_for(Duration::from_secs(2), || {
        let st = engine.status();
        st.last_analyzed_seq == 2 && st.status == SightStatus::CaughtUp
    })
    .await;

    let st = engine.status();
    assert_eq!(st.last_analyzed_seq, 2);
    assert_eq!(st.lag_frames, 0);
    assert_eq!(
        st.current_feedback.as_ref().map(|f| f.seq),
        Some(2),
        "feedback must reflect the new preempting frame #2"
    );
    assert_eq!(mock.cancelled_seqs(), vec![1]);

    engine.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn rolling_memory_passes_prior_observations_and_caps_at_8_beats() {
    init_test_env();
    let dir = temp_dir("timeline");
    let (tx, _rx) = tokio::sync::broadcast::channel(128);
    let receiver = Arc::new(CastReceiver::new(dir.join("cast_snapshots"), tx.clone()));
    let engine = CastSightEngine::new(Arc::clone(&receiver), tx);
    let mock = MockAnalyzer::new(Duration::from_millis(0));
    engine.start(mock.clone()).await;

    // Process 10 sequential frames one by one.
    for seq in 1u64..=10 {
        let snap = write_synthetic_snapshot(&dir, seq, 14);
        receiver.publish_settled_snapshot(snap);
        wait_for(Duration::from_secs(1), || {
            engine.status().last_analyzed_seq == seq
        })
        .await;
    }

    // Verify beat #2 received beat #1's observation in its rolling timeline.
    {
        let calls = mock.calls.lock().unwrap();
        assert_eq!(calls.len(), 10);
        assert!(calls[0].timeline.is_empty());
        assert_eq!(calls[1].timeline.len(), 1);
        assert_eq!(calls[1].timeline[0].seq, 1);
        assert_eq!(calls[1].timeline[0].observation, "Observed work on frame #1");

        // Beat #10 should have received the capped 8 beats (seqs 2..=9).
        assert_eq!(calls[9].timeline.len(), MAX_TIMELINE_BEATS);
        let beat_seqs: Vec<u64> = calls[9].timeline.iter().map(|b| b.seq).collect();
        assert_eq!(beat_seqs, vec![2, 3, 4, 5, 6, 7, 8, 9]);
    }

    // Final stored timeline is capped at 8 beats (seqs 3..=10).
    let st = engine.status();
    assert_eq!(st.timeline.len(), MAX_TIMELINE_BEATS);
    let final_seqs: Vec<u64> = st.timeline.iter().map(|b| b.seq).collect();
    assert_eq!(final_seqs, vec![3, 4, 5, 6, 7, 8, 9, 10]);

    engine.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parses_fenced_json_and_gracefully_falls_back_to_prose() {
    let fenced = r#"```json
{
  "verdict": "misconception",
  "headline": "Check the negative sign when distributing across parentheses",
  "feedback": "Nice setup isolating x on the left. Look closely at -2(x - 3): multiplying two negatives gives +6, not -6.",
  "observation": "Learner distributed -2(x - 3) as -2x - 6.",
  "suggestedPrompt": "Walk me through distributing -2(x - 3) step by step",
  "topic": "Linear Equations"
}
```"#;

    let parsed = parse_sight_analysis_output(fenced).expect("parse fenced JSON");
    assert_eq!(parsed.verdict, SightVerdict::Misconception);
    assert_eq!(
        parsed.headline,
        "Check the negative sign when distributing across parentheses"
    );
    assert!(parsed.feedback.contains("+6"));
    assert_eq!(
        parsed.observation,
        "Learner distributed -2(x - 3) as -2x - 6."
    );
    assert_eq!(
        parsed.suggested_prompt.as_deref(),
        Some("Walk me through distributing -2(x - 3) step by step")
    );
    assert_eq!(parsed.topic.as_deref(), Some("Linear Equations"));

    // Plain prose fallback (with leaked <think> tag stripped cleanly).
    let prose = "<think>checking work</think>Your free-body diagram labels gravity and normal force clearly. Remember friction points opposite to the motion along the ramp. Try resolving the weight vector next.";
    let fallback = parse_sight_analysis_output(prose).expect("parse prose fallback");
    assert_eq!(fallback.verdict, SightVerdict::Observing);
    assert!(!fallback.headline.is_empty());
    assert!(!fallback.feedback.contains("<think>"));
    assert!(fallback.feedback.contains("free-body diagram"));
    assert!(!fallback.observation.is_empty());
}

#[tokio::test]
async fn pause_resume_foreground_yield_and_strict_offline_mode_safety() {
    init_test_env();
    let dir = temp_dir("pause-offline");
    let (tx, _rx) = tokio::sync::broadcast::channel(128);
    let receiver = Arc::new(CastReceiver::new(dir.join("cast_snapshots"), tx.clone()));
    let engine = CastSightEngine::new(Arc::clone(&receiver), tx);
    let mock = MockAnalyzer::new(Duration::from_millis(10));
    engine.start(mock.clone()).await;

    // 1. Pause: incoming settled frames accumulate lag without invoking analyzer.
    let paused_state = engine.set_paused(true);
    assert_eq!(paused_state.status, SightStatus::Paused);

    let s1 = write_synthetic_snapshot(&dir, 1, 14);
    receiver.publish_settled_snapshot(s1);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        mock.analyzed_seqs().is_empty(),
        "paused engine must not invoke analyzer"
    );
    assert_eq!(engine.status().lag_frames, 1);

    // 2. Foreground chat yield: resume while chat is streaming -> waits until chat finishes!
    mock.yield_flag.store(true, Ordering::SeqCst);
    engine.set_paused(false);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        mock.analyzed_seqs().is_empty(),
        "sight engine must yield while foreground chat turn is streaming"
    );

    // End foreground chat -> sight catches up immediately!
    mock.yield_flag.store(false, Ordering::SeqCst);
    wait_for(Duration::from_secs(1), || {
        let st = engine.status();
        st.last_analyzed_seq == 1 && st.status == SightStatus::CaughtUp
    })
    .await;
    assert_eq!(engine.status().lag_frames, 0);

    // Dismiss hides current feedback but keeps rolling timeline; clear resets both.
    let dismissed = engine.dismiss();
    assert!(dismissed.current_feedback.is_none());
    assert_eq!(dismissed.timeline.len(), 1);
    let cleared = engine.clear();
    assert!(cleared.timeline.is_empty());
    assert_eq!(cleared.last_analyzed_seq, 0);

    engine.stop().await;

    // 3. Full AppState dispatch commands + Strict Offline Mode (no local engine running, offline_mode=true).
    let app_dir = temp_dir("offline-app");
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: app_dir.clone(),
            extra_app_origins: Vec::new(),
            external_server_url: None,
            external_server_api_key: None,
            local_engine_binary_override: Some(app_dir.join("no-local-engine")),
        })
        .await
        .expect("init AppState"),
    );

    // Ensure strict offline mode is ON and cast is started with short settle timing.
    let _ = dispatch_command(&state, "update_settings", json!({ "offlineMode": true }))
        .await
        .expect("set offlineMode true");
    state
        .cast
        .set_settle_timing(Duration::from_millis(10), Duration::from_millis(50));

    let started = dispatch_command(&state, "cast_start", json!({}))
        .await
        .expect("cast_start");
    assert_eq!(started["running"], true);

    // Ingest a frame; with no local engine running in Strict Offline Mode, engine must NOT touch cloud
    // CLIs and must transition cleanly to `offline_unavailable`.
    state
        .cast
        .ingest_frame("Test iPad", Some("image/png"), make_slide_bytes(77))
        .expect("ingest frame");

    // The real analyzer reads the frame with Vision first. macOS compiles that model once per new
    // binary, about 25 s, so the first run after a build waits for it.
    wait_for(Duration::from_secs(90), || {
        let st = state.cast_sight.status();
        // Either offline_unavailable (when no local engine is auto-discovered on host) or
        // analyzing/caught_up/error if a model server happened to be running on the Mac.
        st.status == SightStatus::OfflineUnavailable
            || (state.local_engine.base_url().is_some()
                && matches!(
                    st.status,
                    SightStatus::Analyzing | SightStatus::CaughtUp | SightStatus::Error
                ))
    })
    .await;

    // Exercise all 5 cast_sight_* commands cleanly via dispatch_command.
    let status_val = dispatch_command(&state, "cast_sight_status", json!({}))
        .await
        .expect("cast_sight_status");
    assert_eq!(status_val["enabled"], true);

    let paused_val = dispatch_command(&state, "cast_sight_pause", json!({ "paused": true }))
        .await
        .expect("cast_sight_pause");
    assert_eq!(paused_val["status"], "paused");

    let resumed_val = dispatch_command(&state, "cast_sight_pause", json!({ "paused": false }))
        .await
        .expect("cast_sight_pause resume");
    assert_ne!(resumed_val["status"], "paused");

    let _ = dispatch_command(&state, "cast_sight_analyze_now", json!({}))
        .await
        .expect("cast_sight_analyze_now");
    let _ = dispatch_command(&state, "cast_sight_dismiss", json!({}))
        .await
        .expect("cast_sight_dismiss");
    let cleared_val = dispatch_command(&state, "cast_sight_clear", json!({}))
        .await
        .expect("cast_sight_clear");
    assert_eq!(cleared_val["lastAnalyzedSeq"], 0);

    let _ = dispatch_command(&state, "cast_stop", json!({}))
        .await
        .expect("cast_stop");
    assert_eq!(state.cast_sight.status().status, SightStatus::Idle);

    state.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&app_dir);
}

#[tokio::test]
async fn semantic_ocr_gating_skips_vlm_on_unchanged_ocr_and_fires_on_change() {
    init_test_env();
    let dir = temp_dir("semantic-gate");
    let (tx, _rx) = tokio::sync::broadcast::channel(128);
    let receiver = Arc::new(CastReceiver::new(dir.join("cast_snapshots"), tx.clone()));
    let engine = CastSightEngine::new(Arc::clone(&receiver), tx);
    let mock = MockAnalyzer::new(Duration::from_millis(0));
    mock.set_ocr_override(Some("2x + 4 = 10\n2x = 6\nx = 3"));
    engine.start(mock.clone()).await;

    // Frame #1: initial analysis always invokes Tier-1 VLM.
    let s1 = write_synthetic_snapshot_with_tile(&dir, 1, 64, 255);
    receiver.publish_settled_snapshot(s1);
    wait_for(Duration::from_secs(1), || {
        let st = engine.status();
        st.last_analyzed_seq == 1 && st.status == SightStatus::CaughtUp
    })
    .await;

    // Frame #2: minor visual jitter (change_score < 12, tile_max_delta < 18) with identical OCR (>0.95 Jaccard)
    // MUST skip Tier-1 VLM (`vlm_calls == 1`, `vlm_skipped_semantic >= 1`).
    let s2 = write_synthetic_snapshot_with_tile(&dir, 2, 8, 10);
    receiver.publish_settled_snapshot(s2);
    wait_for(Duration::from_secs(1), || {
        let st = engine.status();
        st.last_analyzed_seq == 2 && st.status == SightStatus::CaughtUp
    })
    .await;

    let st_after_skip = engine.status();
    assert_eq!(st_after_skip.vlm_calls, 1, "unchanged OCR should skip Tier-1 VLM");
    assert!(
        st_after_skip.vlm_skipped_semantic >= 1,
        "expected vlm_skipped_semantic >= 1, got {}",
        st_after_skip.vlm_skipped_semantic
    );
    assert_eq!(mock.analyzed_seqs(), vec![1]);
    assert_eq!(
        mock.calls.lock().unwrap()[0].ocr_text.as_deref(),
        Some("2x + 4 = 10\n2x = 6\nx = 3")
    );

    // Frame #3: OCR text changes (even with low visual score) -> MUST NOT skip VLM!
    mock.set_ocr_override(Some("2x - 4 = 10\n2x = 14\nx = 7"));
    let s3 = write_synthetic_snapshot_with_tile(&dir, 3, 7, 9);
    receiver.publish_settled_snapshot(s3);
    wait_for(Duration::from_secs(1), || {
        let st = engine.status();
        st.last_analyzed_seq == 3 && st.status == SightStatus::CaughtUp
    })
    .await;

    let st_after_change = engine.status();
    assert_eq!(st_after_change.vlm_calls, 2);
    assert_eq!(mock.analyzed_seqs(), vec![1, 3]);

    // Boundary checks on pure predicate (mutation-testable guardrails).
    assert!(should_skip_vlm_semantic(11, 17, Some("a b c d"), Some("a b c d")));
    assert!(!should_skip_vlm_semantic(12, 17, Some("a b c d"), Some("a b c d")));
    assert!(!should_skip_vlm_semantic(11, 18, Some("a b c d"), Some("a b c d")));
    assert!(!should_skip_vlm_semantic(5, 5, Some("x - 3 = 0"), Some("x + 3 = 0")));
    assert!((ocr_jaccard("a b c", "a b c") - 1.0).abs() < 1e-6);
    assert_eq!(ocr_jaccard("", ""), 0.0);

    engine.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

async fn spawn_header_capturing_local_engine_mock() -> (String, Arc<Mutex<Vec<(String, String)>>>, tokio::task::JoinHandle<()>) {
    spawn_local_engine_mock(r#"{"verdict":"on_track","headline":"Good step","feedback":"Your algebra looks clean.","observation":"Solved step 1."}"#).await
}

async fn spawn_local_engine_mock(reply: &'static str) -> (String, Arc<Mutex<Vec<(String, String)>>>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock local_engine");
    let addr = listener.local_addr().expect("mock local_engine addr");
    let captured: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_task = Arc::clone(&captured);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let cap = Arc::clone(&captured_task);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 64 * 1024];
                let mut total = 0usize;
                loop {
                    let Ok(n) = stream.read(&mut buf[total..]).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    total += n;
                    if let Some(pos) = buf[..total].windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..pos]).into_owned();
                        let content_len: usize = head
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.trim().eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        let body_start = pos + 4;
                        while total < body_start + content_len {
                            if total >= buf.len() {
                                buf.resize(buf.len() * 2, 0);
                            }
                            let Ok(m) = stream.read(&mut buf[total..]).await else {
                                return;
                            };
                            if m == 0 {
                                break;
                            }
                            total += m;
                        }
                        let mut priority = String::new();
                        let mut path = String::new();
                        for (idx, line) in head.lines().enumerate() {
                            if idx == 0 {
                                path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                            } else if let Some((k, v)) = line.split_once(':') {
                                if k.trim().eq_ignore_ascii_case(tutor::PRIORITY_HEADER) {
                                    priority = v.trim().to_string();
                                }
                            }
                        }
                        cap.lock().unwrap().push((path.clone(), priority));

                        if path.starts_with("/v1/models") {
                            let body = r#"{"data":[{"id":"mock-vlm"}]}"#;
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                        } else {
                            let sse = format!(
                                "data: {}\n\ndata: [DONE]\n\n",
                                json!({"choices": [{"delta": {"content": reply}}]})
                            );
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                sse.len(),
                                sse
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                        }
                        let _ = stream.shutdown().await;
                        return;
                    }
                }
            });
        }
    });

    (format!("http://{addr}"), captured, handle)
}

#[tokio::test]
async fn cast_sight_sends_background_priority_while_interactive_chat_sends_interactive() {
    init_test_env();
    let (mock_url, captured, server_handle) = spawn_header_capturing_local_engine_mock().await;

    // 1. Interactive chat client MUST send `interactive` in the priority header.
    let interactive_client = InklingClient::new(InklingClientConfig::new(
        mock_url.clone(),
        "test-key",
        "mock-vlm",
    ));
    interactive_client
        .stream_chat_completion(
            &[ChatCompletionMessage::user_text("Explain derivatives")],
            &[],
            &CancelToken::new(),
            |_| {},
        )
        .await
        .expect("interactive completion");

    // 2. Proactive `cast_sight` (`AppSightAnalyzer`) MUST send `background`.
    let app_dir = temp_dir("priority-app");
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: app_dir.clone(),
            extra_app_origins: Vec::new(),
            external_server_url: Some(mock_url.clone()),
            external_server_api_key: Some("test-key".to_string()),
            local_engine_binary_override: None,
        })
        .await
        .expect("init AppState"),
    );
    let _ = dispatch_command(
        &state,
        "update_settings",
        json!({ "offlineMode": true, "activeModel": "mock-vlm" }),
    )
    .await
    .expect("set activeModel");

    let snap = write_synthetic_snapshot_with_tile(&app_dir, 1, 64, 255);
    let image_bytes = std::fs::read(&snap.path).expect("read snap bytes");
    let analyzer = AppSightAnalyzer::new(Arc::downgrade(&state));
    let out = analyzer
        .analyze(
            SightAnalysisRequest {
                snapshot: snap,
                image_bytes,
                timeline: Vec::new(),
                ocr_text: Some("y = x^2".to_string()),
                recent_utterances: Vec::new(),
                language: "English".to_string(),
            },
            CancelToken::new(),
        )
        .await
        .expect("cast sight analyze via local_engine");
    assert_eq!(out.verdict, SightVerdict::OnTrack);

    let completion_priorities: Vec<String> = captured
        .lock()
        .unwrap()
        .iter()
        .filter(|(path, _)| path == "/v1/chat/completions")
        .map(|(_, prio)| prio.clone())
        .collect();
    assert_eq!(
        completion_priorities,
        vec!["interactive".to_string(), "background".to_string()],
        "interactive chat must send 'interactive' and cast_sight must send 'background'"
    );

    state.shutdown().await;
    server_handle.abort();
    let _ = std::fs::remove_dir_all(&app_dir);
}

#[tokio::test]
async fn audio_gate_vad_sensory_timeline_linkage_and_voice_screen_fusion() {
    init_test_env();
    // 1. AudioGate 650ms energy + ZCR VAD framing: speech vs silence.
    let mut gate = AudioGate::new();
    let sr = 16_000u32;
    let frame_samples = 1_600usize; // 100ms chunks
    let silence = vec![0.0f32; frame_samples];

    // Pure silence stays Silence.
    assert_eq!(
        gate.push(&AudioChunk {
            sample_rate_hz: sr,
            timestamp_ms: 0,
            samples: silence.clone(),
        }),
        AudioGateEvent::Silence
    );

    // 440 Hz sine wave (clear speech-band RMS & ZCR ~0.055) triggers SpeechActive.
    let speech: Vec<f32> = (0..frame_samples)
        .map(|i| {
            let t = i as f32 / sr as f32;
            0.25 * (2.0 * std::f32::consts::PI * 440.0 * t).sin()
        })
        .collect();
    for step in 0..3 {
        let ev = gate.push(&AudioChunk {
            sample_rate_hz: sr,
            timestamp_ms: 100 + step * 100,
            samples: speech.clone(),
        });
        assert!(
            matches!(ev, AudioGateEvent::SpeechActive { started_at_ms: 100, .. }),
            "expected SpeechActive for speech chunk, got {ev:?}"
        );
    }

    // 500ms of silence (< 650ms hang time) keeps speech active.
    for step in 0..5 {
        let ev = gate.push(&AudioChunk {
            sample_rate_hz: sr,
            timestamp_ms: 400 + step * 100,
            samples: silence.clone(),
        });
        assert!(
            matches!(ev, AudioGateEvent::SpeechActive { .. }),
            "silence under 650ms must not prematurely close utterance"
        );
    }

    // Crossing >= 650ms silence emits UtteranceComplete with exact speech boundaries.
    let completed = gate.push(&AudioChunk {
        sample_rate_hz: sr,
        timestamp_ms: 1_000,
        samples: silence.clone(),
    });
    match completed {
        AudioGateEvent::UtteranceComplete {
            started_at_ms,
            ended_at_ms,
            sample_rate_hz,
            samples,
        } => {
            assert_eq!(started_at_ms, 100);
            assert_eq!(ended_at_ms, 400);
            assert_eq!(sample_rate_hz, sr);
            assert!(!samples.is_empty());
        }
        other => panic!("expected UtteranceComplete after 650ms silence, got {other:?}"),
    }

    // 2. SensoryTimeline links AudioUtterance to concurrent snapshot_id & fuses into Sight prompt.
    let mut timeline = SensoryTimeline::new();
    timeline.push_beat(SightBeat {
        seq: 1,
        snapshot_id: Some("snap-42".to_string()),
        captured_at: 1_700_000_001,
        observation: "Learner wrote -2(x - 3) = -2x - 6".to_string(),
        verdict: SightVerdict::Misconception,
    });
    let utt = timeline.record_utterance(
        AUDIO_SOURCE_CAST_SENDER,
        "wait, why did that sign flip?",
        1_000,
        2_400,
        true,
        None,
    );
    assert_eq!(utt.linked_snapshot_id.as_deref(), Some("snap-42"));
    assert_eq!(utt.seq, 1);

    let dir = temp_dir("voice-fusion");
    let (tx, _rx) = tokio::sync::broadcast::channel(128);
    let receiver = Arc::new(CastReceiver::new(dir.join("cast_snapshots"), tx.clone()));
    let engine = CastSightEngine::new(Arc::clone(&receiver), tx);
    let mock = MockAnalyzer::new(Duration::from_millis(0));
    mock.set_ocr_override(Some("-2(x - 3) = -2x - 6"));
    engine.start(mock.clone()).await;

    // Publish settled snapshot #1, wait for initial Sight pass.
    let s1 = write_synthetic_snapshot_with_tile(&dir, 1, 64, 255);
    receiver.publish_settled_snapshot(s1);
    wait_for(Duration::from_secs(1), || engine.status().last_analyzed_seq == 1).await;

    // Speak a think-aloud question via CastReceiver::ingest_transcript (same path as POST /api/cast/transcript):
    // must link to "snap-1", wake Sight even with unchanged screen, and fuse voice + OCR in prompt!
    receiver
        .ingest_transcript(
            "Student iPad",
            AUDIO_SOURCE_CAST_SENDER,
            "wait, why did that sign flip?",
            true,
            10_000,
            11_500,
        )
        .expect("ingest transcript");

    wait_for(Duration::from_secs(2), || mock.calls.lock().unwrap().len() >= 2).await;

    let st = engine.status();
    assert_eq!(st.recent_utterances.len(), 1);
    assert_eq!(st.recent_utterances[0].linked_snapshot_id.as_deref(), Some("snap-1"));
    assert!(st.recent_utterances[0].text.contains("sign flip"));

    let fused_prompt = mock.calls.lock().unwrap()[1].prompt.clone();
    assert!(
        fused_prompt.contains("wait, why did that sign flip?"),
        "sight prompt must include recent spoken utterance: {fused_prompt}"
    );
    assert!(
        fused_prompt.contains("-2(x - 3) = -2x - 6"),
        "sight prompt must include Tier-0 OCR text: {fused_prompt}"
    );

    // 3. t=0 live frame fallback: clear disk snapshots while keeping live frame -> sight_snapshots_for_turn still returns immediately!
    receiver
        .ingest_frame("Student iPad", Some("image/png"), make_slide_bytes(99))
        .expect("ingest live frame");
    receiver.clear_snapshots();
    assert!(receiver.list_snapshots().is_empty());
    let fallback = receiver.sight_snapshots_for_turn(false);
    assert!(
        fallback.is_some(),
        "sight_snapshots_for_turn must fall back to latest live frame at t=0 / empty snapshots"
    );

    engine.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn missing_info_plist_key_in_test_binary_returns_unavailable_without_crashing() {
    let transcriber = PlatformAudioTranscriber::new();
    assert!(
        !transcriber.is_available(),
        "test binary has no Info.plist TCC usage keys, so speech availability must be false"
    );
    let res = transcriber
        .transcribe(vec![0.1, -0.1, 0.2, -0.2], 16_000, "en-US".to_string())
        .await;
    assert!(
        matches!(res, Err(AudioTranscriberError::Unavailable(_))),
        "missing Info.plist key must return AudioTranscriberError::Unavailable cleanly, got {res:?}"
    );
}

#[tokio::test]
async fn failing_analyzer_with_voice_utterance_runs_once_and_does_not_hot_loop() {
    init_test_env();
    let dir = temp_dir("voice-no-hotloop");
    let (tx, _rx) = tokio::sync::broadcast::channel(128);
    let receiver = Arc::new(CastReceiver::new(dir.join("cast_snapshots"), tx.clone()));
    let engine = CastSightEngine::new(Arc::clone(&receiver), tx);
    let mock = MockAnalyzer::new(Duration::from_millis(0));
    engine.start(mock.clone()).await;

    let s1 = write_synthetic_snapshot_with_tile(&dir, 1, 64, 255);
    receiver.publish_settled_snapshot(s1);
    wait_for(Duration::from_secs(1), || engine.status().last_analyzed_seq == 1).await;
    let baseline = mock.analyzed_seqs().len();

    mock.fail.store(true, Ordering::SeqCst);
    receiver
        .ingest_transcript("Student iPad", AUDIO_SOURCE_CAST_SENDER, "why is x three?", true, 10_000, 11_000)
        .expect("ingest transcript");
    wait_for(Duration::from_secs(2), || mock.analyzed_seqs().len() > baseline).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        mock.analyzed_seqs().len(),
        baseline + 1,
        "a failed voice-triggered analysis must run once, not spin"
    );

    // A newer utterance still triggers a fresh attempt.
    receiver
        .ingest_transcript("Student iPad", AUDIO_SOURCE_CAST_SENDER, "and now?", true, 12_000, 13_000)
        .expect("ingest transcript");
    wait_for(Duration::from_secs(2), || mock.analyzed_seqs().len() > baseline + 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(mock.analyzed_seqs().len(), baseline + 2);

    engine.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// Feeds a fixed model reply through the real parser and the real library persistence.
struct ScriptedReplyAnalyzer {
    reply: &'static str,
    app: AppSightAnalyzer,
}

impl SightAnalyzer for ScriptedReplyAnalyzer {
    fn extract_ocr<'a>(&'a self, _image_bytes: Vec<u8>) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { None })
    }

    fn persist_misconception(&self, note: &MisconceptionNote) -> Result<(), String> {
        self.app.persist_misconception(note)
    }

    fn persist_recap(&self, recap: &CastRecap) -> Result<(), String> {
        self.app.persist_recap(recap)
    }

    fn persist_recap_to_profile(
        &self,
        db: &db::DidactumDb,
        blobs: &Arc<content::BlobStore>,
        recap: &CastRecap,
    ) -> Result<(), String> {
        self.app.persist_recap_to_profile(db, blobs, recap)
    }

    fn analyze<'a>(
        &'a self,
        _req: SightAnalysisRequest,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<SightAnalysisOutput, SightAnalyzeError>> {
        Box::pin(async move { parse_sight_analysis_output(self.reply) })
    }
}

async fn read_sse_until(stream: &mut tokio::net::TcpStream, seen: &mut String, needle: &str) {
    let mut chunk = [0u8; 2048];
    tokio::time::timeout(Duration::from_secs(3), async {
        while !seen.contains(needle) {
            let n = stream.read(&mut chunk).await.expect("read sse");
            assert!(n > 0, "sse closed before {needle:?}: {seen}");
            seen.push_str(&String::from_utf8_lossy(&chunk[..n]));
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {needle:?} on sse: {seen}"));
}

#[tokio::test]
async fn misconception_reaches_the_casting_device_and_is_saved_once() {
    init_test_env();
    let app_dir = temp_dir("copilot");
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: app_dir.clone(),
            extra_app_origins: Vec::new(),
            external_server_url: None,
            external_server_api_key: None,
            local_engine_binary_override: None,
        })
        .await
        .expect("app state"),
    );
    let receiver = Arc::clone(&state.cast);
    let port = receiver.start(Some(0)).await.expect("start cast").port.expect("port");
    let token = receiver.status().session_token.expect("session token");
    let mut sse = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect sse");
    sse.write_all(
        format!("GET /api/cast/events?token={token} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes(),
    )
    .await
    .unwrap();
    let mut seen = String::new();
    read_sse_until(&mut sse, &mut seen, "event: deck").await;

    let engine = Arc::clone(&state.cast_sight);
    engine
        .start(Arc::new(ScriptedReplyAnalyzer {
            reply: r#"{"verdict":"misconception","headline":"Check the sign","feedback":"Look at step two.","observation":"Moved 3 across","topic":"Linear <Equations>","concept":"Moving terms","wrongBelief":"A term keeps its sign when it crosses","correction":"Its sign flips"}"#,
            app: AppSightAnalyzer::new(Arc::downgrade(&state)),
        }))
        .await;
    for seq in [1, 2] {
        receiver.publish_settled_snapshot(write_synthetic_snapshot_with_tile(&app_dir, seq, 64, 255));
        wait_for(Duration::from_secs(2), || engine.status().last_analyzed_seq == seq).await;
    }

    read_sse_until(&mut sse, &mut seen, "\"headline\":\"Check the sign\"").await;

    // The same mistake on the next frame adds no second record or hit.
    let saved = state.db().list_open_misconceptions(None).expect("list");
    assert_eq!(saved.len(), 1, "{saved:?}");
    assert_eq!(saved[0].hits, 1);
    assert_eq!(saved[0].wrong_belief, "A term keeps its sign when it crosses");
    let lesson = state.db().get_explainer(&saved[0].explainer_id).expect("lesson");
    assert_eq!(lesson.summary.title, "Linear <Equations>");
    let page = state
        .blobs()
        .read_explainer_file(&lesson.summary.id, lesson.summary.current_version, "index.html")
        .expect("lesson page");
    let page = String::from_utf8_lossy(&page.bytes);
    assert!(page.contains("Its sign flips") && !page.contains("<Equations>"), "{page}");

    let deck = cast_build_deck_prompt("iPad", 1, &[], &engine.sensory_observations(), None);
    assert!(deck.contains("A term keeps its sign when it crosses"), "{deck}");
    assert!(deck.contains("tempting choice"), "{deck}");

    seen.clear();
    engine.dismiss();
    read_sse_until(&mut sse, &mut seen, "event: coach_cue\ndata: null").await;

    engine.stop().await;
    receiver.stop().await;
    let _ = std::fs::remove_dir_all(&app_dir);
}

const RECAP_SIGHT_REPLY: &str = r#"{"verdict":"on_track","headline":"Nice start","feedback":"Both sides lose 3.","observation":"Solving x + 3 = 7","suggestedPrompt":"Why subtract 3?","topic":"Linear equations"}"#;

/// Casts one slide at a running app and waits for Teacher Sight to read it.
async fn cast_one_slide(external_server_url: Option<String>) -> (Arc<AppState>, PathBuf) {
    init_test_env();
    let app_dir = temp_dir("recap");
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: app_dir.clone(),
            extra_app_origins: Vec::new(),
            external_server_url,
            external_server_api_key: None,
            local_engine_binary_override: None,
        })
        .await
        .expect("app state"),
    );
    state.cast.start(Some(0)).await.expect("start cast");
    state
        .cast_sight
        .start(Arc::new(ScriptedReplyAnalyzer {
            reply: RECAP_SIGHT_REPLY,
            app: AppSightAnalyzer::new(Arc::downgrade(&state)),
        }))
        .await;
    state
        .cast
        .ingest_frame("iPad", Some("image/png"), make_slide_bytes(7))
        .expect("frame");
    wait_for(Duration::from_secs(5), || state.cast_sight.status().last_analyzed_seq > 0).await;
    (state, app_dir)
}

/// `(recap lessons, card fronts of the first)` in the active learner's Library.
fn recaps(state: &AppState) -> (Vec<String>, Vec<String>) {
    let db = state.db();
    let ids: Vec<String> = db
        .list_explainers(&Default::default())
        .expect("library")
        .into_iter()
        .filter(|e| e.tags.iter().any(|t| t == "cast-recap"))
        .map(|e| e.id)
        .collect();
    let fronts = ids.first().map_or_else(Vec::new, |id| {
        db.list_due_flashcards(Some(id), None)
            .expect("cards")
            .into_iter()
            .map(|c| c.front)
            .collect()
    });
    (ids, fronts)
}

#[tokio::test]
async fn cast_sight_stop_saves_one_recap_lesson_with_flashcards() {
    let (state, app_dir) = cast_one_slide(None).await;
    let mut events = state.event_tx.subscribe();

    dispatch_command(&state, "cast_stop", json!({})).await.expect("stop");
    dispatch_command(&state, "cast_stop", json!({})).await.expect("stop again");

    let (ids, fronts) = recaps(&state);
    assert_eq!(ids.len(), 1);
    assert_eq!(fronts, vec!["Why subtract 3?".to_string()]);
    let page = state
        .blobs()
        .read_explainer_file(&ids[0], 1, "index.html")
        .expect("recap page");
    let page = String::from_utf8_lossy(&page.bytes);
    assert!(page.contains("src=\"data:image/") && page.contains("Solving x + 3 = 7"), "{page}");
    let announced = std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
        matches!(event, AppEvent::LibraryChanged(change)
            if change.cast_recap && change.explainer_id.as_deref() == Some(ids[0].as_str()))
    });
    assert!(announced, "the app is told about the recap");
    state.shutdown().await;
    let _ = std::fs::remove_dir_all(&app_dir);
}

#[tokio::test]
async fn cast_sight_sender_disconnect_saves_a_recap_and_warm_local_engine_enriches_it() {
    let (mock_url, _, server) = spawn_local_engine_mock(
        r#"{"summary":"You isolated x.","cards":[{"front":"What is x?","back":"4"}]}"#,
    )
    .await;
    let (state, app_dir) = cast_one_slide(Some(mock_url)).await;
    dispatch_command(&state, "update_settings", json!({ "activeModel": "mock-vlm" }))
        .await
        .expect("set model");

    state.cast.handle_sender_disconnected();

    wait_for(Duration::from_secs(5), || recaps(&state).1.len() == 2).await;
    dispatch_command(&state, "cast_stop", json!({})).await.expect("stop");
    assert_eq!(recaps(&state).0.len(), 1);
    state.shutdown().await;
    server.abort();
    let _ = std::fs::remove_dir_all(&app_dir);
}

#[tokio::test]
async fn cast_sight_profile_switch_saves_the_recap_to_the_learner_being_left() {
    let (state, app_dir) = cast_one_slide(None).await;
    let first = state.profiles.list().active_profile_id;

    dispatch_command(&state, "profiles_create", json!({ "name": "Sam", "switchTo": true }))
        .await
        .expect("switch learner");
    assert!(recaps(&state).0.is_empty(), "the new learner gets none of it");
    state.switch_profile(&first).expect("switch back");

    assert_eq!(recaps(&state).0.len(), 1);
    state.shutdown().await;
    let _ = std::fs::remove_dir_all(&app_dir);
}
