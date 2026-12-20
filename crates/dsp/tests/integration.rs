use didactum_dsp::{
    compile_tidal_with_voice, measured_latency_ms, render_events_pcm, MasterClock, MarkerMode,
    OutputDeviceClass, RawTtsMarker, RawTtsMarkerKind, ScheduledEvent, TtsAudioFormat,
    TtsVoiceFamily, VoiceKind,
};

#[test]
fn end_to_end_tidal_to_fundsp_pcm_with_all_operators() {
    // Exercises sharps, flats, rests, grouping, alternation, polyphony, fast/slow,
    // weights, replication, Euclidean rhythms with rotation, and seeded degrade.
    let pattern = "<[c#4 bb3] [e4 ~ g4]> , pluck:a3(3,8,1) , bell:c5@2!2?0.25";
    let events = compile_tidal_with_voice(pattern, 2, 1000.0, VoiceKind::Sine, 2026)
        .expect("complex pattern should parse and compile");
    assert!(events.len() >= 10);

    // Events must be sorted monotonically by at_ms
    for w in events.windows(2) {
        assert!(w[1].at_ms >= w[0].at_ms);
    }

    let pcm = render_events_pcm(&events, 44_100, 2000.0);
    assert_eq!(pcm.len(), 88_200);
    assert!(pcm.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
    let peak = pcm.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
    assert!(peak > 0.05, "expected audible PCM, got peak={peak}");
}

#[test]
fn end_to_end_eloquence_16khz_fallback_and_haptic_click_cue() {
    let text = "Pitch rises continuously";
    let markers = vec![
        RawTtsMarker {
            kind: RawTtsMarkerKind::Word,
            byte_offset: 0,
            utf16_location: 0,
            utf16_length: 5,
            bookmark_name: None,
        },
        RawTtsMarker {
            kind: RawTtsMarkerKind::Word,
            byte_offset: 32_000, // 0.500 s at 16 kHz * 4 B/f
            utf16_location: 6,
            utf16_length: 5,
            bookmark_name: None,
        },
        RawTtsMarker {
            kind: RawTtsMarkerKind::Word,
            byte_offset: 64_000, // 1.000 s at 16 kHz * 4 B/f
            utf16_location: 12,
            utf16_length: 12,
            bookmark_name: None,
        },
    ];

    let clock = MasterClock::from_tts_markers(
        "en-US",
        "com.apple.eloquence.en-US.Eddy",
        TtsAudioFormat::mono_f32(16_000),
        128_000,
        text,
        &markers,
        &[("rise_cue".to_string(), 1)],
        OutputDeviceClass::Hdmi,
    )
    .with_measured_output_latency_ms(measured_latency_ms(512, 88, 320, 0, 48_000));

    assert_eq!(clock.voice_family, TtsVoiceFamily::Eloquence);
    assert_eq!(clock.marker_mode, MarkerMode::WordIndexFallback);
    assert!((clock.bookmark_audio_ms("rise_cue").unwrap() - 500.0).abs() < 1e-6);
    assert!((clock.bookmark_visual_cue_ms("rise_cue").unwrap() - 519.166_667).abs() < 1e-2);

    // Schedule a continuous pitch rise + MacBook Neo haptic click fallback at the bookmark cue
    let rise_at = clock.bookmark_audio_ms("rise_cue").unwrap();
    let events = vec![
        ScheduledEvent {
            at_ms: rise_at,
            dur_ms: 3.0,
            hz: 1500.0,
            velocity: 0.9,
            voice: VoiceKind::HapticClick,
            cycle: 0,
        },
        ScheduledEvent::sound_rise(rise_at, 500.0, 0.8),
    ];
    let pcm = render_events_pcm(&events, 48_000, 1200.0);
    assert_eq!(pcm.len(), 57_600);
    assert!(pcm.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
}
