//! What this Mac is, how fast the local model really runs on it, and which models suit it.
//!
//! The figures come from the replies the person asked for, never from a test run of our own.
//! They stay on the Mac unless the brand names an `api_base` *and* the person turned reports
//! on; then one measurement is sent for each app version. No identifiers, no paths, nothing
//! typed, and a model only by its published name.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use protocol::{ApiError, HardwareProfile};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::Notify;
use tutor::InferenceSample;

use crate::state::AppState;
use crate::telemetry::Consent;

const SETTING_SENT_VERSION: &str = "benchmark_sent_version";
const POST_TIMEOUT: Duration = Duration::from_secs(10);
/// A shorter reply says little about speed.
const MIN_TOKENS: u64 = 32;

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
    pub tier: String,
    /// Display names of the local models that suit this Mac.
    pub recommended_models: Vec<String>,
    /// `None` until the local model has answered.
    pub measured: Option<Measured>,
}

#[derive(Default)]
pub struct Bench {
    last: Mutex<Option<Measured>>,
    /// The engine process and its disk counter at the end of the last reply.
    disk: Mutex<Option<(u32, u64)>>,
    ready: Notify,
}

impl Bench {
    /// Look again at whether there is something to send.
    pub fn wake(&self) {
        self.ready.notify_one();
    }

    /// Take the figures of a reply that came from the engine on this Mac.
    pub fn observe(&self, state: &AppState, model: &str, sample: &InferenceSample) {
        // An engine elsewhere says nothing about this Mac.
        let Some((_, pid)) = state.local_engine.process_ids() else {
            return;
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
        let version = state.local_engine.status().local_engine_version;
        if let Some(measured) = measure(model, version, sample, counter.saturating_sub(before)) {
            *self.last.lock().unwrap_or_else(PoisonError::into_inner) = Some(measured);
            self.wake();
        }
    }

    fn last(&self) -> Option<Measured> {
        self.last.lock().unwrap_or_else(PoisonError::into_inner).clone()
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
        let recommended = local_engine::model_catalog(&hardware, &state.models_dir)
            .into_iter()
            .filter(|m| m.recommended_for_host)
            .map(|m| m.display_name)
            .collect();
        report(&hardware, recommended, state.bench.last())
    })
    .await
    .map_err(|e| ApiError::internal(format!("hardware probe failed: {e}")))
}

fn report(hardware: &HardwareProfile, recommended_models: Vec<String>, measured: Option<Measured>) -> HardwareReport {
    let (chip, gpu_cores) = crate::telemetry::chip_and_cores();
    HardwareReport {
        chip: chip.clone().unwrap_or_default(),
        gpu_cores: *gpu_cores,
        arch: hardware.arch.clone(),
        macos_version: hardware.macos_version.clone(),
        ram_gb: hardware.total_ram_gb.round() as u32,
        tier: hardware.tier.clone(),
        recommended_models,
        measured,
    }
}

/// Where to send the report and what, or `None` when it must stay here or holds no measurement.
fn submission(api_base: &str, consent: Consent, sent: Option<&str>, report: &HardwareReport) -> Option<(String, Value)> {
    let base = api_base.trim_end_matches('/');
    let version = env!("CARGO_PKG_VERSION");
    if base.is_empty() || !consent.enabled || consent.offline_mode || sent == Some(version) {
        return None;
    }
    let measured = report.measured.as_ref()?;
    let body = json!({
        "chip": report.chip,
        "gpuCores": report.gpu_cores,
        "arch": report.arch,
        "macosVersion": report.macos_version,
        "ramGb": report.ram_gb,
        "tier": report.tier,
        "appVersion": version,
        "engineVersion": measured.engine_version,
        "activeModel": measured.active_model,
        "decodeTokS": measured.decode_tok_s,
        "promptTokS": measured.prompt_tok_s,
        "ttftMs": measured.ttft_ms,
        "ssdWritesBytes": measured.ssd_writes_bytes,
    });
    Some((format!("{base}/v1/benchmarks"), body))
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
        let Some((url, body)) = submission(protocol::product::API_BASE, consent, sent, &report) else {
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
    fn nothing_is_sent_without_a_server_consent_and_a_real_measurement() {
        let measured = measure("Qwen3.5-9B-MLX-4bit", None, &sample(200), 0);
        assert_eq!(measured.as_ref().map(|m| m.active_model.as_str()), Some("mlx-community/Qwen3.5-9B-MLX-4bit"));
        // A short reply measures nothing, and a person's own folder name is never sent.
        assert_eq!(measure("Qwen3.5-9B-MLX-4bit", None, &sample(4), 0), None);
        assert_eq!(measure("my-private-model", None, &sample(200), 0), None);

        let hardware = local_engine::classify_hardware("arm64", "27.0", 32 << 30, None, 0);
        let report = report(&hardware, vec!["A model".into()], measured);
        let yes = Consent { enabled: true, offline_mode: false };
        let base = "https://api.example.test/";
        let (url, body) = submission(base, yes, None, &report).unwrap();
        assert_eq!(url, "https://api.example.test/v1/benchmarks");
        assert_eq!((&body["decodeTokS"], &body["ssdWritesBytes"]), (&json!(61.5), &json!(0)));
        // Exactly these facts leave the Mac.
        let mut keys: Vec<&String> = body.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "activeModel", "appVersion", "arch", "chip", "decodeTokS", "engineVersion", "gpuCores", "macosVersion",
                "promptTokS", "ramGb", "ssdWritesBytes", "tier", "ttftMs"
            ]
        );

        assert!(submission("", yes, None, &report).is_none());
        for no in [Consent { enabled: false, ..yes }, Consent { offline_mode: true, ..yes }] {
            assert!(submission(base, no, None, &report).is_none());
        }
        assert!(submission(base, yes, Some(env!("CARGO_PKG_VERSION")), &report).is_none());
        assert!(submission(base, yes, None, &HardwareReport { measured: None, ..report }).is_none());
    }
}
