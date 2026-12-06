//! Pure-Rust MIT WebRTC LAN H.264 Receiver powered by `str0m` (Sans-IO WebRTC).
//!
//! Enables zero-warning Chromebook / desktop browser screen casting over the local network
//! (100% LAN host ICE candidates, zero cloud video relay) with RFC 6184 H.264 Annex-B
//! depacketization and bidirectional `{"type":"stop"}` teardown over the `"control"` DataChannel.

use std::net::{IpAddr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use str0m::channel::ChannelId;
use str0m::media::Pt;
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

/// H.264 Constrained Baseline profile-level-id (`42e01f`) preferred by Chromebooks and browsers.
pub const H264_CONSTRAINED_BASELINE_PROFILE_ID: u32 = 0x42e01f;
/// H.264 Baseline fallback profile-level-id (`42001f`).
pub const H264_BASELINE_FALLBACK_PROFILE_ID: u32 = 0x42001f;
/// ICE disconnect timeout before tearing down the session automatically.
pub const ICE_DISCONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// Upper bound on UDP flush time when sending `{"type":"stop"}` during [`WebRtcCastSession::stop`].
pub const STOP_FLUSH_TIMEOUT: Duration = Duration::from_millis(50);
/// Default DataChannel label used for bidirectional cast control messages.
pub const CONTROL_CHANNEL_LABEL: &str = "control";

const ANNEX_B_START_CODE: [u8; 4] = [0x00, 0x00, 0x00, 0x01];
const MAX_ACCESS_UNIT_BYTES: usize = 4 * 1024 * 1024;
const STOP_MESSAGE_JSON: &str = r#"{"type":"stop"}"#;
const UDP_RECV_BUF_BYTES: usize = 65_535;

/// Callback invoked for each complete H.264 Annex-B access unit (`00 00 00 01` + NAL units).
pub type AnnexBCallback = Arc<dyn Fn(&[u8]) + Send + Sync>;
/// Callback invoked when the remote sender requests stop or the session disconnects.
pub type RemoteStopCallback = Arc<dyn Fn() + Send + Sync>;

/// RFC 6184 RTP H.264 depacketizer converting single-NAL, STAP-A, and FU-A payloads into
/// Annex-B (`00 00 00 01` + NAL) byte streams.
#[derive(Debug, Default)]
pub struct H264RtpDepacketizer {
    current_timestamp: Option<u32>,
    access_unit: Vec<u8>,
    fu_buffer: Vec<u8>,
    fu_active: bool,
    last_fu_seq: Option<u16>,
}

impl H264RtpDepacketizer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one RTP H.264 packet into the depacketizer and returns zero or more completed
    /// Annex-B access units (`00 00 00 01` + NAL bytes).
    pub fn push_rtp(
        &mut self,
        seq: u16,
        rtp_timestamp: u32,
        marker: bool,
        payload: &[u8],
    ) -> Vec<Vec<u8>> {
        let mut completed = Vec::new();
        if payload.is_empty() {
            return completed;
        }

        if let Some(prev_ts) = self.current_timestamp {
            if prev_ts != rtp_timestamp {
                self.abort_fu();
                if let Some(frame) = self.take_access_unit() {
                    completed.push(frame);
                }
            }
        }
        self.current_timestamp = Some(rtp_timestamp);

        let nal_type = payload[0] & 0x1F;
        match nal_type {
            // Single NAL Unit Packet (RFC 6184 §5.6)
            1..=23 => {
                self.abort_fu();
                self.append_annex_b_nal(payload);
            }
            // STAP-A Single-Time Aggregation Packet (RFC 6184 §5.7.1)
            24 => {
                self.abort_fu();
                let mut offset = 1usize;
                while offset + 2 <= payload.len() {
                    let nalu_len =
                        u16::from_be_bytes([payload[offset], payload[offset + 1]]) as usize;
                    offset += 2;
                    if nalu_len == 0 || offset + nalu_len > payload.len() {
                        break;
                    }
                    self.append_annex_b_nal(&payload[offset..offset + nalu_len]);
                    offset += nalu_len;
                }
            }
            // FU-A Fragmentation Unit (RFC 6184 §5.8)
            28 => {
                if payload.len() < 2 {
                    self.abort_fu();
                } else {
                    let fu_indicator = payload[0];
                    let fu_header = payload[1];
                    let is_start = (fu_header & 0x80) != 0;
                    let is_end = (fu_header & 0x40) != 0;
                    let frag_nal_type = fu_header & 0x1F;
                    let frag_payload = &payload[2..];

                    if is_start {
                        self.abort_fu();
                        let reconstructed_header = (fu_indicator & 0xE0) | frag_nal_type;
                        self.fu_buffer.reserve(4 + 1 + frag_payload.len());
                        self.fu_buffer.extend_from_slice(&ANNEX_B_START_CODE);
                        self.fu_buffer.push(reconstructed_header);
                        self.fu_buffer.extend_from_slice(frag_payload);
                        self.fu_active = true;
                        self.last_fu_seq = Some(seq);
                    } else if self.fu_active {
                        let expected_seq = self.last_fu_seq.map(|prev| prev.wrapping_add(1));
                        if expected_seq == Some(seq)
                            && self.fu_buffer.len() + frag_payload.len() <= MAX_ACCESS_UNIT_BYTES
                        {
                            self.fu_buffer.extend_from_slice(frag_payload);
                            self.last_fu_seq = Some(seq);
                        } else {
                            // Sequence gap or oversized fragment: discard incomplete NAL cleanly.
                            self.abort_fu();
                        }
                    }

                    if is_end && self.fu_active {
                        if self.access_unit.len() + self.fu_buffer.len() <= MAX_ACCESS_UNIT_BYTES {
                            self.access_unit.extend_from_slice(&self.fu_buffer);
                        } else {
                            self.access_unit.clear();
                        }
                        self.abort_fu();
                    }
                }
            }
            _ => {
                // Ignore unsupported/reserved NAL packetization types (e.g. MTAP/FU-B).
                self.abort_fu();
            }
        }

        if marker {
            if let Some(frame) = self.take_access_unit() {
                completed.push(frame);
            }
        }

        completed
    }

    /// Flushes any buffered complete NAL units as an Annex-B frame.
    pub fn flush(&mut self) -> Option<Vec<u8>> {
        self.abort_fu();
        self.take_access_unit()
    }

    fn append_annex_b_nal(&mut self, nal: &[u8]) {
        if nal.is_empty() {
            return;
        }
        let needed = ANNEX_B_START_CODE.len() + nal.len();
        if self.access_unit.len() + needed > MAX_ACCESS_UNIT_BYTES {
            self.access_unit.clear();
            return;
        }
        self.access_unit.extend_from_slice(&ANNEX_B_START_CODE);
        self.access_unit.extend_from_slice(nal);
    }

    fn abort_fu(&mut self) {
        self.fu_buffer.clear();
        self.fu_active = false;
        self.last_fu_seq = None;
    }

    fn take_access_unit(&mut self) -> Option<Vec<u8>> {
        if self.access_unit.is_empty() {
            return None;
        }
        Some(std::mem::take(&mut self.access_unit))
    }
}

/// Returns `true` if a DataChannel payload encodes a cast stop command (`{"type":"stop"}`,
/// `{"type":"ended"}`, or plain `"stop"`).
pub fn is_stop_control_message(payload: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(payload) else {
        return false;
    };
    let trimmed = text.trim();
    if trimmed.eq_ignore_ascii_case("stop") {
        return true;
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return false;
    };
    val.get("type")
        .and_then(|v| v.as_str())
        .is_some_and(|t| t.eq_ignore_ascii_case("stop") || t.eq_ignore_ascii_case("ended"))
}

enum SessionCommand {
    Stop(oneshot::Sender<()>),
}

/// Active LAN WebRTC Cast receiver session backed by `str0m::Rtc` and a dedicated UDP socket task.
pub struct WebRtcCastSession {
    local_addr: SocketAddr,
    cmd_tx: Option<mpsc::Sender<SessionCommand>>,
    task_handle: Option<JoinHandle<()>>,
    closed: Arc<AtomicBool>,
}

impl WebRtcCastSession {
    /// Accepts a remote WebRTC SDP offer on `local_ip:0`, negotiates H.264 (`42e01f`),
    /// binds a local UDP socket with a LAN host ICE candidate, and returns `(session, answer_sdp)`.
    pub fn accept_offer(
        offer_sdp: &str,
        local_ip: IpAddr,
        on_h264_annexb: AnnexBCallback,
        on_remote_stop: RemoteStopCallback,
    ) -> Result<(Self, String), String> {
        Self::accept_offer_with_timeout(
            offer_sdp,
            local_ip,
            ICE_DISCONNECT_TIMEOUT,
            on_h264_annexb,
            on_remote_stop,
        )
    }

    /// Same as [`Self::accept_offer`], with a configurable ICE disconnect timeout.
    pub fn accept_offer_with_timeout(
        offer_sdp: &str,
        local_ip: IpAddr,
        ice_disconnect_timeout: Duration,
        on_h264_annexb: AnnexBCallback,
        on_remote_stop: RemoteStopCallback,
    ) -> Result<(Self, String), String> {
        let trimmed_offer = offer_sdp.trim();
        if trimmed_offer.is_empty() {
            return Err("WebRTC SDP offer is empty".to_string());
        }

        let rt_handle = tokio::runtime::Handle::try_current()
            .map_err(|_| "WebRtcCastSession::accept_offer requires a Tokio runtime".to_string())?;

        let offer = str0m::change::SdpOffer::from_sdp_string(trimmed_offer)
            .map_err(|e| format!("invalid WebRTC SDP offer: {e}"))?;

        let std_socket = StdUdpSocket::bind(SocketAddr::new(local_ip, 0))
            .map_err(|e| format!("failed to bind WebRTC UDP socket on {local_ip}:0: {e}"))?;
        let local_addr = std_socket
            .local_addr()
            .map_err(|e| format!("failed to read WebRTC UDP socket address: {e}"))?;
        std_socket
            .set_nonblocking(true)
            .map_err(|e| format!("failed to set WebRTC UDP socket non-blocking: {e}"))?;
        let socket = UdpSocket::from_std(std_socket)
            .map_err(|e| format!("failed to register WebRTC UDP socket with Tokio: {e}"))?;

        let mut cfg = Rtc::builder().clear_codecs().set_rtp_mode(true);
        cfg.codec_config().add_h264(
            Pt::new_with_value(102),
            None,
            true,
            H264_CONSTRAINED_BASELINE_PROFILE_ID,
        );
        cfg.codec_config().add_h264(
            Pt::new_with_value(103),
            None,
            false,
            H264_CONSTRAINED_BASELINE_PROFILE_ID,
        );
        cfg.codec_config().add_h264(
            Pt::new_with_value(104),
            None,
            true,
            H264_BASELINE_FALLBACK_PROFILE_ID,
        );
        let mut rtc = cfg.build(Instant::now());

        let host_candidate = Candidate::host(local_addr, Protocol::Udp)
            .map_err(|e| format!("failed to create LAN host ICE candidate: {e}"))?;
        rtc.add_local_candidate(host_candidate);

        let answer = rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|e| format!("failed to negotiate WebRTC SDP answer: {e}"))?;
        let answer_sdp = answer.to_sdp_string();

        let (cmd_tx, cmd_rx) = mpsc::channel::<SessionCommand>(4);
        let closed = Arc::new(AtomicBool::new(false));
        let closed_for_task = Arc::clone(&closed);

        let task_handle = rt_handle.spawn(run_webrtc_loop(
            rtc,
            socket,
            local_addr,
            ice_disconnect_timeout,
            cmd_rx,
            on_h264_annexb,
            on_remote_stop,
            closed_for_task,
        ));

        Ok((
            Self {
                local_addr,
                cmd_tx: Some(cmd_tx),
                task_handle: Some(task_handle),
                closed,
            },
            answer_sdp,
        ))
    }

    /// Returns the local UDP socket address bound for this WebRTC session.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns `true` once the session UDP loop and `Rtc` instance have shut down.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Sends `{"type":"stop"}` on the open DataChannel, flushes UDP (`<= 50ms`), and tears down
    /// the UDP task and `Rtc` cleanly. Idempotent.
    pub async fn stop(&mut self) {
        if let Some(cmd_tx) = self.cmd_tx.take() {
            let (done_tx, done_rx) = oneshot::channel();
            if cmd_tx.send(SessionCommand::Stop(done_tx)).await.is_ok() {
                let _ = tokio::time::timeout(Duration::from_millis(150), done_rx).await;
            }
        }
        if let Some(handle) = self.task_handle.take() {
            let mut handle = handle;
            if tokio::time::timeout(Duration::from_millis(150), &mut handle)
                .await
                .is_err()
            {
                handle.abort();
                let _ = handle.await;
            }
        }
        self.closed.store(true, Ordering::Release);
    }
}

impl Drop for WebRtcCastSession {
    fn drop(&mut self) {
        self.cmd_tx.take();
        if let Some(handle) = self.task_handle.take() {
            handle.abort();
        }
        self.closed.store(true, Ordering::Release);
    }
}

struct LoopState {
    control_channel: Option<ChannelId>,
    open_channels: Vec<ChannelId>,
    depacketizer: H264RtpDepacketizer,
    disconnected_since: Option<Instant>,
    remote_stop_fired: bool,
    on_h264_annexb: AnnexBCallback,
    on_remote_stop: RemoteStopCallback,
}

impl LoopState {
    fn fire_remote_stop_once(&mut self) {
        if !self.remote_stop_fired {
            self.remote_stop_fired = true;
            (self.on_remote_stop)();
        }
    }

    fn active_control_channel(&self) -> Option<ChannelId> {
        self.control_channel
            .or_else(|| self.open_channels.first().copied())
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_webrtc_loop(
    mut rtc: Rtc,
    socket: UdpSocket,
    local_addr: SocketAddr,
    ice_disconnect_timeout: Duration,
    mut cmd_rx: mpsc::Receiver<SessionCommand>,
    on_h264_annexb: AnnexBCallback,
    on_remote_stop: RemoteStopCallback,
    closed: Arc<AtomicBool>,
) {
    let mut state = LoopState {
        control_channel: None,
        open_channels: Vec::new(),
        depacketizer: H264RtpDepacketizer::new(),
        disconnected_since: None,
        remote_stop_fired: false,
        on_h264_annexb,
        on_remote_stop,
    };

    let mut recv_buf = vec![0u8; UDP_RECV_BUF_BYTES];

    loop {
        let next_timeout = match drain_rtc_outputs(&mut rtc, &socket, &mut state).await {
            DrainOutcome::WaitUntil(t) => t,
            DrainOutcome::StopNow => break,
        };

        if let Some(since) = state.disconnected_since {
            if since.elapsed() >= ice_disconnect_timeout {
                state.fire_remote_stop_once();
                break;
            }
        }

        let wake_at = match state.disconnected_since {
            Some(since) => next_timeout.min(since + ice_disconnect_timeout),
            None => next_timeout,
        };
        let sleep_dur = wake_at.saturating_duration_since(Instant::now());

        tokio::select! {
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(SessionCommand::Stop(done_tx)) => {
                        graceful_stop_and_flush(&mut rtc, &socket, local_addr, &mut state, &mut recv_buf).await;
                        let _ = done_tx.send(());
                        break;
                    }
                    None => {
                        break;
                    }
                }
            }
            recv_res = socket.recv_from(&mut recv_buf) => {
                match recv_res {
                    Ok((len, source)) if len > 0 => {
                        if let Ok(receive) = Receive::new(Protocol::Udp, source, local_addr, &recv_buf[..len]) {
                            let input = Input::Receive(Instant::now(), receive);
                            if rtc.accepts(&input) && rtc.handle_input(input).is_err() {
                                break;
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => break,
                }
            }
            _ = tokio::time::sleep(sleep_dur) => {
                if let Some(since) = state.disconnected_since {
                    if since.elapsed() >= ice_disconnect_timeout {
                        state.fire_remote_stop_once();
                        break;
                    }
                }
                if rtc.handle_input(Input::Timeout(Instant::now())).is_err() {
                    break;
                }
            }
        }
    }

    if let Some(trailing) = state.depacketizer.flush() {
        (state.on_h264_annexb)(&trailing);
    }
    rtc.disconnect();
    drop(socket);
    closed.store(true, Ordering::Release);
}

enum DrainOutcome {
    WaitUntil(Instant),
    StopNow,
}

async fn drain_rtc_outputs(
    rtc: &mut Rtc,
    socket: &UdpSocket,
    state: &mut LoopState,
) -> DrainOutcome {
    loop {
        if !rtc.is_alive() {
            return DrainOutcome::StopNow;
        }
        match rtc.poll_output() {
            Ok(Output::Timeout(t)) => return DrainOutcome::WaitUntil(t),
            Ok(Output::Transmit(tx)) => {
                let _ = socket.send_to(&tx.contents, tx.destination).await;
            }
            Ok(Output::Event(ev)) => match ev {
                Event::ChannelOpen(id, label) => {
                    if !state.open_channels.contains(&id) {
                        state.open_channels.push(id);
                    }
                    if label.eq_ignore_ascii_case(CONTROL_CHANNEL_LABEL)
                        || state.control_channel.is_none()
                    {
                        state.control_channel = Some(id);
                    }
                }
                Event::ChannelClose(id) => {
                    state.open_channels.retain(|cid| *cid != id);
                    if state.control_channel == Some(id) {
                        state.control_channel = state.open_channels.first().copied();
                    }
                }
                Event::ChannelData(data) => {
                    if is_stop_control_message(&data.data) {
                        state.fire_remote_stop_once();
                        let _ = rtc.close();
                        flush_pending_transmits_only(rtc, socket).await;
                        return DrainOutcome::StopNow;
                    }
                }
                Event::RtpPacket(pkt) => {
                    let frames = state.depacketizer.push_rtp(
                        pkt.header.sequence_number,
                        pkt.header.timestamp,
                        pkt.header.marker,
                        &pkt.payload,
                    );
                    for frame in frames {
                        (state.on_h264_annexb)(&frame);
                    }
                }
                Event::MediaData(media) => {
                    if !media.data.is_empty() {
                        if media.data.starts_with(&ANNEX_B_START_CODE)
                            || media.data.starts_with(&[0x00, 0x00, 0x01])
                        {
                            (state.on_h264_annexb)(&media.data);
                        } else {
                            let mut framed =
                                Vec::with_capacity(ANNEX_B_START_CODE.len() + media.data.len());
                            framed.extend_from_slice(&ANNEX_B_START_CODE);
                            framed.extend_from_slice(&media.data);
                            (state.on_h264_annexb)(&framed);
                        }
                    }
                }
                Event::IceConnectionStateChange(ice_state) => match ice_state {
                    IceConnectionState::Connected | IceConnectionState::Completed => {
                        state.disconnected_since = None;
                    }
                    IceConnectionState::Disconnected => {
                        state.disconnected_since.get_or_insert_with(Instant::now);
                    }
                    IceConnectionState::New | IceConnectionState::Checking => {}
                },
                Event::Closed => {
                    state.fire_remote_stop_once();
                    return DrainOutcome::StopNow;
                }
                _ => {}
            },
            Err(_) => return DrainOutcome::StopNow,
        }
    }
}

async fn flush_pending_transmits_only(rtc: &mut Rtc, socket: &UdpSocket) {
    while rtc.is_alive() {
        match rtc.poll_output() {
            Ok(Output::Transmit(tx)) => {
                let _ = socket.send_to(&tx.contents, tx.destination).await;
            }
            Ok(Output::Event(_)) => {}
            Ok(Output::Timeout(_)) | Err(_) => break,
        }
    }
}

async fn graceful_stop_and_flush(
    rtc: &mut Rtc,
    socket: &UdpSocket,
    local_addr: SocketAddr,
    state: &mut LoopState,
    recv_buf: &mut [u8],
) {
    let deadline = Instant::now() + STOP_FLUSH_TIMEOUT;
    let mut sent_stop = false;

    if let Some(ch_id) = state.active_control_channel() {
        if let Some(mut ch) = rtc.channel(ch_id) {
            if ch.write(false, STOP_MESSAGE_JSON.as_bytes()).is_ok() {
                sent_stop = true;
            }
        }
    }

    flush_pending_transmits_only(rtc, socket).await;

    // If a stop message was queued on an open DataChannel, pump UDP briefly (bounded strictly
    // within STOP_FLUSH_TIMEOUT <= 50ms) so the peer receives the SCTP DATA chunk before close.
    if sent_stop {
        let sctp_flush_until = (Instant::now() + Duration::from_millis(25)).min(deadline);
        while Instant::now() < sctp_flush_until && rtc.is_alive() {
            let rem = sctp_flush_until.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            match tokio::time::timeout(rem, socket.recv_from(recv_buf)).await {
                Ok(Ok((len, source))) if len > 0 => {
                    if let Ok(receive) =
                        Receive::new(Protocol::Udp, source, local_addr, &recv_buf[..len])
                    {
                        let input = Input::Receive(Instant::now(), receive);
                        if rtc.accepts(&input) {
                            let _ = rtc.handle_input(input);
                        }
                    }
                    flush_pending_transmits_only(rtc, socket).await;
                }
                _ => {
                    let _ = rtc.handle_input(Input::Timeout(Instant::now()));
                    flush_pending_transmits_only(rtc, socket).await;
                    break;
                }
            }
        }
    }

    if rtc.is_alive() {
        let _ = rtc.close();
        flush_pending_transmits_only(rtc, socket).await;
    }
    rtc.disconnect();
}
