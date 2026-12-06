use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use didactum_desktop_lib::cast::{
    CastReceiver, CastSnapshot, ENV_CAST_BIND, ENV_CAST_NO_DISCOVERY, MAJOR_SCENE_JUMP_BITS,
};
use didactum_desktop_lib::cast_sight::{
    parse_sight_analysis_output, BoxFuture, CastSightEngine, SightAnalysisOutput,
    SightAnalysisRequest, SightAnalyzeError, SightAnalyzer, SightBeat, SightStatus, SightVerdict,
    MAX_TIMELINE_BEATS,
};
use didactum_desktop_lib::commands::dispatch_command;
use didactum_desktop_lib::state::{AppState, AppStateConfig};
use serde_json::json;
use tokio::sync::Notify;
use tutor::CancelToken;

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
        path: path.display().to_string(),
        width: Some(32),
        height: Some(32),
    }
}

struct MockCall {
    seq: u64,
    timeline: Vec<SightBeat>,
}

struct MockAnalyzer {
    delay: Duration,
    calls: Mutex<Vec<MockCall>>,
    cancelled_seqs: Mutex<Vec<u64>>,
    started_notify: Notify,
    yield_flag: AtomicBool,
    in_flight: AtomicUsize,
    max_concurrent: AtomicUsize,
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
        })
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

    fn analyze<'a>(
        &'a self,
        req: SightAnalysisRequest,
        cancel: CancelToken,
    ) -> BoxFuture<'a, Result<SightAnalysisOutput, SightAnalyzeError>> {
        Box::pin(async move {
            let current = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_concurrent.fetch_max(current, Ordering::SeqCst);

            let seq = req.snapshot.seq;
            self.calls.lock().unwrap().push(MockCall {
                seq,
                timeline: req.timeline.clone(),
            });
            self.started_notify.notify_waiters();

            let outcome = if !self.delay.is_zero() {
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

    // 3. Full AppState dispatch commands + Strict Offline Mode (no oMLX running, offline_mode=true).
    let app_dir = temp_dir("offline-app");
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: app_dir.clone(),
            extra_app_origins: Vec::new(),
            external_omlx_url: None,
            external_omlx_api_key: None,
            omlx_binary_override: None,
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

    // Ingest a frame; with no oMLX running in Strict Offline Mode, engine must NOT touch cloud
    // CLIs and must transition cleanly to `offline_unavailable`.
    state
        .cast
        .ingest_frame("Test iPad", Some("image/png"), make_slide_bytes(77))
        .expect("ingest frame");

    wait_for(Duration::from_secs(2), || {
        let st = state.cast_sight.status();
        // Either offline_unavailable (when no oMLX is auto-discovered on host) or caught_up/error
        // if a local oMLX server happened to be running on the developer's Mac.
        st.status == SightStatus::OfflineUnavailable
            || (state.omlx.base_url().is_some()
                && matches!(st.status, SightStatus::CaughtUp | SightStatus::Error))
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
