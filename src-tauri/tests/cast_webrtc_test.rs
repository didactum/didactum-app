#[path = "../src/cast_webrtc.rs"]
#[allow(dead_code)]
mod cast_webrtc;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cast_webrtc::{
    is_stop_control_message, H264RtpDepacketizer, WebRtcCastSession, CONTROL_CHANNEL_LABEL,
    H264_CONSTRAINED_BASELINE_PROFILE_ID,
};
use str0m::change::{SdpAnswer, SdpPendingOffer};
use str0m::channel::ChannelId;
use str0m::media::{Direction, Frequency, MediaKind, MediaTime, Mid, Pt};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::net::UdpSocket;

struct LoopbackOfferer {
    rtc: Rtc,
    socket: UdpSocket,
    local_addr: SocketAddr,
    video_mid: Mid,
    control_id: ChannelId,
    pending: Option<SdpPendingOffer>,
}

impl LoopbackOfferer {
    async fn create_offer() -> (Self, String) {
        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            .await
            .expect("bind offerer UDP socket");
        let local_addr = socket.local_addr().expect("offerer local_addr");

        let mut cfg = Rtc::builder().clear_codecs();
        cfg.codec_config().add_h264(
            Pt::new_with_value(102),
            None,
            true,
            H264_CONSTRAINED_BASELINE_PROFILE_ID,
        );
        let mut rtc = cfg.build(Instant::now());
        rtc.add_local_candidate(
            Candidate::host(local_addr, Protocol::Udp).expect("offerer host candidate"),
        );

        let mut api = rtc.sdp_api();
        let video_mid = api.add_media(MediaKind::Video, Direction::SendOnly, None, None, None);
        let control_id = api.add_channel(CONTROL_CHANNEL_LABEL.to_string());
        let (offer, pending) = api.apply().expect("offerer SDP apply");
        let offer_sdp = offer.to_sdp_string();

        (
            Self {
                rtc,
                socket,
                local_addr,
                video_mid,
                control_id,
                pending: Some(pending),
            },
            offer_sdp,
        )
    }

    fn accept_answer(&mut self, answer_sdp: &str) {
        let answer = SdpAnswer::from_sdp_string(answer_sdp).expect("parse SDP answer");
        let pending = self.pending.take().expect("pending offer");
        self.rtc
            .sdp_api()
            .accept_answer(pending, answer)
            .expect("offerer accept_answer");
    }

    /// Pumps the offerer's Sans-IO loop until `pred` returns `true` or `deadline` expires.
    async fn drive_until<F>(
        &mut self,
        deadline: Instant,
        mut on_event: F,
    ) -> Result<(), &'static str>
    where
        F: FnMut(&Event) -> bool,
    {
        let mut buf = vec![0u8; 65_535];
        while Instant::now() < deadline {
            let next_timeout = loop {
                if !self.rtc.is_alive() {
                    return Err("offerer rtc closed unexpectedly");
                }
                match self.rtc.poll_output().expect("offerer poll_output") {
                    Output::Timeout(t) => break t,
                    Output::Transmit(tx) => {
                        let _ = self.socket.send_to(&tx.contents, tx.destination).await;
                    }
                    Output::Event(ev) => {
                        if on_event(&ev) {
                            return Ok(());
                        }
                    }
                }
            };

            let wake = next_timeout.min(deadline);
            let wait = wake.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                let _ = self.rtc.handle_input(Input::Timeout(Instant::now()));
                continue;
            }

            tokio::select! {
                res = self.socket.recv_from(&mut buf) => {
                    if let Ok((len, src)) = res {
                        if len > 0 {
                            if let Ok(rec) = Receive::new(Protocol::Udp, src, self.local_addr, &buf[..len]) {
                                let input = Input::Receive(Instant::now(), rec);
                                if self.rtc.accepts(&input) {
                                    let _ = self.rtc.handle_input(input);
                                }
                            }
                        }
                    }
                }
                _ = tokio::time::sleep(wait) => {
                    let _ = self.rtc.handle_input(Input::Timeout(Instant::now()));
                }
            }
        }
        Err("timed out waiting for WebRTC event")
    }
}

#[tokio::test]
async fn sdp_offer_negotiates_lan_host_candidate_and_h264_42e01f() {
    let (mut offerer, offer_sdp) = LoopbackOfferer::create_offer().await;
    let on_h264 = Arc::new(|_: &[u8]| {});
    let on_stop = Arc::new(|| {});

    let (mut session, answer_sdp) = WebRtcCastSession::accept_offer(
        &offer_sdp,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        on_h264,
        on_stop,
    )
    .expect("accept_offer should succeed");

    let bound = session.local_addr();
    assert_eq!(bound.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert_ne!(bound.port(), 0);
    assert!(answer_sdp.contains("m=video "), "answer must include video m-line: {answer_sdp}");
    assert!(answer_sdp.contains("H264/90000"), "answer must negotiate H264/90000: {answer_sdp}");
    assert!(
        answer_sdp.to_ascii_lowercase().contains("42e01f"),
        "answer must negotiate Constrained Baseline 42e01f: {answer_sdp}"
    );
    assert!(
        answer_sdp.contains("typ host") && answer_sdp.contains("127.0.0.1"),
        "answer must include LAN host ICE candidate: {answer_sdp}"
    );
    assert!(
        answer_sdp.contains(&bound.port().to_string()),
        "answer candidate must advertise bound UDP port {}: {answer_sdp}",
        bound.port()
    );
    assert!(
        answer_sdp.contains("webrtc-datachannel"),
        "answer must negotiate control DataChannel: {answer_sdp}"
    );

    // Verify the offerer accepts our generated SDP answer cleanly.
    offerer.accept_answer(&answer_sdp);

    session.stop().await;
    assert!(session.is_closed(), "session must be closed after stop()");
}

#[test]
fn h264_depacketizer_reassembles_single_nal_stapa_and_fua_into_annexb() {
    let mut depkt = H264RtpDepacketizer::new();

    // 1. Single NAL: SPS (type 7) + PPS (type 8) in one access unit (ts=90000).
    let sps = [0x67u8, 0x42, 0xe0, 0x1f, 0x96, 0x54];
    let pps = [0x68u8, 0xce, 0x3c, 0x80];
    assert!(depkt.push_rtp(1, 90_000, false, &sps).is_empty());
    let frames = depkt.push_rtp(2, 90_000, true, &pps);
    assert_eq!(frames.len(), 1);
    let mut expected_param_sets = vec![0x00, 0x00, 0x00, 0x01];
    expected_param_sets.extend_from_slice(&sps);
    expected_param_sets.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    expected_param_sets.extend_from_slice(&pps);
    assert_eq!(frames[0], expected_param_sets);

    // 2. STAP-A (type 24) aggregating SPS + PPS in one packet (ts=93000).
    let mut stapa = vec![24u8];
    stapa.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    stapa.extend_from_slice(&sps);
    stapa.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    stapa.extend_from_slice(&pps);
    let stap_frames = depkt.push_rtp(3, 93_000, true, &stapa);
    assert_eq!(stap_frames, vec![expected_param_sets]);

    // 3. FU-A fragmented IDR NAL (nal header 0x65 = NRI 3, type 5) split across 3 packets.
    let fu_indicator = (0x65 & 0xE0) | 28; // 0x7C
    let frag_start = [fu_indicator, 0x80 | 0x05, 0xAA, 0xBB, 0xCC];
    let frag_mid = [fu_indicator, 0x05, 0xDD, 0xEE];
    let frag_end = [fu_indicator, 0x40 | 0x05, 0xFF, 0x11];
    assert!(depkt.push_rtp(4, 96_000, false, &frag_start).is_empty());
    assert!(depkt.push_rtp(5, 96_000, false, &frag_mid).is_empty());
    let idr_frames = depkt.push_rtp(6, 96_000, true, &frag_end);
    assert_eq!(
        idr_frames,
        vec![vec![0x00, 0x00, 0x00, 0x01, 0x65, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF, 0x11]]
    );

    // 4. Scar guard: dropped middle FU-A packet (seq gap 10 -> 12) discards corrupted NAL cleanly.
    let bad_start = [fu_indicator, 0x80 | 0x05, 0x10, 0x20];
    let bad_end_after_gap = [fu_indicator, 0x40 | 0x05, 0x30, 0x40];
    assert!(depkt.push_rtp(10, 99_000, false, &bad_start).is_empty());
    assert!(
        depkt.push_rtp(12, 99_000, true, &bad_end_after_gap).is_empty(),
        "FU-A with sequence gap must not emit corrupted Annex-B frame"
    );

    // Subsequent clean single NAL still emits properly after gap recovery.
    let clean_slice = [0x41u8, 0x9a, 0x01, 0x02];
    let recovered = depkt.push_rtp(13, 102_000, true, &clean_slice);
    assert_eq!(recovered, vec![vec![0x00, 0x00, 0x00, 0x01, 0x41, 0x9a, 0x01, 0x02]]);
}

#[test]
fn stop_control_message_parser_handles_stop_json_and_ignores_other_messages() {
    assert!(is_stop_control_message(br#"{"type":"stop"}"#));
    assert!(is_stop_control_message(br#" { "type" : "STOP" } "#));
    assert!(is_stop_control_message(br#"{"type":"ended"}"#));
    assert!(is_stop_control_message(b"stop"));
    assert!(!is_stop_control_message(br#"{"type":"ping"}"#));
    assert!(!is_stop_control_message(b"not-json"));
    assert!(!is_stop_control_message(&[0xFF, 0xFE, 0x00]));
}

#[tokio::test]
async fn live_webrtc_loopback_streams_h264_annexb_and_sends_receiver_stop_over_datachannel() {
    let (mut offerer, offer_sdp) = LoopbackOfferer::create_offer().await;
    let received_frames: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let frames_cb = Arc::clone(&received_frames);
    let remote_stop_called = Arc::new(AtomicBool::new(false));
    let stop_cb = Arc::clone(&remote_stop_called);

    let (mut session, answer_sdp) = WebRtcCastSession::accept_offer(
        &offer_sdp,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        Arc::new(move |annexb| {
            frames_cb.lock().unwrap().push(annexb.to_vec());
        }),
        Arc::new(move || {
            stop_cb.store(true, Ordering::Release);
        }),
    )
    .expect("accept_offer");

    let bound_addr = session.local_addr();
    offerer.accept_answer(&answer_sdp);

    // Wait for ICE + DTLS + SCTP DataChannel ("control") to open on the offerer side.
    let deadline = Instant::now() + Duration::from_secs(5);
    let control_id = offerer.control_id;
    let mut channel_opened = false;
    offerer
        .drive_until(deadline, |ev| {
            if let Event::ChannelOpen(id, _) = ev {
                if *id == control_id {
                    channel_opened = true;
                }
            }
            channel_opened
        })
        .await
        .expect("control DataChannel should open over loopback WebRTC");

    // Stream a large H.264 Annex-B IDR frame (SPS + PPS + 2600-byte IDR so str0m emits
    // both single-NAL/STAP-A and FU-A fragmented RTP packets over real SRTP!)
    // followed by a small single-NAL slice at the next RTP timestamp.
    let mut idr_annexb = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xe0, 0x1f, // SPS
        0x00, 0x00, 0x00, 0x01, 0x68, 0xce, 0x3c, 0x80, // PPS
        0x00, 0x00, 0x00, 0x01, 0x65, // IDR slice header
    ];
    for i in 0..2600usize {
        idr_annexb.push(((i * 31 + 7) & 0xFF) as u8);
    }
    let slice_annexb = vec![0x00, 0x00, 0x00, 0x01, 0x41, 0x9a, 0x22, 0x33, 0x44];

    {
        let writer = offerer.rtc.writer(offerer.video_mid).expect("video writer");
        let pt = writer
            .payload_params()
            .next()
            .expect("negotiated H.264 payload params")
            .pt();
        writer
            .write(
                pt,
                Instant::now(),
                MediaTime::new(90_000, Frequency::NINETY_KHZ),
                idr_annexb.clone(),
            )
            .expect("write H.264 IDR frame");
    }
    {
        let writer = offerer.rtc.writer(offerer.video_mid).expect("video writer");
        let pt = writer
            .payload_params()
            .next()
            .expect("negotiated H.264 payload params")
            .pt();
        writer
            .write(
                pt,
                Instant::now(),
                MediaTime::new(93_000, Frequency::NINETY_KHZ),
                slice_annexb.clone(),
            )
            .expect("write H.264 P-slice frame");
    }

    // Pump loopback until receiver callback receives both reassembled Annex-B frames.
    let recv_ref = Arc::clone(&received_frames);
    let video_deadline = Instant::now() + Duration::from_secs(3);
    let _ = offerer
        .drive_until(video_deadline, |_| recv_ref.lock().unwrap().len() >= 2)
        .await;

    let got = received_frames.lock().unwrap().clone();
    assert_eq!(got.len(), 2, "receiver must emit both depacketized H.264 Annex-B frames");
    assert_eq!(
        got[0], idr_annexb,
        "SRTP H.264 SPS+PPS+FU-A IDR reassembly must match original Annex-B payload byte-for-byte"
    );
    assert_eq!(
        got[1], slice_annexb,
        "SRTP H.264 single-NAL slice must match original Annex-B payload byte-for-byte"
    );

    // Trigger receiver-side stop() concurrently while pumping offerer to verify {"type":"stop"} arrives!
    let stop_task = tokio::spawn(async move {
        let started = Instant::now();
        session.stop().await;
        (session, started.elapsed())
    });

    let mut received_stop_json = false;
    let stop_deadline = Instant::now() + Duration::from_secs(2);
    offerer
        .drive_until(stop_deadline, |ev| {
            if let Event::ChannelData(data) = ev {
                if is_stop_control_message(&data.data) {
                    received_stop_json = true;
                    return true;
                }
            }
            false
        })
        .await
        .expect("offerer must receive {\"type\":\"stop\"} on DataChannel when receiver stops");

    assert!(received_stop_json);
    let (session, stop_elapsed) = stop_task.await.expect("stop task join");
    assert!(session.is_closed(), "session must be closed after stop()");
    assert!(
        stop_elapsed < Duration::from_millis(250),
        "session.stop() should flush and tear down quickly, took {stop_elapsed:?}"
    );
    assert!(
        !remote_stop_called.load(Ordering::Acquire),
        "local stop() should not spuriously invoke on_remote_stop"
    );

    // Verify UDP socket was cleanly released by re-binding the exact same local address.
    let rebind = UdpSocket::bind(bound_addr).await;
    assert!(
        rebind.is_ok(),
        "UDP socket {bound_addr} must be released after stop(): {rebind:?}"
    );
}

#[tokio::test]
async fn remote_stop_message_on_datachannel_triggers_callback_and_teardown() {
    let (mut offerer, offer_sdp) = LoopbackOfferer::create_offer().await;
    let remote_stop_called = Arc::new(AtomicBool::new(false));
    let stop_cb = Arc::clone(&remote_stop_called);

    let (mut session, answer_sdp) = WebRtcCastSession::accept_offer(
        &offer_sdp,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        Arc::new(|_| {}),
        Arc::new(move || {
            stop_cb.store(true, Ordering::Release);
        }),
    )
    .expect("accept_offer");

    offerer.accept_answer(&answer_sdp);

    let open_deadline = Instant::now() + Duration::from_secs(5);
    let control_id = offerer.control_id;
    offerer
        .drive_until(open_deadline, |ev| {
            matches!(ev, Event::ChannelOpen(id, _) if *id == control_id)
        })
        .await
        .expect("control DataChannel should open");

    // Sender sends {"type":"stop"} over the live DataChannel.
    offerer
        .rtc
        .channel(offerer.control_id)
        .expect("control channel")
        .write(false, br#"{"type":"stop"}"#)
        .expect("write stop json");

    let stop_flag = Arc::clone(&remote_stop_called);
    let teardown_deadline = Instant::now() + Duration::from_secs(3);
    let _ = offerer
        .drive_until(teardown_deadline, |_| stop_flag.load(Ordering::Acquire))
        .await;

    assert!(
        remote_stop_called.load(Ordering::Acquire),
        "on_remote_stop callback must fire when sender sends {{\"type\":\"stop\"}}"
    );

    // Wait briefly for the receiver task to finish its clean shutdown after handling remote stop.
    let close_deadline = Instant::now() + Duration::from_secs(1);
    while !session.is_closed() && Instant::now() < close_deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        session.is_closed(),
        "receiver session must tear down cleanly upon remote stop"
    );
    session.stop().await; // idempotent
}
