//! Word-Anchored Master Clock IR grounded in `m0_carrier.md` measurements on macOS 27.2.1.
//!
//! Handles every real-world `AVSpeechSynthesizer.write` and CoreAudio quirk:
//! 1. **Dynamic TTS sample rate** — never hardcodes 22,050 Hz (`22_050` Compact/Super-Compact,
//!    `48_000` Siri Natural Enhanced, `16_000` Eloquence, or any runtime PCM format).
//! 2. **Byte-offset timing** — exact `byte_offset_to_secs(byte_offset, bytes_per_frame, sample_rate)`.
//! 3. **Marker mode switching** — `MarkerMode::Bookmark` (Compact/Super-Compact emit SSML
//!    `<mark>` bookmarks & sentences) vs `MarkerMode::WordIndexFallback` (Siri Natural &
//!    Eloquence emit `word` markers ONLY and drop `<mark>` / `sentence`).
//! 4. **`ja-JP` bunsetsu dedup/smoothing** — interpolates strictly monotonic timestamps
//!    across duplicate collapsed morpheme offsets (Kyoko `ja-JP` quantization).
//! 5. **`ar-SA` `textRange` word expansion** — expands truncated prefix ranges like `"بال"`
//!    or `"ال"` to full whitespace-delimited word bounds (`"بالعالم"`, `"الكل"`).
//! 6. **Output latency compensation (`OutputDeviceClass`)** — shifts visual/haptic cue lead
//!    honestly across `BuiltIn` (~17 ms), `Hdmi` (~19 ms), `Usb`, `BluetoothA2dp` (150–250 ms),
//!    and `AirPlay` (~2000 ms), with optional live CoreAudio frame-sum override.

use std::ops::Range;

use serde::{Deserialize, Serialize};

/// Observed PCM format reported dynamically by `AVAudioPCMBuffer` during TTS synthesis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TtsAudioFormat {
    /// Sample rate in Hz (e.g. `22_050`, `48_000`, `16_000`).
    pub sample_rate: u32,
    /// Bytes per audio frame (`4` for 1ch `pcmFormatFloat32`).
    pub bytes_per_frame: u32,
    /// Channel count (`1` for mono TTS).
    pub channels: u16,
}

impl TtsAudioFormat {
    /// Construct a validated dynamic `TtsAudioFormat`.
    pub const fn new(sample_rate: u32, bytes_per_frame: u32, channels: u16) -> Self {
        Self {
            sample_rate,
            bytes_per_frame,
            channels,
        }
    }

    /// Standard mono 32-bit float format (`bytes_per_frame = 4`) at an observed sample rate.
    pub const fn mono_f32(sample_rate: u32) -> Self {
        Self {
            sample_rate,
            bytes_per_frame: 4,
            channels: 1,
        }
    }

    /// Total duration in seconds for `total_bytes` of PCM captured in this format.
    pub fn total_bytes_to_secs(&self, total_bytes: u64) -> f64 {
        byte_offset_to_secs(total_bytes, self.bytes_per_frame, self.sample_rate)
    }
}

/// Measured macOS `AVSpeechSynthesisVoice` engine families from `m0_carrier.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TtsVoiceFamily {
    /// Compact voice (`22_050 Hz`, emits `word`, `sentence`, and SSML `<mark>` `bookmark`).
    Compact,
    /// Super-Compact voice (`22_050 Hz`, emits `word`, `sentence`, and SSML `<mark>` `bookmark`).
    SuperCompact,
    /// Siri Natural / Enhanced / Neural voice (`48_000 Hz`, emits `word` ONLY; drops `<mark>` & `sentence`).
    SiriNatural,
    /// Eloquence voice (`16_000 Hz`, emits `word` ONLY; drops `<mark>` & `sentence`).
    Eloquence,
    /// Unknown or third-party voice (sample rate & marker support detected dynamically).
    Unknown,
}

impl TtsVoiceFamily {
    /// Infer the macOS voice family from an `AVSpeechSynthesisVoice.identifier` string.
    pub fn from_voice_identifier(identifier: &str) -> Self {
        let id = identifier.to_ascii_lowercase();
        if id.contains("siri") || id.contains("neural") {
            Self::SiriNatural
        } else if id.contains("eloquence") {
            Self::Eloquence
        } else if id.contains("super-compact") || id.contains("supercompact") {
            Self::SuperCompact
        } else if id.contains("compact") {
            Self::Compact
        } else {
            Self::Unknown
        }
    }

    /// Typical nominal sample rate for this voice family (always prefer dynamically observed
    /// `AVAudioPCMBuffer.format.sampleRate` at runtime!).
    pub const fn typical_sample_rate(&self) -> u32 {
        match self {
            Self::Compact | Self::SuperCompact => 22_050,
            Self::SiriNatural => 48_000,
            Self::Eloquence => 16_000,
            Self::Unknown => 48_000,
        }
    }

    /// Whether this voice family reliably emits SSML `<mark>` `bookmark` callbacks.
    pub const fn supports_ssml_bookmarks(&self) -> bool {
        matches!(self, Self::Compact | Self::SuperCompact)
    }
}

/// Exact byte-offset to seconds conversion for `AVSpeechSynthesisMarker.byteSampleOffset`.
///
/// Grounded in `m0_carrier.md` §1.3: `byteSampleOffset` is in **bytes** (not frames or samples),
/// so `secs = byte_offset / (bytes_per_frame * sample_rate)`.
#[inline]
pub fn byte_offset_to_secs(byte_offset: u64, bytes_per_frame: u32, sample_rate: u32) -> f64 {
    if bytes_per_frame == 0 || sample_rate == 0 {
        return 0.0;
    }
    let bytes_per_sec = (bytes_per_frame as f64) * (sample_rate as f64);
    (byte_offset as f64) / bytes_per_sec
}

/// Inverse conversion from seconds to frame-aligned byte offset.
#[inline]
pub fn secs_to_byte_offset(secs: f64, bytes_per_frame: u32, sample_rate: u32) -> u64 {
    if !secs.is_finite() || secs <= 0.0 || bytes_per_frame == 0 || sample_rate == 0 {
        return 0;
    }
    let frames = (secs * (sample_rate as f64)).round() as u64;
    frames.saturating_mul(bytes_per_frame as u64)
}

/// Strategy used to align Living Sheet visual/haptic beats to TTS speech.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerMode {
    /// Use SSML `<mark name="..."/>` bookmark callbacks directly (Compact / Super-Compact voices).
    Bookmark,
    /// Fall back to `word` marker index mapping (required for Siri Natural Enhanced & Eloquence
    /// voices, which emit `word` markers only and silently drop `bookmark` & `sentence`).
    WordIndexFallback,
}

impl MarkerMode {
    /// Choose the active marker mode based on voice family and observed bookmark callbacks.
    pub fn resolve(
        voice_family: TtsVoiceFamily,
        observed_bookmarks: usize,
        expected_bookmarks: usize,
    ) -> Self {
        if expected_bookmarks > 0 && observed_bookmarks == 0 {
            return Self::WordIndexFallback;
        }
        if observed_bookmarks > 0 {
            return Self::Bookmark;
        }
        if voice_family.supports_ssml_bookmarks() {
            Self::Bookmark
        } else {
            Self::WordIndexFallback
        }
    }
}

/// Raw marker kind emitted by `AVSpeechSynthesizer.write`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawTtsMarkerKind {
    Word,
    Sentence,
    Bookmark,
}

/// Raw marker record captured directly from `AVSpeechSynthesizer.write`'s marker callback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawTtsMarker {
    pub kind: RawTtsMarkerKind,
    /// Byte offset into the captured PCM stream (`AVSpeechSynthesisMarker.byteSampleOffset`).
    pub byte_offset: u64,
    /// UTF-16 start offset in the source string (`NSRange.location`) for `Word`/`Sentence`.
    pub utf16_location: usize,
    /// UTF-16 length in the source string (`NSRange.length`) for `Word`/`Sentence`.
    pub utf16_length: usize,
    /// Optional bookmark name for `RawTtsMarkerKind::Bookmark`.
    pub bookmark_name: Option<String>,
}

/// A normalized, monotonic, word-aligned timing anchor in the Master Clock.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WordAnchor {
    /// Zero-based sequential word index.
    pub word_index: usize,
    /// Raw byte offset reported by TTS before bunsetsu smoothing.
    pub raw_byte_offset: u64,
    /// Monotonic onset time in seconds (in the audio timeline).
    pub start_secs: f64,
    /// Monotonic end time in seconds (in the audio timeline).
    pub end_secs: f64,
    /// Expanded UTF-8 byte range inside the spoken text.
    pub utf8_range: Range<usize>,
    /// Extracted full word text (never truncated Arabic prefixes like `"بال"` or `"ال"`).
    pub text: String,
    /// True if `start_secs` was interpolated across a collapsed bunsetsu cluster (e.g. `ja-JP`).
    pub smoothed: bool,
}

/// A named beat/bookmark anchor resolved either directly via SSML `<mark>` or via word-index fallback.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookmarkAnchor {
    pub name: String,
    /// Anchor time in seconds (in the audio timeline).
    pub at_secs: f64,
    /// Word index associated with this bookmark (when known / in `WordIndexFallback` mode).
    pub word_index: Option<usize>,
}

/// Named CoreAudio output device classes with realistic nominal latencies grounded in `m0_carrier.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputDeviceClass {
    /// Built-in speakers / headphone jack (`'bltn'`, measured `803 f @ 48 kHz` = `16.73 ms`, ~17 ms).
    BuiltIn,
    /// HDMI / DisplayPort audio (`'hdmi'`, measured `920 f @ 48 kHz` = `19.17 ms`, ~19 ms).
    Hdmi,
    /// USB Audio Class interface (`'usb '`, typical ~15 ms).
    Usb,
    /// Bluetooth A2DP wireless audio (`'blue'` / `'blea'`, 150–250 ms, default 200 ms).
    BluetoothA2dp,
    /// AirPlay buffered wireless audio (`'airp'`, ~2000 ms).
    AirPlay,
}

impl OutputDeviceClass {
    /// Nominal default output latency in milliseconds for this device class.
    pub const fn nominal_latency_ms(&self) -> f64 {
        match self {
            Self::BuiltIn => 16.73,
            Self::Hdmi => 19.17,
            Self::Usb => 15.0,
            Self::BluetoothA2dp => 200.0,
            Self::AirPlay => 2000.0,
        }
    }

    /// Expected realistic latency range `(min_ms, max_ms)` for sanity-checking or clamping.
    pub const fn expected_latency_range_ms(&self) -> (f64, f64) {
        match self {
            Self::BuiltIn => (5.0, 35.0),
            Self::Hdmi => (10.0, 60.0),
            Self::Usb => (4.0, 40.0),
            Self::BluetoothA2dp => (150.0, 250.0),
            Self::AirPlay => (1500.0, 2500.0),
        }
    }

    /// Map a macOS CoreAudio `kAudioDevicePropertyTransportType` FourCC (`u32`) to an `OutputDeviceClass`.
    pub const fn from_coreaudio_transport(fourcc: u32) -> Self {
        const BLTN: u32 = u32::from_be_bytes(*b"bltn");
        const HDMI: u32 = u32::from_be_bytes(*b"hdmi");
        const DP: u32 = u32::from_be_bytes(*b"dprt");
        const USB: u32 = u32::from_be_bytes(*b"usb ");
        const BLUE: u32 = u32::from_be_bytes(*b"blue");
        const BLEA: u32 = u32::from_be_bytes(*b"blea");
        const AIRP: u32 = u32::from_be_bytes(*b"airp");

        match fourcc {
            BLTN => Self::BuiltIn,
            HDMI | DP => Self::Hdmi,
            USB => Self::Usb,
            BLUE | BLEA => Self::BluetoothA2dp,
            AIRP => Self::AirPlay,
            _ => Self::BuiltIn,
        }
    }
}

/// Compute exact CoreAudio nominal output latency in milliseconds from hardware frame counts:
/// `(buffer_frames + device_latency + safety_offset + stream_latency) / sample_rate * 1000.0`.
///
/// Matches `m0_carrier.md` §2.2 (`512 + 60 + 48 + 183 = 803 f @ 48 kHz -> 16.73 ms` BuiltIn;
/// `512 + 88 + 320 + 0 = 920 f @ 48 kHz -> 19.17 ms` HDMI).
pub fn measured_latency_ms(
    buffer_frames: u32,
    device_latency: u32,
    safety_offset: u32,
    stream_latency: u32,
    sample_rate: u32,
) -> f64 {
    if sample_rate == 0 {
        return 0.0;
    }
    let total_frames = (buffer_frames as u64)
        + (device_latency as u64)
        + (safety_offset as u64)
        + (stream_latency as u64);
    (total_frames as f64) / (sample_rate as f64) * 1000.0
}

// ---------------------------------------------------------------------------
// Arabic (`ar-SA`) `textRange` word expansion & UTF-16 conversion
// ---------------------------------------------------------------------------

#[inline]
fn is_word_boundary_char(ch: char) -> bool {
    if ch.is_whitespace() {
        return true;
    }
    matches!(
        ch,
        '.' | ','
            | ';'
            | ':'
            | '!'
            | '?'
            | '"'
            | '\''
            | '('
            | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | '<'
            | '>'
            | '/'
            | '\\'
            | '،' // Arabic comma
            | '؛' // Arabic semicolon
            | '؟' // Arabic question mark
            | '。' // CJK period
            | '、' // CJK comma
            | '！'
            | '？'
            | '«'
            | '»'
            | '—'
            | '–'
    )
}

/// Convert a UTF-16 `(location, length)` range (as returned by `AVSpeechSynthesisMarker.textRange`)
/// into a safe UTF-8 byte `Range<usize>` inside `text`, clamping cleanly to character boundaries.
pub fn utf16_range_to_utf8(text: &str, utf16_location: usize, utf16_length: usize) -> Range<usize> {
    let target_start = utf16_location;
    let target_end = utf16_location.saturating_add(utf16_length);

    let mut u16_pos = 0usize;
    let mut byte_start = text.len();
    let mut byte_end = text.len();
    let mut found_start = false;
    let mut found_end = false;

    for (byte_idx, ch) in text.char_indices() {
        if !found_start && u16_pos >= target_start {
            byte_start = byte_idx;
            found_start = true;
        }
        if !found_end && u16_pos >= target_end {
            byte_end = byte_idx;
            found_end = true;
            break;
        }
        u16_pos += ch.len_utf16();
    }

    if !found_start {
        byte_start = text.len();
    }
    if !found_end {
        byte_end = text.len();
    }
    if byte_end < byte_start {
        byte_end = byte_start;
    }
    byte_start..byte_end
}

/// Expand a UTF-8 byte `range` inside `text` to full whitespace/punctuation-delimited word bounds.
///
/// Directly fixes the `ar-SA` (`Majed`) bug measured in `m0_carrier.md` §1.3 where `textRange`
/// slices only prefixed particles (`"بال"` out of `"بالعالم"`, `"ال"` out of `"الكل"`).
/// If the initial slice is pure punctuation/whitespace (e.g. `"."` or `"。"`), it is preserved as-is.
pub fn expand_word_bounds(text: &str, range: Range<usize>) -> Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let start = floor_char_boundary(text, range.start.min(text.len()));
    let end = ceil_char_boundary(text, range.end.min(text.len())).max(start);

    let slice = &text[start..end];
    // Preserve standalone punctuation or empty slices without swallowing adjacent words.
    let has_word_char = slice.chars().any(|c| !is_word_boundary_char(c));
    if !has_word_char {
        return start..end;
    }

    // Expand left while previous char is not a word boundary.
    let mut exp_start = start;
    for (idx, ch) in text[..start].char_indices().rev() {
        if is_word_boundary_char(ch) {
            break;
        }
        exp_start = idx;
    }

    // Expand right while next char is not a word boundary.
    let mut exp_end = end;
    for (rel_idx, ch) in text[end..].char_indices() {
        if is_word_boundary_char(ch) {
            break;
        }
        exp_end = end + rel_idx + ch.len_utf8();
    }

    exp_start..exp_end
}

/// Convenience wrapper: convert UTF-16 `(location, length)` and expand to full word bounds.
pub fn expand_utf16_word_bounds(
    text: &str,
    utf16_location: usize,
    utf16_length: usize,
) -> Range<usize> {
    let raw = utf16_range_to_utf8(text, utf16_location, utf16_length);
    expand_word_bounds(text, raw)
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn ceil_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

// ---------------------------------------------------------------------------
// Japanese (`ja-JP`) bunsetsu dedup/smoothing
// ---------------------------------------------------------------------------

/// Interpolate strictly monotonic timestamps across runs of collapsed duplicate offsets
/// (such as `ja-JP` Kyoko bunsetsu quantization measured in `m0_carrier.md`:
/// `"は"@200200, "全体"@200200`, `"部"@304040, "を"@304040, "表"@304040`,
/// `"し"@378840, "ます"@378840, "。"@378840`).
///
/// Weights interpolation proportionally to each token's UTF-8 character count (min 1)
/// across `[run_start, next_strictly_greater_start)` (or `[run_start, total_duration_secs)`
/// for a trailing run), updating both `start_secs` and `end_secs` cleanly.
pub fn smooth_collapsed_bunsetsu(anchors: &mut [WordAnchor], total_duration_secs: f64) {
    if anchors.is_empty() {
        return;
    }

    let eps = 1e-9;
    let n = anchors.len();
    let mut i = 0usize;

    while i < n {
        let base_t = anchors[i].start_secs;
        let mut j = i + 1;
        while j < n && anchors[j].start_secs <= base_t + eps {
            j += 1;
        }

        let run_len = j - i;
        if run_len >= 2 {
            let next_t = if j < n {
                anchors[j].start_secs
            } else {
                // Trailing collapsed cluster: span cleanly to total_duration_secs (or small fallback).
                let min_span = 0.04 * (run_len as f64);
                if total_duration_secs.is_finite() && total_duration_secs > base_t + eps {
                    total_duration_secs
                } else {
                    base_t + min_span
                }
            };
            let span = (next_t - base_t).max(0.01 * (run_len as f64));

            let weights: Vec<f64> = anchors[i..j]
                .iter()
                .map(|a| (a.text.chars().count().max(1)) as f64)
                .collect();
            let total_w: f64 = weights.iter().sum();

            let mut acc_w = 0.0;
            for (offset, anchor) in anchors[i..j].iter_mut().enumerate() {
                let start = base_t + span * (acc_w / total_w);
                acc_w += weights[offset];
                let end = base_t + span * (acc_w / total_w);
                if offset > 0 {
                    anchor.smoothed = true;
                }
                anchor.start_secs = start;
                anchor.end_secs = end;
            }
        }
        i = j;
    }

    // Recompute clean contiguous `end_secs` for every anchor.
    for idx in 0..n {
        let next_start = if idx + 1 < n {
            anchors[idx + 1].start_secs
        } else if total_duration_secs.is_finite() && total_duration_secs > anchors[idx].start_secs {
            total_duration_secs
        } else {
            anchors[idx].end_secs.max(anchors[idx].start_secs + 0.05)
        };
        anchors[idx].end_secs = next_start.max(anchors[idx].start_secs);
    }
}

// ---------------------------------------------------------------------------
// Word-Anchored Master Clock IR
// ---------------------------------------------------------------------------

/// Word-anchored master clock unifying TTS PCM timing, bookmark/word-index alignment,
/// locale-specific cleanup (`ja-JP` bunsetsu smoothing, `ar-SA` word expansion),
/// and CoreAudio output-latency visual/haptic cue compensation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MasterClock {
    /// Locale tag (e.g. `"en-US"`, `"ja-JP"`, `"ar-SA"`).
    pub locale: String,
    /// Detected macOS voice family.
    pub voice_family: TtsVoiceFamily,
    /// Dynamically observed PCM format from `AVAudioPCMBuffer`.
    pub format: TtsAudioFormat,
    /// Total synthesized audio duration in seconds.
    pub total_duration_secs: f64,
    /// Active bookmark vs word-index alignment mode.
    pub marker_mode: MarkerMode,
    /// Strictly monotonic word anchors.
    pub words: Vec<WordAnchor>,
    /// Named bookmarks (from SSML `<mark>` or resolved via word-index fallback).
    pub bookmarks: Vec<BookmarkAnchor>,
    /// Active output device class.
    pub device_class: OutputDeviceClass,
    /// Optional exact CoreAudio-measured output latency override in milliseconds.
    pub measured_output_latency_ms: Option<f64>,
}

impl MasterClock {
    /// Build a `MasterClock` directly from captured `AVSpeechSynthesizer.write` markers,
    /// dynamic `TtsAudioFormat`, total captured PCM bytes, source text, and optional
    /// `(bookmark_name, word_index)` fallback map for Siri Natural / Eloquence voices.
    #[allow(clippy::too_many_arguments)]
    pub fn from_tts_markers(
        locale: impl Into<String>,
        voice_identifier: &str,
        format: TtsAudioFormat,
        total_pcm_bytes: u64,
        source_text: &str,
        raw_markers: &[RawTtsMarker],
        expected_bookmark_word_indices: &[(String, usize)],
        device_class: OutputDeviceClass,
    ) -> Self {
        let locale = locale.into();
        let voice_family = TtsVoiceFamily::from_voice_identifier(voice_identifier);
        let total_duration_secs = format.total_bytes_to_secs(total_pcm_bytes);
        let is_arabic = locale.to_ascii_lowercase().starts_with("ar");

        let mut words = Vec::new();
        let mut raw_bookmarks = Vec::new();

        for m in raw_markers {
            match m.kind {
                RawTtsMarkerKind::Word => {
                    let start_secs =
                        byte_offset_to_secs(m.byte_offset, format.bytes_per_frame, format.sample_rate);
                    let utf8_range = if is_arabic {
                        expand_utf16_word_bounds(source_text, m.utf16_location, m.utf16_length)
                    } else {
                        utf16_range_to_utf8(source_text, m.utf16_location, m.utf16_length)
                    };
                    let text = source_text
                        .get(utf8_range.clone())
                        .unwrap_or_default()
                        .to_string();
                    let word_index = words.len();
                    words.push(WordAnchor {
                        word_index,
                        raw_byte_offset: m.byte_offset,
                        start_secs,
                        end_secs: start_secs,
                        utf8_range,
                        text,
                        smoothed: false,
                    });
                }
                RawTtsMarkerKind::Bookmark => {
                    if let Some(name) = &m.bookmark_name {
                        let at_secs = byte_offset_to_secs(
                            m.byte_offset,
                            format.bytes_per_frame,
                            format.sample_rate,
                        );
                        raw_bookmarks.push(BookmarkAnchor {
                            name: name.clone(),
                            at_secs,
                            word_index: None,
                        });
                    }
                }
                RawTtsMarkerKind::Sentence => {}
            }
        }

        // Smooth collapsed duplicate offsets (always safe: leaves strictly monotonic sequences untouched
        // and fixes `ja-JP` Kyoko bunsetsu clusters!).
        smooth_collapsed_bunsetsu(&mut words, total_duration_secs);

        let marker_mode = MarkerMode::resolve(
            voice_family,
            raw_bookmarks.len(),
            expected_bookmark_word_indices.len(),
        );

        let bookmarks = match marker_mode {
            MarkerMode::Bookmark => {
                // Attach nearest word_index to each observed bookmark for cross-referencing.
                raw_bookmarks
                    .into_iter()
                    .map(|mut bm| {
                        bm.word_index = nearest_word_index(&words, bm.at_secs);
                        bm
                    })
                    .collect()
            }
            MarkerMode::WordIndexFallback => expected_bookmark_word_indices
                .iter()
                .filter_map(|(name, idx)| {
                    if words.is_empty() {
                        return None;
                    }
                    let clamped_idx = (*idx).min(words.len() - 1);
                    let at_secs = if *idx >= words.len() {
                        words[clamped_idx].end_secs
                    } else {
                        words[clamped_idx].start_secs
                    };
                    Some(BookmarkAnchor {
                        name: name.clone(),
                        at_secs,
                        word_index: Some(clamped_idx),
                    })
                })
                .collect(),
        };

        Self {
            locale,
            voice_family,
            format,
            total_duration_secs,
            marker_mode,
            words,
            bookmarks,
            device_class,
            measured_output_latency_ms: None,
        }
    }

    /// Attach a live CoreAudio-measured output latency (from `measured_latency_ms`).
    pub fn with_measured_output_latency_ms(mut self, latency_ms: f64) -> Self {
        if latency_ms.is_finite() && latency_ms >= 0.0 {
            self.measured_output_latency_ms = Some(latency_ms);
        }
        self
    }

    /// Update the active output device class and optional live CoreAudio latency measurement.
    pub fn set_output_device(
        &mut self,
        device_class: OutputDeviceClass,
        measured_latency_ms: Option<f64>,
    ) {
        self.device_class = device_class;
        self.measured_output_latency_ms =
            measured_latency_ms.filter(|ms| ms.is_finite() && *ms >= 0.0);
    }

    /// Effective output latency in milliseconds (prefers live CoreAudio measurement if set,
    /// otherwise uses the honest nominal latency for `self.device_class`).
    pub fn output_latency_ms(&self) -> f64 {
        self.measured_output_latency_ms
            .unwrap_or_else(|| self.device_class.nominal_latency_ms())
    }

    /// Compute when a visual or haptic cue anchored at `audio_anchor_ms` should fire in wallclock
    /// playback time so it lands simultaneously with what reaches the listener's ears:
    /// `visual_cue_ms = audio_anchor_ms + output_latency_ms`.
    pub fn visual_cue_ms(&self, audio_anchor_ms: f64) -> f64 {
        audio_anchor_ms + self.output_latency_ms()
    }

    /// Compute how early (in ms) audio must be dispatched ahead of a target visual/haptic beat:
    /// equals `output_latency_ms()`.
    pub fn audio_dispatch_lead_ms(&self) -> f64 {
        self.output_latency_ms()
    }

    /// Convert current playback wallclock time (ms since audio playback started) to the audible
    /// timeline position reaching the user's ears right now:
    /// `(playback_wallclock_ms - output_latency_ms).max(0.0)`.
    pub fn audible_time_ms(&self, playback_wallclock_ms: f64) -> f64 {
        (playback_wallclock_ms - self.output_latency_ms()).max(0.0)
    }

    /// Return the currently audible `WordAnchor` at `playback_wallclock_ms`, accounting for
    /// active output device latency.
    pub fn active_word_at(&self, playback_wallclock_ms: f64) -> Option<&WordAnchor> {
        if self.words.is_empty() || !playback_wallclock_ms.is_finite() {
            return None;
        }
        let audible_secs = self.audible_time_ms(playback_wallclock_ms) / 1000.0;
        if audible_secs < self.words[0].start_secs {
            return None;
        }
        let idx = self
            .words
            .partition_point(|w| w.start_secs <= audible_secs)
            .saturating_sub(1);
        let candidate = &self.words[idx];
        (audible_secs <= candidate.end_secs + 1e-6).then_some(candidate)
    }

    /// Look up a named bookmark's audio-timeline timestamp in milliseconds.
    pub fn bookmark_audio_ms(&self, name: &str) -> Option<f64> {
        self.bookmarks
            .iter()
            .find(|b| b.name == name)
            .map(|b| b.at_secs * 1000.0)
    }

    /// Look up a named bookmark's latency-compensated visual/haptic cue time in milliseconds.
    pub fn bookmark_visual_cue_ms(&self, name: &str) -> Option<f64> {
        self.bookmark_audio_ms(name)
            .map(|ms| self.visual_cue_ms(ms))
    }
}

fn nearest_word_index(words: &[WordAnchor], at_secs: f64) -> Option<usize> {
    if words.is_empty() {
        return None;
    }
    let idx = words.partition_point(|w| w.start_secs <= at_secs);
    if idx == 0 {
        Some(0)
    } else if idx >= words.len() {
        Some(words.len() - 1)
    } else {
        let prev_d = (at_secs - words[idx - 1].start_secs).abs();
        let curr_d = (words[idx].start_secs - at_secs).abs();
        if prev_d <= curr_d {
            Some(idx - 1)
        } else {
            Some(idx)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64, eps: f64) {
        assert!(
            (a - b).abs() <= eps,
            "expected {a} within {eps} of {b} (diff={})",
            (a - b).abs()
        );
    }

    #[test]
    fn dynamic_sample_rates_and_byte_offset_to_secs() {
        // Exact measurements from m0_carrier.md §1.2:
        // Compact en-US (22050 Hz, 4B/f): 287,456 B -> 3.259138 s
        approx(byte_offset_to_secs(287_456, 4, 22_050), 3.259_138, 1e-4);
        // Siri Natural Enhanced (48000 Hz, 4B/f): 619,888 B -> 3.228583 s
        approx(byte_offset_to_secs(619_888, 4, 48_000), 3.228_583, 1e-4);
        // Eloquence (16000 Hz, 4B/f): 247,068 B -> 3.8604375 s
        approx(byte_offset_to_secs(247_068, 4, 16_000), 3.860_437_5, 1e-4);

        // Round-trip secs -> frame-aligned bytes
        let b = secs_to_byte_offset(1.5, 4, 48_000);
        assert_eq!(b, 1.5_f64 as u64 * 48_000 * 4 + 24_000 * 4);
        approx(byte_offset_to_secs(b, 4, 48_000), 1.5, 1e-9);
    }

    #[test]
    fn marker_mode_switches_between_compact_bookmark_and_siri_word_fallback() {
        let text = "Fractions represent part of a whole";
        let words_utf16: Vec<(usize, usize, u64)> = vec![
            (0, 9, 0),
            (10, 9, 120_000),
            (20, 4, 240_000),
            (25, 2, 310_000),
            (28, 1, 350_000),
            (30, 5, 400_000),
        ];

        // Case 1: Compact voice emits SSML <mark> bookmarks
        let mut compact_markers: Vec<RawTtsMarker> = words_utf16
            .iter()
            .map(|&(loc, len, off)| RawTtsMarker {
                kind: RawTtsMarkerKind::Word,
                byte_offset: off,
                utf16_location: loc,
                utf16_length: len,
                bookmark_name: None,
            })
            .collect();
        compact_markers.push(RawTtsMarker {
            kind: RawTtsMarkerKind::Bookmark,
            byte_offset: 240_000,
            utf16_location: 0,
            utf16_length: 0,
            bookmark_name: Some("beat_part".to_string()),
        });

        let expected = vec![("beat_part".to_string(), 2)];
        let compact_clock = MasterClock::from_tts_markers(
            "en-US",
            "com.apple.voice.compact.en-US.Samantha",
            TtsAudioFormat::mono_f32(22_050),
            287_456,
            text,
            &compact_markers,
            &expected,
            OutputDeviceClass::BuiltIn,
        );
        assert_eq!(compact_clock.voice_family, TtsVoiceFamily::Compact);
        assert_eq!(compact_clock.marker_mode, MarkerMode::Bookmark);
        assert_eq!(compact_clock.bookmarks.len(), 1);
        approx(
            compact_clock.bookmark_audio_ms("beat_part").unwrap(),
            byte_offset_to_secs(240_000, 4, 22_050) * 1000.0,
            1e-6,
        );

        // Case 2: Siri Natural Enhanced (48 kHz) drops ALL bookmarks -> WordIndexFallback!
        let siri_markers: Vec<RawTtsMarker> = words_utf16
            .iter()
            .map(|&(loc, len, off)| RawTtsMarker {
                kind: RawTtsMarkerKind::Word,
                byte_offset: off,
                utf16_location: loc,
                utf16_length: len,
                bookmark_name: None,
            })
            .collect();
        let siri_clock = MasterClock::from_tts_markers(
            "en-US",
            "com.apple.siri.natural.Nora",
            TtsAudioFormat::mono_f32(48_000),
            619_888,
            text,
            &siri_markers,
            &expected,
            OutputDeviceClass::BuiltIn,
        );
        assert_eq!(siri_clock.voice_family, TtsVoiceFamily::SiriNatural);
        assert_eq!(siri_clock.marker_mode, MarkerMode::WordIndexFallback);
        assert_eq!(siri_clock.format.sample_rate, 48_000);
        assert_eq!(siri_clock.bookmarks.len(), 1);
        assert_eq!(siri_clock.bookmarks[0].word_index, Some(2));
        approx(
            siri_clock.bookmark_audio_ms("beat_part").unwrap(),
            byte_offset_to_secs(240_000, 4, 48_000) * 1000.0,
            1e-6,
        );
    }

    #[test]
    fn ja_jp_bunsetsu_dedup_smoothing_produces_strictly_monotonic_timestamps() {
        // Real Kyoko ja-JP collapsed offsets from m0_carrier.md §1.3:
        // "は"@200200, "全体"@200200, "部"@304040, "を"@304040, "表"@304040, "し"@378840, "ます"@378840, "。"@378840
        let text = "は全体部を表します。";
        let tokens: &[(&str, u64)] = &[
            ("は", 200_200),
            ("全体", 200_200),
            ("部", 304_040),
            ("を", 304_040),
            ("表", 304_040),
            ("し", 378_840),
            ("ます", 378_840),
            ("。", 378_840),
        ];

        let mut u16_cursor = 0usize;
        let mut raw = Vec::new();
        for &(tok, off) in tokens {
            let len16: usize = tok.chars().map(char::len_utf16).sum();
            raw.push(RawTtsMarker {
                kind: RawTtsMarkerKind::Word,
                byte_offset: off,
                utf16_location: u16_cursor,
                utf16_length: len16,
                bookmark_name: None,
            });
            u16_cursor += len16;
        }

        let clock = MasterClock::from_tts_markers(
            "ja-JP",
            "com.apple.voice.compact.ja-JP.Kyoko",
            TtsAudioFormat::mono_f32(22_050),
            394_848,
            text,
            &raw,
            &[],
            OutputDeviceClass::BuiltIn,
        );
        assert_eq!(clock.words.len(), tokens.len());

        // Every adjacent word must now be STRICTLY monotonic!
        for w in clock.words.windows(2) {
            assert!(
                w[1].start_secs > w[0].start_secs,
                "expected strictly monotonic timestamps: {:?} vs {:?}",
                w[0],
                w[1]
            );
            approx(w[0].end_secs, w[1].start_secs, 1e-9);
        }
        // Duplicate followers should be flagged as smoothed.
        assert!(!clock.words[0].smoothed);
        assert!(clock.words[1].smoothed);
        assert!(!clock.words[2].smoothed);
        assert!(clock.words[3].smoothed);
        assert!(clock.words[4].smoothed);
        assert!(clock.words[6].smoothed);
        assert!(clock.words[7].smoothed);
        // Trailing token stays within total_duration_secs
        assert!(clock.words.last().unwrap().end_secs <= clock.total_duration_secs + 1e-6);
    }

    #[test]
    fn ar_sa_text_range_expands_truncated_prefixes_to_full_words() {
        // Real Majed ar-SA quirk from m0_carrier.md §1.3:
        // "مرحبا بالعالم. الكل مهم." where TTS reports "بال" instead of "بالعالم" and "ال" instead of "الكل".
        let text = "مرحبا بالعالم. الكل مهم.";
        let bal_byte = text.find("بال").unwrap();
        let bal_len = "بال".len();
        let expanded_bal = expand_word_bounds(text, bal_byte..bal_byte + bal_len);
        assert_eq!(&text[expanded_bal], "بالعالم");

        let al_byte = text.find("الكل").unwrap();
        let al_len = "ال".len();
        let expanded_al = expand_word_bounds(text, al_byte..al_byte + al_len);
        assert_eq!(&text[expanded_al], "الكل");

        // Also test full MasterClock integration using UTF-16 ranges!
        let bal_u16: usize = text[..bal_byte].chars().map(char::len_utf16).sum();
        let bal_u16_len: usize = "بال".chars().map(char::len_utf16).sum();
        let al_u16: usize = text[..al_byte].chars().map(char::len_utf16).sum();
        let al_u16_len: usize = "ال".chars().map(char::len_utf16).sum();

        let raw = vec![
            RawTtsMarker {
                kind: RawTtsMarkerKind::Word,
                byte_offset: 40_000,
                utf16_location: bal_u16,
                utf16_length: bal_u16_len,
                bookmark_name: None,
            },
            RawTtsMarker {
                kind: RawTtsMarkerKind::Word,
                byte_offset: 120_000,
                utf16_location: al_u16,
                utf16_length: al_u16_len,
                bookmark_name: None,
            },
        ];

        let clock = MasterClock::from_tts_markers(
            "ar-SA",
            "com.apple.voice.compact.ar-001.Majed",
            TtsAudioFormat::mono_f32(22_050),
            240_000,
            text,
            &raw,
            &[],
            OutputDeviceClass::BuiltIn,
        );
        assert_eq!(clock.words[0].text, "بالعالم");
        assert_eq!(clock.words[1].text, "الكل");
    }

    #[test]
    fn output_latency_compensation_shifts_cues_honestly_per_device_class() {
        // CoreAudio measurements from m0_carrier.md §2.2
        approx(measured_latency_ms(512, 60, 48, 183, 48_000), 16.729_167, 1e-3);
        approx(measured_latency_ms(512, 88, 320, 0, 48_000), 19.166_667, 1e-3);

        assert_eq!(
            OutputDeviceClass::from_coreaudio_transport(u32::from_be_bytes(*b"bltn")),
            OutputDeviceClass::BuiltIn
        );
        assert_eq!(
            OutputDeviceClass::from_coreaudio_transport(u32::from_be_bytes(*b"hdmi")),
            OutputDeviceClass::Hdmi
        );
        assert_eq!(
            OutputDeviceClass::from_coreaudio_transport(u32::from_be_bytes(*b"usb ")),
            OutputDeviceClass::Usb
        );
        assert_eq!(
            OutputDeviceClass::from_coreaudio_transport(u32::from_be_bytes(*b"blue")),
            OutputDeviceClass::BluetoothA2dp
        );
        assert_eq!(
            OutputDeviceClass::from_coreaudio_transport(u32::from_be_bytes(*b"airp")),
            OutputDeviceClass::AirPlay
        );

        let text = "one two";
        let raw = vec![
            RawTtsMarker {
                kind: RawTtsMarkerKind::Word,
                byte_offset: 0,
                utf16_location: 0,
                utf16_length: 3,
                bookmark_name: None,
            },
            RawTtsMarker {
                kind: RawTtsMarkerKind::Word,
                byte_offset: 96_000, // 0.5 s at 48 kHz * 4 B/f
                utf16_location: 4,
                utf16_length: 3,
                bookmark_name: None,
            },
        ];

        let mut clock = MasterClock::from_tts_markers(
            "en-US",
            "com.apple.siri.natural.Nora",
            TtsAudioFormat::mono_f32(48_000),
            192_000,
            text,
            &raw,
            &[],
            OutputDeviceClass::BuiltIn,
        );
        approx(clock.visual_cue_ms(500.0), 516.73, 0.05);

        // Switch to Bluetooth A2DP (~200 ms within 150-250 ms)
        clock.set_output_device(OutputDeviceClass::BluetoothA2dp, None);
        assert!((150.0..=250.0).contains(&clock.output_latency_ms()));
        approx(clock.visual_cue_ms(500.0), 700.0, 0.05);
        // At wallclock 650 ms, audible position is 450 ms -> still on word "one"!
        assert_eq!(clock.active_word_at(650.0).unwrap().text, "one");
        // At wallclock 720 ms, audible position is 520 ms -> now on word "two"!
        assert_eq!(clock.active_word_at(720.0).unwrap().text, "two");

        // Switch to AirPlay (~2000 ms)
        clock.set_output_device(OutputDeviceClass::AirPlay, None);
        approx(clock.visual_cue_ms(500.0), 2500.0, 0.05);
        approx(clock.audio_dispatch_lead_ms(), 2000.0, 0.05);
    }
}
