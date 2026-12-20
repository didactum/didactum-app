//! Physical acoustics & synthesis engine powered by `fundsp 0.23.0`.
//!
//! Provides bandlimited oscillators, Karplus-Strong plucked strings (`impulse() >> pluck`),
//! FM chimes, 2–4 ms bandpass haptic clicks (MacBook Neo fallback), continuous pitch glides
//! (`sound rise|fall`), additive partials, acoustic beats, continuous Doppler shift,
//! continuous slope/value sonification, and sample-accurate event mixing with a deterministic
//! soft-clip limiter.

use fundsp::prelude32::{
    bandpass_hz, dc, envelope, impulse, lowpass_hz, noise, pluck, saw_hz, sine, sine_hz,
    square_hz, triangle_hz, AudioUnit, U1,
};
use serde::{Deserialize, Serialize};

use crate::tidal::ScheduledEvent;

/// Supported synthesis voices for Living Sheet acoustic events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[derive(Default)]
pub enum VoiceKind {
    /// Pure sine wave with smooth click-free ASR envelope.
    #[default]
    Sine,
    /// Bandlimited triangle wave with smooth ASR envelope.
    Triangle,
    /// Bandlimited square wave with smooth ASR envelope.
    Square,
    /// Bandlimited sawtooth wave routed through a resonant lowpass SVF (`saw_hz >> lowpass_hz`).
    SawLp {
        /// Optional fixed cutoff frequency in Hz; defaults to `4 * fundamental` clamped to Nyquist.
        cutoff_hz: Option<f32>,
        /// Filter resonance Q factor (clamped to `[0.5, 10.0]`).
        q: f32,
    },
    /// Karplus-Strong physical plucked string (`impulse() >> pluck`).
    KarplusPluck,
    /// Chowning FM metallic bell (carrier + inharmonic modulator with decaying index).
    FmBell,
    /// Short 2–4 ms bandpass-filtered transient click (haptic fallback when Force Touch is absent).
    HapticClick,
    /// Continuous exponential pitch sweep from `event.hz` to `end_hz` (`sound rise|fall`).
    Glide {
        /// Target end frequency in Hz.
        end_hz: f64,
    },
}

/// Deterministic soft-clip limiter: transparent below `0.85`, smooth `tanh` compression
/// bounding all outputs strictly within `(-1.0, 1.0)` and sanitizing non-finite values to `0.0`.
#[inline]
pub fn soft_clip(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    const KNEE: f32 = 0.85;
    const HEADROOM: f32 = 0.13; // asymptotes to 0.85 + 0.13 = 0.98
    let ax = x.abs();
    if ax <= KNEE {
        x
    } else {
        let excess = (ax - KNEE) / HEADROOM;
        x.signum() * (KNEE + HEADROOM * excess.tanh())
    }
}

/// Sanitize and clamp a frequency to a safe audible range below Nyquist.
#[inline]
fn safe_hz(hz: f64, sample_rate: u32) -> f32 {
    let nyquist = (sample_rate as f64) * 0.45;
    if !hz.is_finite() || hz <= 0.0 {
        440.0_f64.min(nyquist).max(20.0) as f32
    } else {
        hz.clamp(20.0, nyquist.max(20.0)) as f32
    }
}

/// Smooth cosine-tapered attack/release envelope preventing boundary clicks.
#[inline]
fn asr_gain(t: f32, dur_s: f32, attack_s: f32, release_s: f32) -> f32 {
    if dur_s <= 0.0 || t < 0.0 || t >= dur_s {
        return 0.0;
    }
    let att = attack_s.min(dur_s * 0.45);
    let rel = release_s.min(dur_s * 0.45);
    let mut g = 1.0_f32;
    if att > 0.0 && t < att {
        let u = t / att;
        g *= 0.5 - 0.5 * (std::f32::consts::PI * u).cos();
    }
    let rem = dur_s - t;
    if rel > 0.0 && rem < rel {
        let u = rem / rel;
        g *= 0.5 - 0.5 * (std::f32::consts::PI * u).cos();
    }
    g
}

/// Render a single `ScheduledEvent` into mono `f32` PCM samples using `fundsp 0.23.0`.
pub fn render_voice_pcm(event: &ScheduledEvent, sample_rate: u32) -> Vec<f32> {
    if sample_rate == 0 || !event.dur_ms.is_finite() || event.dur_ms <= 0.0 {
        return Vec::new();
    }
    let vel = if event.velocity.is_finite() {
        event.velocity.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if vel <= 0.0 {
        return Vec::new();
    }

    let sr_f64 = sample_rate as f64;
    let sr_f32 = sample_rate as f32;
    let hz = safe_hz(event.hz, sample_rate);

    // Haptic click is strictly a 2–4 ms transient regardless of long event duration.
    if matches!(event.voice, VoiceKind::HapticClick) {
        let click_ms = event.dur_ms.clamp(2.0, 4.0);
        let n_samples = ((click_ms / 1000.0) * sr_f64).round().max(1.0) as usize;
        let center_hz = if event.hz.is_finite() && event.hz >= 150.0 {
            event.hz.clamp(150.0, (sr_f64 * 0.40).max(150.0)) as f32
        } else {
            1400.0_f32.min(sr_f32 * 0.40)
        };
        let mut graph = (impulse::<U1>() * 2.5 + noise() * 0.35) >> bandpass_hz(center_hz, 2.2);
        graph.set_sample_rate(sr_f64);
        graph.reset();

        let dur_s = (n_samples as f32) / sr_f32;
        let mut out = Vec::with_capacity(n_samples);
        for i in 0..n_samples {
            let t = (i as f32) / sr_f32;
            let u = t / dur_s.max(1e-6);
            // Crisp exponential-Hanning micro-transient envelope (zero click tails)
            let env = (1.0 - u).powi(2) * (std::f32::consts::PI * u).sin().powf(0.35);
            let sample = graph.get_mono() * env * vel * 1.4;
            out.push(if sample.is_finite() { sample } else { 0.0 });
        }
        return out;
    }

    let n_samples = ((event.dur_ms / 1000.0) * sr_f64).round() as usize;
    if n_samples == 0 {
        return Vec::new();
    }
    let dur_s = (n_samples as f32) / sr_f32;

    match &event.voice {
        VoiceKind::Sine => {
            let mut graph = sine_hz(hz);
            render_unit_with_asr(&mut graph, n_samples, sample_rate, dur_s, 0.005, 0.015, vel)
        }
        VoiceKind::Triangle => {
            let mut graph = triangle_hz(hz);
            render_unit_with_asr(&mut graph, n_samples, sample_rate, dur_s, 0.005, 0.015, vel)
        }
        VoiceKind::Square => {
            let mut graph = square_hz(hz);
            render_unit_with_asr(
                &mut graph,
                n_samples,
                sample_rate,
                dur_s,
                0.005,
                0.015,
                vel * 0.65,
            )
        }
        VoiceKind::SawLp { cutoff_hz, q } => {
            let nyquist = sr_f32 * 0.42;
            let cutoff = cutoff_hz
                .filter(|c| c.is_finite() && *c > 0.0)
                .unwrap_or(hz * 4.0)
                .clamp(80.0, nyquist.max(80.0));
            let safe_q = if q.is_finite() {
                q.clamp(0.5, 10.0)
            } else {
                1.2
            };
            let mut graph = saw_hz(hz) >> lowpass_hz(cutoff, safe_q);
            render_unit_with_asr(
                &mut graph,
                n_samples,
                sample_rate,
                dur_s,
                0.006,
                0.020,
                vel * 0.75,
            )
        }
        VoiceKind::KarplusPluck => {
            // `fundsp::Pluck` requires `sample_rate / freq - 1.2 >= 1.0`, so clamp safely <= sr / 3.0.
            let max_pluck_hz = (sr_f32 / 3.0).max(20.0);
            let pluck_hz = hz.clamp(20.0, max_pluck_hz);
            // Decay rate scaled cleanly to event duration so short notes don't cut abruptly
            // and long notes ring naturally.
            let gain_per_sec = 0.04_f32.powf(1.0 / dur_s.clamp(0.15, 4.0)).clamp(0.05, 0.92);
            let mut graph = impulse::<U1>() >> pluck(pluck_hz, gain_per_sec, 0.75);
            graph.set_sample_rate(sr_f64);
            graph.reset();

            let rel = (dur_s * 0.12).min(0.025);
            let mut out = Vec::with_capacity(n_samples);
            for i in 0..n_samples {
                let t = (i as f32) / sr_f32;
                let tail = asr_gain(t, dur_s, 0.0, rel);
                let s = graph.get_mono() * tail * vel;
                out.push(if s.is_finite() { s } else { 0.0 });
            }
            out
        }
        VoiceKind::FmBell => {
            // Classic Chowning FM bell: inharmonic ratio sqrt(2) with fast-decaying modulation index.
            let mod_ratio = std::f32::consts::SQRT_2;
            let mod_hz = (hz * mod_ratio).min(sr_f32 * 0.42);
            let mod_depth = (hz * 3.5).min(sr_f32 * 0.35);
            let mod_decay = (5.0 / dur_s.max(0.08)).clamp(2.0, 40.0);
            let amp_decay = (3.2 / dur_s.max(0.08)).clamp(1.2, 25.0);

            let mut graph =
                (dc(hz) + (sine_hz(mod_hz) * envelope(move |t: f32| mod_depth * (-t * mod_decay).exp())))
                    >> sine();
            graph.set_sample_rate(sr_f64);
            graph.reset();

            let mut out = Vec::with_capacity(n_samples);
            for i in 0..n_samples {
                let t = (i as f32) / sr_f32;
                let env = (-t * amp_decay).exp() * asr_gain(t, dur_s, 0.002, 0.015);
                let s = graph.get_mono() * env * vel * 0.85;
                out.push(if s.is_finite() { s } else { 0.0 });
            }
            out
        }
        VoiceKind::Glide { end_hz } => {
            let start_hz = hz;
            let target_hz = safe_hz(*end_hz, sample_rate);
            let ratio = target_hz / start_hz;
            let inv_dur = 1.0 / dur_s.max(1e-6);

            let mut graph = envelope(move |t: f32| {
                let u = (t * inv_dur).clamp(0.0, 1.0);
                start_hz * ratio.powf(u)
            }) >> sine();
            render_unit_with_asr(&mut graph, n_samples, sample_rate, dur_s, 0.008, 0.020, vel)
        }
        VoiceKind::HapticClick => unreachable!("handled above"),
    }
}

fn render_unit_with_asr<U: AudioUnit>(
    unit: &mut U,
    n_samples: usize,
    sample_rate: u32,
    dur_s: f32,
    attack_s: f32,
    release_s: f32,
    gain: f32,
) -> Vec<f32> {
    unit.set_sample_rate(sample_rate as f64);
    unit.reset();
    let sr_f32 = sample_rate as f32;
    let mut out = Vec::with_capacity(n_samples);
    for i in 0..n_samples {
        let t = (i as f32) / sr_f32;
        let env = asr_gain(t, dur_s, attack_s, release_s);
        let s = unit.get_mono() * env * gain;
        out.push(if s.is_finite() { s } else { 0.0 });
    }
    out
}

/// Mix a slice of `ScheduledEvent`s into a mono `f32` PCM buffer of length `total_ms`
/// with exact sample-accurate placement at `event.at_ms`, zero NaNs, and deterministic
/// soft-clip limiting.
pub fn render_events_pcm(events: &[ScheduledEvent], sample_rate: u32, total_ms: f64) -> Vec<f32> {
    if sample_rate == 0 || !total_ms.is_finite() || total_ms <= 0.0 {
        return Vec::new();
    }
    let sr_f64 = sample_rate as f64;
    let total_samples = ((total_ms / 1000.0) * sr_f64).round() as usize;
    if total_samples == 0 {
        return Vec::new();
    }

    let mut mix = vec![0.0_f64; total_samples];
    for event in events {
        if !event.at_ms.is_finite() || event.at_ms < 0.0 {
            continue;
        }
        let start_idx = ((event.at_ms / 1000.0) * sr_f64).round() as usize;
        if start_idx >= total_samples {
            continue;
        }
        let voice_pcm = render_voice_pcm(event, sample_rate);
        let writable = voice_pcm.len().min(total_samples - start_idx);
        for (dst, &src) in mix[start_idx..start_idx + writable]
            .iter_mut()
            .zip(&voice_pcm[..writable])
        {
            if src.is_finite() {
                *dst += src as f64;
            }
        }
    }

    mix.into_iter().map(|s| soft_clip(s as f32)).collect()
}

// ---------------------------------------------------------------------------
// Physical Acoustics Primitives (`partials`, `beats`, `doppler`, `sonify`)
// ---------------------------------------------------------------------------

/// Additive harmonic synthesis from partial weights `[w1, w2, w3, ...]` where partial `k`
/// (1-indexed) oscillates at `k * fundamental_hz` via `fundsp` sine oscillators.
/// Harmonics above Nyquist (`0.45 * sample_rate`) are automatically omitted to prevent aliasing.
pub fn render_partials(
    fundamental_hz: f64,
    weights: &[f32],
    dur_ms: f64,
    sample_rate: u32,
) -> Vec<f32> {
    if sample_rate == 0
        || !dur_ms.is_finite()
        || dur_ms <= 0.0
        || !fundamental_hz.is_finite()
        || fundamental_hz <= 0.0
        || weights.is_empty()
    {
        return Vec::new();
    }
    let sr_f64 = sample_rate as f64;
    let n_samples = ((dur_ms / 1000.0) * sr_f64).round() as usize;
    if n_samples == 0 {
        return Vec::new();
    }

    let nyquist = sr_f64 * 0.45;
    let mut active_partials: Vec<(f32, f32)> = Vec::new();
    let mut weight_sum = 0.0_f32;
    for (idx, &w) in weights.iter().enumerate() {
        if !w.is_finite() || w == 0.0 {
            continue;
        }
        let harmonic_hz = fundamental_hz * (idx + 1) as f64;
        if harmonic_hz >= 20.0 && harmonic_hz <= nyquist {
            active_partials.push((harmonic_hz as f32, w));
            weight_sum += w.abs();
        }
    }
    if active_partials.is_empty() || weight_sum <= 0.0 {
        return vec![0.0; n_samples];
    }

    let norm = 0.85 / weight_sum;
    let mut accum = vec![0.0_f64; n_samples];
    for (freq, w) in active_partials {
        let mut osc = sine_hz(freq);
        osc.set_sample_rate(sr_f64);
        osc.reset();
        let gain = (w * norm) as f64;
        for dst in &mut accum {
            *dst += (osc.get_mono() as f64) * gain;
        }
    }

    let sr_f32 = sample_rate as f32;
    let dur_s = (n_samples as f32) / sr_f32;
    accum
        .into_iter()
        .enumerate()
        .map(|(i, s)| {
            let env = asr_gain((i as f32) / sr_f32, dur_s, 0.008, 0.015);
            soft_clip((s as f32) * env)
        })
        .collect()
}

/// Acoustic beat synthesis: sums two detuned `fundsp` sine oscillators at `base_hz` and
/// `base_hz + beat_hz`, producing a physical amplitude envelope pulsing at `|beat_hz|` Hz.
pub fn render_beats(base_hz: f64, beat_hz: f64, dur_ms: f64, sample_rate: u32) -> Vec<f32> {
    if sample_rate == 0 || !dur_ms.is_finite() || dur_ms <= 0.0 {
        return Vec::new();
    }
    let sr_f64 = sample_rate as f64;
    let n_samples = ((dur_ms / 1000.0) * sr_f64).round() as usize;
    if n_samples == 0 {
        return Vec::new();
    }
    let f1 = safe_hz(base_hz, sample_rate);
    let f2 = safe_hz(base_hz + if beat_hz.is_finite() { beat_hz } else { 0.0 }, sample_rate);

    let mut graph = (sine_hz(f1) + sine_hz(f2)) * 0.45;
    let dur_s = (n_samples as f32) / (sample_rate as f32);
    render_unit_with_asr(&mut graph, n_samples, sample_rate, dur_s, 0.010, 0.015, 1.0)
        .into_iter()
        .map(soft_clip)
        .collect()
}

/// Continuous Doppler shift synthesis for a point source emitting `source_hz` moving past an
/// observer at constant speed `source_velocity_mps` with closest approach `closest_approach_m`.
///
/// Over `dur_ms`, the source travels symmetrically from `-v * T/2` to `+v * T/2`, passing
/// closest approach at `t = T/2`:
/// - Approaching (`t < T/2`): `v_radial < 0`, observed pitch is *higher* than `source_hz`.
/// - Closest approach (`t = T/2`): `v_radial = 0`, observed pitch equals `source_hz` and amplitude peaks.
/// - Receding (`t > T/2`): `v_radial > 0`, observed pitch is *lower* than `source_hz`.
pub fn render_doppler(
    source_hz: f64,
    speed_of_sound: f64,
    source_velocity_mps: f64,
    closest_approach_m: f64,
    dur_ms: f64,
    sample_rate: u32,
) -> Vec<f32> {
    if sample_rate == 0 || !dur_ms.is_finite() || dur_ms <= 0.0 {
        return Vec::new();
    }
    let sr_f64 = sample_rate as f64;
    let n_samples = ((dur_ms / 1000.0) * sr_f64).round() as usize;
    if n_samples == 0 {
        return Vec::new();
    }

    let c = if speed_of_sound.is_finite() && speed_of_sound > 10.0 {
        speed_of_sound
    } else {
        343.0
    };
    // Clamp velocity strictly subsonic (< 0.85 * c) to avoid acoustic singularity
    let v = if source_velocity_mps.is_finite() {
        source_velocity_mps.abs().min(c * 0.85)
    } else {
        0.0
    };
    let d = if closest_approach_m.is_finite() && closest_approach_m > 0.1 {
        closest_approach_m
    } else {
        5.0
    };
    let f0 = safe_hz(source_hz, sample_rate) as f64;
    let nyquist = sr_f64 * 0.45;
    let dur_s = (n_samples as f64) / sr_f64;
    let half_t = dur_s * 0.5;

    let mut osc = envelope(move |t: f32| {
        let dt = (t as f64) - half_t;
        let x = v * dt;
        let dist = (x * x + d * d).sqrt();
        // Radial velocity away from observer: negative when approaching, positive when receding
        let v_radial = v * (x / dist);
        let f_obs = f0 * (c / (c + v_radial));
        f_obs.clamp(20.0, nyquist) as f32
    }) >> sine();
    osc.set_sample_rate(sr_f64);
    osc.reset();

    let sr_f32 = sample_rate as f32;
    let dur_s_f32 = dur_s as f32;
    let mut out = Vec::with_capacity(n_samples);
    for i in 0..n_samples {
        let t = (i as f64) / sr_f64;
        let dt = t - half_t;
        let x = v * dt;
        let dist = (x * x + d * d).sqrt();
        // Smooth distance attenuation peaking at 0.85 at closest approach
        let atten = (d / dist).clamp(0.15, 1.0) as f32;
        let env = asr_gain((i as f32) / sr_f32, dur_s_f32, 0.015, 0.025);
        let s = osc.get_mono() * atten * env * 0.85;
        out.push(soft_clip(s));
    }
    out
}

/// Continuous pitch and timbre mapping parameters derived from a normalized slope or value.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SonifyMapping {
    /// Clamped normalized input in `[-1.0, 1.0]`.
    pub normalized: f64,
    /// Mapped pitch in Hz (exponentially spans `220 Hz` at `-1.0` -> `440 Hz` at `0.0` -> `880 Hz` at `+1.0`).
    pub hz: f32,
    /// Lowpass timbre cutoff in Hz (darker ~`500 Hz` at `-1.0`, brighter ~`5200 Hz` at `+1.0`).
    pub cutoff_hz: f32,
    /// Harmonic brightness blend `[0.0, 1.0]` mixing warm sine (`0.0`) with filtered saw (`1.0`).
    pub brightness: f32,
}

/// Map a normalized slope or scalar value in `[-1.0, 1.0]` to continuous pitch and timbre parameters.
/// Works seamlessly for both signed slopes (`[-1.0, 1.0]`) and unsigned normalized values (`[0.0, 1.0]`).
pub fn sonify_params(normalized_slope_or_val: f64) -> SonifyMapping {
    let n = if normalized_slope_or_val.is_finite() {
        normalized_slope_or_val.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    // Exponential pitch mapping: -1 -> 220 Hz, 0 -> 440 Hz, +1 -> 880 Hz (2 octaves)
    let hz = (440.0 * 2.0_f64.powf(n)) as f32;
    // Normalized unit [0, 1] for timbre brightness and filter cutoff
    let u = ((n + 1.0) * 0.5) as f32;
    let cutoff_hz = 500.0 * (5200.0_f32 / 500.0).powf(u);
    let brightness = (0.10 + 0.75 * u).clamp(0.0, 1.0);
    SonifyMapping {
        normalized: n,
        hz,
        cutoff_hz,
        brightness,
    }
}

/// Render a continuous-pitch, timbre-mapped tone for a single normalized slope or scalar value
/// in `[-1.0, 1.0]` using `fundsp`.
pub fn sonify(normalized_slope_or_val: f64, dur_ms: f64, sample_rate: u32) -> Vec<f32> {
    if sample_rate == 0 || !dur_ms.is_finite() || dur_ms <= 0.0 {
        return Vec::new();
    }
    let sr_f64 = sample_rate as f64;
    let n_samples = ((dur_ms / 1000.0) * sr_f64).round() as usize;
    if n_samples == 0 {
        return Vec::new();
    }

    let p = sonify_params(normalized_slope_or_val);
    let hz = safe_hz(p.hz as f64, sample_rate);
    let cutoff = p.cutoff_hz.clamp(120.0, (sample_rate as f32 * 0.42).max(120.0));
    let sine_mix = 1.0 - p.brightness * 0.65;
    let saw_mix = p.brightness * 0.65;

    let mut graph = (sine_hz(hz) * sine_mix) + ((saw_hz(hz) >> lowpass_hz(cutoff, 1.1)) * saw_mix);
    let dur_s = (n_samples as f32) / (sample_rate as f32);
    render_unit_with_asr(&mut graph, n_samples, sample_rate, dur_s, 0.008, 0.015, 0.80)
        .into_iter()
        .map(soft_clip)
        .collect()
}

/// Continuously sonify a curve of normalized values/slopes in `[-1.0, 1.0]` over `dur_ms`,
/// smoothly interpolating instantaneous pitch and harmonic brightness across the trajectory.
pub fn sonify_curve(values: &[f64], dur_ms: f64, sample_rate: u32) -> Vec<f32> {
    if values.is_empty() || sample_rate == 0 || !dur_ms.is_finite() || dur_ms <= 0.0 {
        return Vec::new();
    }
    if values.len() == 1 {
        return sonify(values[0], dur_ms, sample_rate);
    }

    let sr_f64 = sample_rate as f64;
    let n_samples = ((dur_ms / 1000.0) * sr_f64).round() as usize;
    if n_samples == 0 {
        return Vec::new();
    }
    let dur_s = (n_samples as f32) / (sample_rate as f32);
    let max_idx = (values.len() - 1) as f64;
    let clean_vals: Vec<f64> = values
        .iter()
        .map(|&v| if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 })
        .collect();
    let nyquist = (sample_rate as f32) * 0.42;

    let vals_f = clean_vals.clone();
    let mut carrier = envelope(move |t: f32| {
        let u = ((t as f64) / (dur_s as f64).max(1e-6)).clamp(0.0, 1.0);
        let pos = u * max_idx;
        let i0 = (pos.floor() as usize).min(vals_f.len() - 1);
        let i1 = (i0 + 1).min(vals_f.len() - 1);
        let frac = pos - (i0 as f64);
        let v = vals_f[i0] + (vals_f[i1] - vals_f[i0]) * frac;
        sonify_params(v).hz.clamp(20.0, nyquist)
    }) >> sine();
    carrier.set_sample_rate(sr_f64);
    carrier.reset();

    let vals_h = clean_vals.clone();
    let mut harmonic = envelope(move |t: f32| {
        let u = ((t as f64) / (dur_s as f64).max(1e-6)).clamp(0.0, 1.0);
        let pos = u * max_idx;
        let i0 = (pos.floor() as usize).min(vals_h.len() - 1);
        let i1 = (i0 + 1).min(vals_h.len() - 1);
        let frac = pos - (i0 as f64);
        let v = vals_h[i0] + (vals_h[i1] - vals_h[i0]) * frac;
        (sonify_params(v).hz * 2.0).clamp(20.0, nyquist)
    }) >> sine();
    harmonic.set_sample_rate(sr_f64);
    harmonic.reset();

    let sr_f32 = sample_rate as f32;
    let mut out = Vec::with_capacity(n_samples);
    for i in 0..n_samples {
        let t = (i as f32) / sr_f32;
        let u = ((t as f64) / (dur_s as f64).max(1e-6)).clamp(0.0, 1.0);
        let pos = u * max_idx;
        let i0 = (pos.floor() as usize).min(clean_vals.len() - 1);
        let i1 = (i0 + 1).min(clean_vals.len() - 1);
        let frac = pos - (i0 as f64);
        let v = clean_vals[i0] + (clean_vals[i1] - clean_vals[i0]) * frac;
        let p = sonify_params(v);
        let env = asr_gain(t, dur_s, 0.010, 0.020);
        let s = (carrier.get_mono() * 0.75 + harmonic.get_mono() * (0.35 * p.brightness)) * env;
        out.push(soft_clip(s));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tidal::compile_tidal;

    fn assert_clean_pcm(pcm: &[f32]) {
        assert!(!pcm.is_empty());
        let mut peak = 0.0_f32;
        for &s in pcm {
            assert!(s.is_finite(), "PCM sample is not finite: {s}");
            assert!(s.abs() <= 1.0, "PCM sample exceeds [-1, 1]: {s}");
            peak = peak.max(s.abs());
        }
        assert!(peak > 0.01, "expected audible energy, peak was {peak}");
    }

    fn estimate_zero_crossing_hz(pcm: &[f32], sample_rate: u32) -> f64 {
        let mut crossings = 0usize;
        for w in pcm.windows(2) {
            if w[0] <= 0.0 && w[1] > 0.0 {
                crossings += 1;
            }
        }
        let dur_s = (pcm.len() as f64) / (sample_rate as f64);
        (crossings as f64) / dur_s
    }

    #[test]
    fn all_eight_voices_render_clean_audible_pcm() {
        let sr = 44_100;
        let voices = [
            VoiceKind::Sine,
            VoiceKind::Triangle,
            VoiceKind::Square,
            VoiceKind::SawLp {
                cutoff_hz: Some(1800.0),
                q: 1.5,
            },
            VoiceKind::KarplusPluck,
            VoiceKind::FmBell,
            VoiceKind::HapticClick,
            VoiceKind::Glide { end_hz: 660.0 },
        ];

        for voice in voices {
            let ev = ScheduledEvent {
                at_ms: 0.0,
                dur_ms: 150.0,
                hz: 330.0,
                velocity: 0.85,
                voice: voice.clone(),
                cycle: 0,
            };
            let pcm = render_voice_pcm(&ev, sr);
            assert_clean_pcm(&pcm);
            if matches!(voice, VoiceKind::HapticClick) {
                // Strictly bounded to 2-4 ms
                let ms = (pcm.len() as f64) / (sr as f64) * 1000.0;
                assert!((2.0..=4.1).contains(&ms), "click duration {ms} ms out of 2..4 ms");
            }
        }
    }

    #[test]
    fn karplus_pluck_never_nans_at_high_frequency_or_low_sample_rate() {
        let ev = ScheduledEvent {
            at_ms: 0.0,
            dur_ms: 80.0,
            hz: 12_000.0,
            velocity: 1.0,
            voice: VoiceKind::KarplusPluck,
            cycle: 0,
        };
        let pcm = render_voice_pcm(&ev, 16_000);
        assert_clean_pcm(&pcm);
    }

    #[test]
    fn glide_sweeps_pitch_continuously_rise_and_fall() {
        let sr = 48_000;
        let rise = render_voice_pcm(&ScheduledEvent::sound_rise(0.0, 400.0, 0.9), sr);
        assert_clean_pcm(&rise);
        let q = rise.len() / 4;
        let early_hz = estimate_zero_crossing_hz(&rise[..q], sr);
        let late_hz = estimate_zero_crossing_hz(&rise[rise.len() - q..], sr);
        assert!(
            late_hz > early_hz * 1.8,
            "expected rising pitch: early={early_hz:.1} Hz, late={late_hz:.1} Hz"
        );

        let fall = render_voice_pcm(&ScheduledEvent::sound_fall(0.0, 400.0, 0.9), sr);
        assert_clean_pcm(&fall);
        let f_early = estimate_zero_crossing_hz(&fall[..q], sr);
        let f_late = estimate_zero_crossing_hz(&fall[fall.len() - q..], sr);
        assert!(
            f_early > f_late * 1.8,
            "expected falling pitch: early={f_early:.1} Hz, late={f_late:.1} Hz"
        );
    }

    #[test]
    fn render_events_pcm_places_samples_accurately_and_soft_clips() {
        let sr = 44_100;
        let ev = ScheduledEvent {
            at_ms: 100.0,
            dur_ms: 100.0,
            hz: 440.0,
            velocity: 0.9,
            voice: VoiceKind::Sine,
            cycle: 0,
        };
        let pcm = render_events_pcm(&[ev], sr, 250.0);
        assert_eq!(pcm.len(), ((0.25) * (sr as f64)).round() as usize);
        let onset = ((0.1) * (sr as f64)).round() as usize;
        // Strictly silent before onset
        assert!(pcm[..onset].iter().all(|&s| s == 0.0));
        // Audible energy after onset
        assert_clean_pcm(&pcm[onset..onset + 4410]);

        // Hot 8-voice stack soft-clips cleanly without exceeding [-1, 1] or NaN
        let chord = compile_tidal("[c4, d4, e4, f4, g4, a4, b4, c5]", 1, 200.0, 0).unwrap();
        let mixed = render_events_pcm(&chord, sr, 200.0);
        assert_clean_pcm(&mixed);
    }

    #[test]
    fn partials_beats_doppler_and_sonify_physics_checks() {
        let sr = 44_100;

        // Partials: harmonic weights synthesize clean PCM
        let partials = render_partials(220.0, &[1.0, 0.5, 0.25, 0.125], 200.0, sr);
        assert_clean_pcm(&partials);

        // Beats: 440 Hz + 444 Hz produces ~4 Hz envelope modulation (minimum near 125 ms, max near 250 ms)
        let beats = render_beats(440.0, 4.0, 500.0, sr);
        assert_clean_pcm(&beats);
        let rms = |slice: &[f32]| -> f32 {
            (slice.iter().map(|s| s * s).sum::<f32>() / slice.len() as f32).sqrt()
        };
        let win = (sr as usize) / 40; // 25 ms window
        let t_null = ((0.125) * sr as f64) as usize; // cos(2*pi*2*0.125) = cos(pi/2) = 0
        let t_peak = ((0.250) * sr as f64) as usize; // cos(pi) = -1 -> |env| = 1
        let null_rms = rms(&beats[t_null - win / 2..t_null + win / 2]);
        let peak_rms = rms(&beats[t_peak - win / 2..t_peak + win / 2]);
        assert!(
            peak_rms > null_rms * 2.0,
            "expected clear beat trough vs peak: peak_rms={peak_rms}, null_rms={null_rms}"
        );

        // Doppler: pitch is higher while approaching than while receding
        let doppler = render_doppler(500.0, 343.0, 40.0, 5.0, 1000.0, sr);
        assert_clean_pcm(&doppler);
        let seg = sr as usize / 4;
        let approach_hz = estimate_zero_crossing_hz(&doppler[..seg], sr);
        let recede_hz = estimate_zero_crossing_hz(&doppler[doppler.len() - seg..], sr);
        assert!(
            approach_hz > 520.0 && recede_hz < 480.0,
            "expected Doppler shift around 500 Hz: approach={approach_hz:.1}, recede={recede_hz:.1}"
        );

        // Sonify: higher normalized value maps monotonically to higher pitch and cutoff
        let low = sonify_params(-1.0);
        let mid = sonify_params(0.0);
        let high = sonify_params(1.0);
        assert!(low.hz < mid.hz && mid.hz < high.hz);
        assert!(low.cutoff_hz < mid.cutoff_hz && mid.cutoff_hz < high.cutoff_hz);
        assert_clean_pcm(&sonify(0.5, 120.0, sr));
        assert_clean_pcm(&sonify_curve(&[-1.0, 0.0, 1.0], 300.0, sr));
    }
}
