//! Unified pure-Rust DSP graph (`fundsp 0.23.0`), clean-room Tidal mini-notation parser,
//! physical acoustics synthesis, and word-anchored master clock for Didactum Living Sheet v1.

#![forbid(unsafe_code)]

pub mod clock;
pub mod synth;
pub mod tidal;

pub use clock::{
    byte_offset_to_secs, expand_utf16_word_bounds, expand_word_bounds, measured_latency_ms,
    secs_to_byte_offset, smooth_collapsed_bunsetsu, BookmarkAnchor, MasterClock, MarkerMode,
    OutputDeviceClass, RawTtsMarker, RawTtsMarkerKind, TtsAudioFormat, TtsVoiceFamily, WordAnchor,
};
pub use synth::{
    render_beats, render_doppler, render_events_pcm, render_partials, soft_clip, sonify,
    sonify_curve, sonify_params, SonifyMapping, VoiceKind,
};
pub use tidal::{
    bjorklund, compile_tidal, compile_tidal_with_voice, note_to_hz, parse_tidal, ScheduledEvent,
    TidalError, TidalExpr,
};
