//! What this Mac is, how fast the local model really runs on it, and which models suit it.
//!
//! The figures come from the replies the person asked for, never from a test run of our own.
//! They stay on the Mac unless the brand names an `api_base` *and* the person turned reports
//! on; then one measurement is sent for each app version. No serial number, no paths, nothing
//! typed, a model only by its published name, and the Mac by a random name of its own.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use local_engine::Advice;
use protocol::{ApiError, HardwareProfile};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::Notify;
use tutor::InferenceSample;

use crate::device_id::{self, device_id};
use crate::state::AppState;
use crate::telemetry::Consent;

/// How long the brand's server may take to recommend a model.
const ADVICE_TIMEOUT: Duration = Duration::from_secs(5);
const ADVICE_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
const ADVICE_RETRY: Duration = Duration::from_secs(30 * 60);
const SETTING_SENT_VERSION: &str = "benchmark_sent_version";
/// Tokens a second of this Mac's last replies, by published model. Never leaves it.
const SETTING_OWN_SPEED: &str = "own_speed";
/// The same of connected servers, by address and model. Never leaves this Mac either.
const SETTING_SERVED_SPEED: &str = "served_speed";
/// The median of so few replies follows a new engine within a day.
const OWN_SPEEDS_KEPT: usize = 5;
const POST_TIMEOUT: Duration = Duration::from_secs(10);
/// A shorter reply says little about speed.
const MIN_TOKENS: u64 = 32;
/// Nor does one that arrived in less time than this, all at once.
const MIN_SPAN_MS: u64 = 50;

/// One reply of the local model, measured.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Measured {
    pub active_model: String,
    pub engine_version: Option<String>,
    pub decode_tok_s: f64,
    pub prompt_tok_s: f64,
    pub ttft_ms: u64,
    /// What the engine wrote to disk from the end of the reply before to the end of this one.
    /// The engine runs with `--no-ssd-cache`, so this should be zero.
    pub ssd_writes_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareReport {
    pub chip: String,
    pub gpu_cores: Option<u64>,
    pub arch: String,
    pub macos_version: String,
    pub ram_gb: u32,
    /// GB/s a model gets from this Mac's memory while it writes.
    pub dram_bw_gbs: Option<f64>,
    pub tier: String,
    /// Display names of the local models that suit this Mac.
    pub recommended_models: Vec<String>,
    /// `None` until the local model has answered.
    pub measured: Option<Measured>,
    /// What the engine wrote to disk while it was probed, where that was watched.
    pub probe_writes_bytes: Option<u64>,
}

#[derive(Default)]
pub struct Bench {
    last: Mutex<Option<Measured>>,
    /// The engine process and its disk counter at the end of the last reply.
    disk: Mutex<Option<(u32, u64)>>,
    ready: Notify,
    probed: tokio::sync::Mutex<Option<local_engine::hardware::Probed>>,
}

impl Bench {
    /// Look again at whether there is something to send.
    pub fn wake(&self) {
        self.ready.notify_one();
    }

    /// Take the figures of a reply that came from the engine on this Mac.
    pub fn observe(&self, state: &AppState, model: &str, sample: &InferenceSample) {
        // An engine elsewhere says nothing about this Mac, only about itself.
        let Some((_, pid)) = state.local_engine.process_ids() else {
            return remember_served(state, model, sample);
        };
        if state.resolve_active_model().is_none_or(|active| active != model) {
            return;
        }
        let Some(counter) = local_engine::hardware::disk_bytes_written(pid) else {
            return;
        };
        let before = self
            .disk
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace((pid, counter))
            .filter(|(last, _)| *last == pid);
        let Some((_, before)) = before else {
            return;
        };
        let version = state.local_engine.engine_version();
        if let Some(measured) = measure(model, version, sample, counter.saturating_sub(before)) {
            remember_speed(state, &measured);
            *self.last.lock().unwrap_or_else(PoisonError::into_inner) = Some(measured);
            self.wake();
        }
    }

    fn last(&self) -> Option<Measured> {
        self.last.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// Add a speed to what is kept and give the median of each model.
fn own_speeds(kept: &mut Value, new: Option<(&str, f64)>) -> Vec<(String, f64)> {
    if !kept.is_object() {
        *kept = json!({});
    }
    if let Some((model, speed)) = new {
        let mut list = kept[model].as_array().cloned().unwrap_or_default();
        list.push(json!(speed));
        let extra = list.len().saturating_sub(OWN_SPEEDS_KEPT);
        kept[model] = json!(list[extra..]);
    }
    let median = |list: &Value| {
        let mut speeds: Vec<f64> = list.as_array()?.iter().filter_map(Value::as_f64).collect();
        speeds.sort_by(f64::total_cmp);
        speeds.get(speeds.len() / 2).copied()
    };
    kept.as_object()
        .into_iter()
        .flatten()
        .filter_map(|(model, list)| Some((model.clone(), median(list)?)))
        .collect()
}

fn remember_speed(state: &AppState, measured: &Measured) {
    let mut kept = state.machine_db.get_setting(SETTING_OWN_SPEED).ok().flatten().unwrap_or_default();
    let own = own_speeds(&mut kept, Some((&measured.active_model, measured.decode_tok_s)));
    if let Err(error) = state.machine_db.set_setting(SETTING_OWN_SPEED, &kept) {
        tracing::info!(%error, "could not keep the model's speed");
    }
    state.local_engine.update_pace(|pace| pace.own = own);
}

/// Keep how fast the connected server wrote this reply.
fn remember_served(state: &AppState, model: &str, sample: &InferenceSample) {
    if !state.local_engine.is_external() || state.resolve_active_model().is_none_or(|active| active != model) {
        return;
    }
    let (Some(address), Some(speed)) = (state.local_engine.base_url(), served_speed(sample)) else {
        return;
    };
    let mut kept = state.machine_db.get_setting(SETTING_SERVED_SPEED).ok().flatten().unwrap_or_default();
    let speeds = own_speeds(&mut kept, Some((&format!("{address} {model}"), speed)));
    if let Err(error) = state.machine_db.set_setting(SETTING_SERVED_SPEED, &kept) {
        tracing::info!(%error, "could not keep the server's speed");
    }
    state.local_engine.update_pace(|pace| pace.served = by_server(speeds));
}

/// The reply's speed, when it was long enough to tell: what the server says of it, else its
/// tokens over the time they took to arrive. Few servers but our own say.
fn served_speed(sample: &InferenceSample) -> Option<f64> {
    let usage = sample.usage.as_ref()?;
    let tokens = usage.completion_tokens.filter(|n| *n >= MIN_TOKENS)?;
    usage.generation_tokens_per_second.filter(|v| v.is_finite() && *v > 0.0).or_else(|| {
        let timing = &sample.timing;
        // The first token starts the clock. A reply that came in one piece took the whole wait.
        let written = timing.ttft_ms.map(|first| timing.total_ms.saturating_sub(first)).filter(|ms| *ms > MIN_SPAN_MS);
        let (tokens, ms) = written.map_or((tokens, timing.total_ms), |ms| (tokens - 1, ms));
        (ms > MIN_SPAN_MS).then_some(tokens as f64 * 1000.0 / ms as f64)
    })
}

fn by_server(speeds: Vec<(String, f64)>) -> Vec<(String, String, f64)> {
    let split = |(key, speed): (String, f64)| {
        let (address, model) = key.split_once(' ')?;
        Some((address.to_string(), model.to_string(), speed))
    };
    speeds.into_iter().filter_map(split).collect()
}

/// What was measured in earlier sessions, for the grades on the model cards.
pub fn recall_speeds(state: &AppState) {
    if let Ok(Some(mut kept)) = state.machine_db.get_setting(SETTING_SERVED_SPEED) {
        let served = by_server(own_speeds(&mut kept, None));
        state.local_engine.update_pace(|pace| pace.served = served);
    }
    if let Ok(Some(mut kept)) = state.machine_db.get_setting(SETTING_OWN_SPEED) {
        let own = own_speeds(&mut kept, None);
        state.local_engine.update_pace(|pace| pace.own = own);
    }
}

/// The figures of one reply, when the engine gave all of them and the reply was long enough.
fn measure(model: &str, engine_version: Option<String>, sample: &InferenceSample, written: u64) -> Option<Measured> {
    let usage = sample.usage.as_ref()?;
    let rate = |value: Option<f64>| value.filter(|v| v.is_finite() && *v > 0.0);
    // Loading the model is not part of answering.
    let cold = usage.model_load_duration.is_some_and(|s| s > 0.0);
    (!cold && usage.completion_tokens? >= MIN_TOKENS).then_some(())?;
    Some(Measured {
        active_model: local_engine::published_model(model)?.to_string(),
        engine_version,
        decode_tok_s: rate(usage.generation_tokens_per_second)?,
        prompt_tok_s: rate(usage.prompt_tokens_per_second)?,
        ttft_ms: sample.timing.ttft_ms?,
        ssd_writes_bytes: written,
    })
}

pub async fn probe(state: &Arc<AppState>) -> Result<HardwareReport, ApiError> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let hardware = state.local_engine.status().hardware;
        let recommended = state
            .local_engine
            .catalog()
            .into_iter()
            .filter(|m| m.recommended_for_host)
            .map(|m| m.display_name)
            .collect();
        let dram_bw_gbs = state.local_engine.pace().gpu.dram_bw_gbs();
        report(&hardware, dram_bw_gbs, recommended, state.bench.last())
    })
    .await
    .map_err(|e| ApiError::internal(format!("hardware probe failed: {e}")))
}

fn report(
    hardware: &HardwareProfile,
    dram_bw_gbs: Option<f64>,
    recommended_models: Vec<String>,
    measured: Option<Measured>,
) -> HardwareReport {
    let (chip, gpu_cores) = crate::telemetry::chip_and_cores();
    HardwareReport {
        chip: chip.clone().unwrap_or_default(),
        gpu_cores: *gpu_cores,
        arch: hardware.arch.clone(),
        macos_version: hardware.macos_version.clone(),
        ram_gb: hardware.total_ram_gb.round() as u32,
        dram_bw_gbs,
        tier: hardware.tier.clone(),
        recommended_models,
        measured,
        probe_writes_bytes: None,
    }
}

/// Where to send the report and what, or `None` when it must stay here or is not whole: a run
/// with a figure missing stands for no kind of Mac.
fn submission(
    api_base: &str,
    consent: Consent,
    sent: Option<&str>,
    device_id: &str,
    report: &HardwareReport,
) -> Option<(String, Value)> {
    let base = api_base.trim_end_matches('/');
    if base.is_empty() || !consent.may_send() || sent == Some(env!("CARGO_PKG_VERSION")) {
        return None;
    }
    let measured = report.measured.as_ref()?;
    let body = json!({
        "deviceId": device_id,
        "chip": report.chip,
        "gpuCores": report.gpu_cores?,
        "ramGb": report.ram_gb,
        "macosVersion": report.macos_version,
        "engineVersion": measured.engine_version.as_ref()?,
        "dramBwGbs": report.dram_bw_gbs?,
        "activeModel": measured.active_model,
        "promptTokS": measured.prompt_tok_s,
        "decodeTokS": measured.decode_tok_s,
        "ttftMs": measured.ttft_ms,
        "ssdWritesBytes": measured.ssd_writes_bytes,
    });
    Some((format!("{base}/v1/benchmarks/submit"), body))
}

/// Ask the engine once how fast this Mac's memory is, if the engine here is the app's own.
pub async fn probe_bandwidth(state: &AppState) {
    let Some(binary) = state.local_engine.status().binary_path else {
        return;
    };
    // Two probes at once would each find half a Mac.
    let mut probed = state.bench.probed.lock().await;
    if probed.is_some() {
        return;
    }
    *probed = local_engine::hardware::probe_bandwidth(Path::new(&binary)).await;
    if let Some(found) = *probed {
        state.local_engine.update_pace(|pace| pace.gpu.probed_gb_s = Some(found.gb_s));
    }
}

/// The report once this Mac has been probed: what the first run waits for.
pub async fn tune(state: &Arc<AppState>) -> Result<HardwareReport, ApiError> {
    probe_bandwidth(state).await;
    let mut report = probe(state).await?;
    report.probe_writes_bytes = state.bench.probed.lock().await.and_then(|found| found.ssd_writes_bytes);
    Ok(report)
}

/// Where the brand's server recommends models for this Mac.
fn advice_url(api_base: &str, offline: bool, chip: &str, gpu_cores: Option<u64>, ram_gb: u32) -> Option<String> {
    let base = api_base.trim_end_matches('/');
    let chip = local_engine::hardware::chip_slug(chip);
    if base.is_empty() || offline || chip.is_empty() {
        return None;
    }
    let cores = gpu_cores.map(|n| format!("&gpu_cores={n}")).unwrap_or_default();
    Some(format!("{base}/v1/recommendations?chip={chip}{cores}&ram_gb={ram_gb}"))
}

/// Keep the server's advice at hand. Without it the Mac's own calculation stands.
pub async fn follow_advice(state: Arc<AppState>) {
    if protocol::product::API_BASE.is_empty() {
        return;
    }
    loop {
        let offline = Consent::read(&state.machine_db).offline_mode;
        let gpu = state.local_engine.pace().gpu;
        let ram_gb = state.local_engine.status().hardware.total_ram_gb.round() as u32;
        let mut advice = None;
        if let Some(url) = advice_url(protocol::product::API_BASE, offline, &gpu.chip, gpu.gpu_cores, ram_gb) {
            let asked = tokio::time::timeout(ADVICE_TIMEOUT, local_engine::remote::fetch_json(&url, false)).await;
            advice = asked.ok().and_then(Result::ok).and_then(|answer| Advice::parse(&answer));
        }
        let wait = if advice.is_some() { ADVICE_EVERY } else { ADVICE_RETRY };
        if advice.is_some() {
            state.local_engine.update_pace(|pace| pace.advice = advice);
        }
        tokio::time::sleep(wait).await;
    }
}

/// Send one measurement for this version, once there is one and the person has turned reports
/// on. A failure waits for the next measurement.
pub async fn submit_in_background(state: Arc<AppState>) {
    if protocol::product::API_BASE.is_empty() {
        return;
    }
    loop {
        state.bench.ready.notified().await;
        let Ok(report) = probe(&state).await else {
            continue;
        };
        let sent = state.machine_db.get_setting(SETTING_SENT_VERSION).ok().flatten();
        let consent = Consent::read(&state.machine_db);
        let sent = sent.as_ref().and_then(Value::as_str);
        let Ok(device) = device_id(&state.machine_db, device_id::BENCHMARK) else {
            continue;
        };
        let Some((url, body)) = submission(protocol::product::API_BASE, consent, sent, &device, &report) else {
            continue;
        };
        match local_engine::post_json(&url, body, POST_TIMEOUT).await {
            Ok(outcome) if (200..300).contains(&outcome.status) => {
                let version = Value::from(env!("CARGO_PKG_VERSION"));
                if let Err(error) = state.machine_db.set_setting(SETTING_SENT_VERSION, &version) {
                    tracing::info!(%error, "could not record the benchmark as sent");
                }
                return;
            }
            Ok(outcome) => tracing::info!(status = outcome.status, "benchmark not accepted"),
            Err(error) => tracing::info!(%error, "benchmark not sent"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutor::StreamUsage;

    fn sample(tokens: u64) -> InferenceSample {
        let usage = StreamUsage {
            completion_tokens: Some(tokens),
            prompt_tokens_per_second: Some(900.0),
            generation_tokens_per_second: Some(61.5),
            ..Default::default()
        };
        let mut sample = InferenceSample { usage: Some(usage), ..Default::default() };
        sample.timing.ttft_ms = Some(180);
        sample
    }

    #[test]
    fn a_models_own_speed_is_the_median_of_its_last_replies() {
        let mut kept = Value::Null;
        for speed in [900.0, 60.0, 61.0, 20.0, 62.0, 63.0] {
            own_speeds(&mut kept, Some(("org/a", speed)));
        }
        // The first has gone, and one slow reply does not decide.
        assert_eq!(own_speeds(&mut kept, Some(("org/b", 9.5))), [("org/a".into(), 61.0), ("org/b".into(), 9.5)]);
        assert!(own_speeds(&mut json!("damaged"), None).is_empty());
    }

    /// A reply of a server that counts its tokens and does not say how fast it wrote them.
    fn untimed(tokens: u64, ttft_ms: Option<u64>, total_ms: u64) -> InferenceSample {
        let mut sample = sample(tokens);
        sample.usage.as_mut().unwrap().generation_tokens_per_second = None;
        sample.timing.ttft_ms = ttft_ms;
        sample.timing.total_ms = total_ms;
        sample
    }

    #[test]
    fn a_server_that_does_not_say_its_speed_is_timed() {
        // Its own figure wins over the clock.
        let mut told = sample(200);
        told.timing.total_ms = 100_000;
        assert_eq!(served_speed(&told), Some(61.5));
        // 200 tokens after the first, in 4 s.
        assert_eq!(served_speed(&untimed(201, Some(1_000), 5_000)), Some(50.0));
        // No first token seen, or everything at once: over the whole wait.
        assert_eq!(served_speed(&untimed(200, None, 5_000)), Some(40.0));
        assert_eq!(served_speed(&untimed(200, Some(4_990), 5_000)), Some(40.0));
        // Too short, or no time at all.
        assert_eq!(served_speed(&untimed(4, Some(1_000), 5_000)), None);
        assert_eq!(served_speed(&untimed(200, Some(0), 0)), None);
        assert_eq!(served_speed(&InferenceSample::default()), None);
    }

    #[tokio::test]
    async fn a_connected_servers_speed_is_kept_as_its_own_and_recalled() {
        let dir = tempfile::tempdir().unwrap();
        let url = "http://127.0.0.1:9";
        let open = || async {
            let config = crate::state::AppStateConfig {
                data_dir: dir.path().to_path_buf(),
                extra_app_origins: Vec::new(),
                // Discard port: no model server.
                external_server_url: Some(url.into()),
                external_server_api_key: None,
                local_engine_binary_override: None,
            };
            AppState::init(config).await.unwrap()
        };
        let state = open().await;
        let args = json!({ "activeModel": "qwen3:8b" });
        let state = Arc::new(state);
        crate::commands::dispatch_command(&state, "update_settings", args).await.unwrap();
        state.bench.observe(&state, "another", &untimed(201, Some(1_000), 5_000));
        assert!(state.local_engine.pace().served.is_empty(), "a model that is not the one at work");
        state.bench.observe(&state, "qwen3:8b", &untimed(201, Some(1_000), 5_000));
        let served = [(url.to_string(), "qwen3:8b".to_string(), 50.0)];
        assert_eq!(state.local_engine.pace().served, served);
        assert!(state.local_engine.pace().own.is_empty(), "nothing is said of this Mac");
        state.shutdown().await;
        drop(state);

        let state = open().await;
        assert!(state.local_engine.pace().served.is_empty());
        recall_speeds(&state);
        assert_eq!(state.local_engine.pace().served, served);
        state.shutdown().await;
    }

    #[test]
    fn nothing_is_sent_without_a_server_consent_and_a_real_measurement() {
        let measured = measure("Qwen3.5-9B-MLX-4bit", Some("0.2.3".into()), &sample(200), 0);
        assert_eq!(measured.as_ref().map(|m| m.active_model.as_str()), Some("mlx-community/Qwen3.5-9B-MLX-4bit"));
        // A short reply measures nothing, and a person's own folder name is never sent.
        assert_eq!(measure("Qwen3.5-9B-MLX-4bit", None, &sample(4), 0), None);
        assert_eq!(measure("my-private-model", None, &sample(200), 0), None);

        let hardware = local_engine::classify_hardware("arm64", "27.0", 32 << 30, None, 0);
        let report = HardwareReport {
            chip: "Apple M4 Pro".into(),
            gpu_cores: Some(20),
            ..report(&hardware, Some(218.4), vec!["A model".into()], measured)
        };
        let yes = Consent { enabled: true, offline_mode: false };
        let base = "https://api.example.test/";
        let (url, body) = submission(base, yes, None, "a1b2", &report).unwrap();
        assert_eq!(url, "https://api.example.test/v1/benchmarks/submit");
        // Exactly these facts leave the Mac.
        assert_eq!(
            body,
            json!({
                "deviceId": "a1b2", "chip": "Apple M4 Pro", "gpuCores": 20, "ramGb": 32, "macosVersion": "27.0",
                "engineVersion": "0.2.3", "dramBwGbs": 218.4, "activeModel": "mlx-community/Qwen3.5-9B-MLX-4bit",
                "promptTokS": 900.0, "decodeTokS": 61.5, "ttftMs": 180, "ssdWritesBytes": 0
            })
        );

        assert!(submission("", yes, None, "a1b2", &report).is_none());
        for no in [Consent { enabled: false, ..yes }, Consent { offline_mode: true, ..yes }] {
            assert!(submission(base, no, None, "a1b2", &report).is_none());
        }
        assert!(submission(base, yes, Some(env!("CARGO_PKG_VERSION")), "a1b2", &report).is_none());
        assert!(submission(base, yes, None, "a1b2", &HardwareReport { measured: None, ..report }).is_none());

        let advice = |base, offline| advice_url(base, offline, "Apple M4 Pro", Some(20), 48);
        let asked = "https://api.example.test/v1/recommendations?chip=m4-pro&gpu_cores=20&ram_gb=48";
        assert_eq!(advice(base, false).as_deref(), Some(asked));
        assert!(advice(base, true).is_none() && advice("", false).is_none());
    }
}
