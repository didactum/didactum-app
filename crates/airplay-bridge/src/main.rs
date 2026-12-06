#![forbid(unsafe_code)]

//! Standalone LGPL-3.0 AirPlay 2 Screen Mirroring sidecar (`didactum-airplay-bridge`).
//!
//! Advertises a native AirPlay 2 Screen Mirroring receiver (`_airplay._tcp` + `_raop._tcp`,
//! `features=0x527FFEE6`) using `shairplay`, converts decrypted AVCC H.264 packets into Annex-B
//! access units, and streams them to Didactum over `<data_dir>/airplay-ingest.sock` using the
//! length-prefixed framing protocol (`[u32 be len][payload]`).

mod avcc;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use shairplay::{
    AirPlayMode, AudioFormat, AudioHandler, AudioSession, BindConfig, PacketKind, RaopServer,
    VideoHandler, VideoPacket, VideoSession,
};
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use crate::avcc::{avcc_config_to_annexb, avcc_payload_to_annexb, prepend_sps_pps_if_idr};

const DEFAULT_DISPLAY_NAME: &str = "Didactum";
const DEFAULT_PREFERRED_PORT: u16 = 7000;
const MAGIC_HELLO: &[u8; 5] = b"DACT\x01";
const MAGIC_BYE: &[u8; 5] = b"DACT\x02";
const HELLO_DEVICE_LABEL: &str = "AirPlay Screen";
const MAX_BRIDGE_FRAME_BYTES: usize = 4 * 1024 * 1024;
const VIDEO_CHANNEL_CAPACITY: usize = 256;
const SOCKET_CONNECT_RETRIES: usize = 5;
const SOCKET_CONNECT_RETRY_DELAY: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, PartialEq, Eq)]
struct CliConfig {
    name: String,
    socket: PathBuf,
    port: Option<u16>,
    hwaddr: Option<[u8; 6]>,
}

fn parse_hwaddr(raw: &str) -> Result<[u8; 6], String> {
    let parts: Vec<&str> = raw.trim().split([':', '-']).collect();
    if parts.len() != 6 {
        return Err(format!(
            "invalid --hwaddr '{raw}': expected 6 hex octets like AA:BB:CC:DD:EE:FF"
        ));
    }
    let mut out = [0u8; 6];
    for (idx, part) in parts.iter().enumerate() {
        if part.len() != 2 {
            return Err(format!(
                "invalid --hwaddr octet '{part}' in '{raw}': expected 2 hex digits"
            ));
        }
        out[idx] = u8::from_str_radix(part, 16)
            .map_err(|_| format!("invalid hex octet '{part}' in --hwaddr '{raw}'"))?;
    }
    Ok(out)
}

fn parse_args<I, S>(args: I) -> Result<Option<CliConfig>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut name = DEFAULT_DISPLAY_NAME.to_string();
    let mut socket: Option<PathBuf> = None;
    let mut port: Option<u16> = None;
    let mut hwaddr: Option<[u8; 6]> = None;

    let mut iter = args.into_iter().skip(1);
    while let Some(arg_ref) = iter.next() {
        let arg = arg_ref.as_ref();
        match arg {
            "-h" | "--help" => return Ok(None),
            "--name" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--name requires a value".to_string())?;
                let trimmed = val.as_ref().trim();
                if !trimmed.is_empty() {
                    name = trimmed.to_string();
                }
            }
            "--socket" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--socket requires a Unix socket path".to_string())?;
                let trimmed = val.as_ref().trim();
                if trimmed.is_empty() {
                    return Err("--socket path must not be empty".to_string());
                }
                socket = Some(PathBuf::from(trimmed));
            }
            "--port" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--port requires a u16 port number".to_string())?;
                let parsed = val
                    .as_ref()
                    .trim()
                    .parse::<u16>()
                    .map_err(|_| format!("invalid --port '{}': expected 0..=65535", val.as_ref()))?;
                port = Some(parsed);
            }
            "--hwaddr" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--hwaddr requires AA:BB:CC:DD:EE:FF".to_string())?;
                hwaddr = Some(parse_hwaddr(val.as_ref())?);
            }
            other => {
                if let Some(v) = other.strip_prefix("--name=") {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        name = trimmed.to_string();
                    }
                } else if let Some(v) = other.strip_prefix("--socket=") {
                    let trimmed = v.trim();
                    if trimmed.is_empty() {
                        return Err("--socket path must not be empty".to_string());
                    }
                    socket = Some(PathBuf::from(trimmed));
                } else if let Some(v) = other.strip_prefix("--port=") {
                    let parsed = v
                        .trim()
                        .parse::<u16>()
                        .map_err(|_| format!("invalid --port '{v}': expected 0..=65535"))?;
                    port = Some(parsed);
                } else if let Some(v) = other.strip_prefix("--hwaddr=") {
                    hwaddr = Some(parse_hwaddr(v)?);
                } else {
                    return Err(format!("unknown argument '{other}'"));
                }
            }
        }
    }

    let socket = socket.ok_or_else(|| "missing required --socket <unix_socket_path>".to_string())?;
    Ok(Some(CliConfig {
        name,
        socket,
        port,
        hwaddr,
    }))
}

fn usage() -> &'static str {
    "Usage: didactum-airplay-bridge --socket <path> [--name <display_name>] [--port <u16>] [--hwaddr <AA:BB:CC:DD:EE:FF>]"
}

/// Encodes `[u32 big-endian length][payload]` matching `src-tauri/src/airplay_bridge.rs`.
fn encode_wire_frame(payload: &[u8]) -> Option<Vec<u8>> {
    if payload.len() > MAX_BRIDGE_FRAME_BYTES {
        return None;
    }
    let len_u32 = u32::try_from(payload.len()).ok()?;
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&len_u32.to_be_bytes());
    out.extend_from_slice(payload);
    Some(out)
}

fn encode_hello(device_label: &str) -> Vec<u8> {
    let mut payload = Vec::with_capacity(MAGIC_HELLO.len() + device_label.len());
    payload.extend_from_slice(MAGIC_HELLO);
    payload.extend_from_slice(device_label.as_bytes());
    encode_wire_frame(&payload).unwrap_or_default()
}

fn encode_bye() -> Vec<u8> {
    encode_wire_frame(MAGIC_BYE).unwrap_or_default()
}

/// No-op audio handler: accepts AirPlay 2 audio sessions and discards PCM samples cleanly
/// so screen mirroring's audio interlock never stalls video playback.
struct NoopAudioHandler;

struct NoopAudioSession;

impl AudioHandler for NoopAudioHandler {
    fn audio_init(&self, _format: AudioFormat) -> Box<dyn AudioSession> {
        Box::new(NoopAudioSession)
    }
}

impl AudioSession for NoopAudioSession {
    fn audio_process(&mut self, _samples: &[f32]) {}
}

enum BridgeCmd {
    Frame(Vec<u8>),
    Bye,
}

struct BridgeVideoHandler {
    socket_path: PathBuf,
    runtime: tokio::runtime::Handle,
}

impl BridgeVideoHandler {
    fn new(socket_path: PathBuf, runtime: tokio::runtime::Handle) -> Self {
        Self {
            socket_path,
            runtime,
        }
    }
}

impl VideoHandler for BridgeVideoHandler {
    fn video_init(&self) -> Box<dyn VideoSession> {
        let (tx, rx) = mpsc::channel::<BridgeCmd>(VIDEO_CHANNEL_CAPACITY);
        let socket_path = self.socket_path.clone();
        self.runtime.spawn(async move {
            run_socket_writer(socket_path, rx).await;
        });
        Box::new(BridgeVideoSession {
            tx: Some(tx),
            nal_len_size: 4,
            sps_pps: Vec::new(),
            sps_pps_pending: false,
        })
    }
}

struct BridgeVideoSession {
    tx: Option<mpsc::Sender<BridgeCmd>>,
    nal_len_size: usize,
    sps_pps: Vec<u8>,
    sps_pps_pending: bool,
}

impl VideoSession for BridgeVideoSession {
    fn on_video(&mut self, packet: VideoPacket) {
        let Some(tx) = self.tx.as_ref() else {
            return;
        };
        match packet.kind {
            PacketKind::AvcC => {
                if let Some((nal_len_size, sps_pps)) = avcc_config_to_annexb(&packet.payload) {
                    self.nal_len_size = nal_len_size;
                    self.sps_pps = sps_pps.clone();
                    // Deliver SPS/PPS reliably: if the channel is transiently full, mark pending
                    // so the next Payload prepends the stored parameter sets unconditionally.
                    self.sps_pps_pending = tx.try_send(BridgeCmd::Frame(sps_pps)).is_err();
                }
            }
            PacketKind::Payload => {
                let annexb = avcc_payload_to_annexb(&packet.payload, self.nal_len_size);
                if annexb.is_empty() {
                    return;
                }
                let frame = if self.sps_pps_pending && !self.sps_pps.is_empty() {
                    let mut combined = Vec::with_capacity(self.sps_pps.len() + annexb.len());
                    combined.extend_from_slice(&self.sps_pps);
                    combined.extend_from_slice(&annexb);
                    combined
                } else {
                    prepend_sps_pps_if_idr(annexb, &self.sps_pps)
                };
                if tx.try_send(BridgeCmd::Frame(frame)).is_ok() {
                    self.sps_pps_pending = false;
                }
            }
            PacketKind::HvcC => {
                eprintln!(
                    "didactum-airplay-bridge: received HEVC (HvcC) video config; only H.264 is currently decoded"
                );
            }
            PacketKind::Plist | PacketKind::Other(_) => {}
        }
    }

    fn on_video_end(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.try_send(BridgeCmd::Bye);
        }
    }
}

async fn connect_with_retry(socket_path: &PathBuf) -> Option<UnixStream> {
    for attempt in 0..SOCKET_CONNECT_RETRIES {
        match UnixStream::connect(socket_path).await {
            Ok(stream) => return Some(stream),
            Err(err) => {
                if attempt + 1 == SOCKET_CONNECT_RETRIES {
                    eprintln!(
                        "didactum-airplay-bridge: failed to connect to {}: {err}",
                        socket_path.display()
                    );
                    return None;
                }
                tokio::time::sleep(SOCKET_CONNECT_RETRY_DELAY).await;
            }
        }
    }
    None
}

async fn run_socket_writer(socket_path: PathBuf, mut rx: mpsc::Receiver<BridgeCmd>) {
    // Defer connecting to airplay-ingest.sock until the first actual video frame arrives so a
    // speculative SETUP without a TCP stream never preempts an active mirroring session.
    let mut stream: Option<UnixStream> = None;

    while let Some(cmd) = rx.recv().await {
        match cmd {
            BridgeCmd::Frame(annexb) => {
                let Some(wire) = encode_wire_frame(&annexb) else {
                    continue;
                };
                if stream.is_none() {
                    let Some(mut conn) = connect_with_retry(&socket_path).await else {
                        return;
                    };
                    let hello = encode_hello(HELLO_DEVICE_LABEL);
                    if conn.write_all(&hello).await.is_err() {
                        return;
                    }
                    stream = Some(conn);
                }
                if let Some(conn) = stream.as_mut() {
                    if conn.write_all(&wire).await.is_err() {
                        return;
                    }
                }
            }
            BridgeCmd::Bye => {
                break;
            }
        }
    }

    if let Some(mut conn) = stream {
        let bye = encode_bye();
        let _ = conn.write_all(&bye).await;
        let _ = conn.flush().await;
        let _ = conn.shutdown().await;
    }
}

fn build_server(
    config: &CliConfig,
    port: u16,
    audio: Arc<NoopAudioHandler>,
    video: Arc<BridgeVideoHandler>,
) -> Result<RaopServer, shairplay::ShairplayError> {
    let mut builder = RaopServer::builder()
        .name(&config.name)
        .mode(AirPlayMode::AirPlay2)
        .bind(BindConfig::new().port(port).exact_port())
        .video_handler(video);

    if let Some(mac) = config.hwaddr {
        builder = builder.hwaddr(mac);
    }

    builder.build(audio)
}

async fn start_server(
    config: &CliConfig,
    audio: Arc<NoopAudioHandler>,
    video: Arc<BridgeVideoHandler>,
) -> Result<RaopServer, shairplay::ShairplayError> {
    match config.port {
        Some(explicit_port) => {
            let mut server = build_server(config, explicit_port, audio, video)?;
            server.start().await?;
            Ok(server)
        }
        None => {
            let mut preferred = build_server(
                config,
                DEFAULT_PREFERRED_PORT,
                Arc::clone(&audio),
                Arc::clone(&video),
            )?;
            match preferred.start().await {
                Ok(()) => Ok(preferred),
                Err(err) => {
                    eprintln!(
                        "didactum-airplay-bridge: port {DEFAULT_PREFERRED_PORT} unavailable ({err}); falling back to ephemeral port"
                    );
                    let mut fallback = build_server(config, 0, audio, video)?;
                    fallback.start().await?;
                    Ok(fallback)
                }
            }
        }
    }
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let sigterm = signal(SignalKind::terminate());
        let sigint = signal(SignalKind::interrupt());
        match (sigterm, sigint) {
            (Ok(mut term), Ok(mut int)) => {
                tokio::select! {
                    _ = term.recv() => {}
                    _ = int.recv() => {}
                }
            }
            (Ok(mut term), Err(_)) => {
                let _ = term.recv().await;
            }
            (Err(_), Ok(mut int)) => {
                let _ = int.recv().await;
            }
            (Err(_), Err(_)) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let config = match parse_args(std::env::args()) {
        Ok(Some(cfg)) => cfg,
        Ok(None) => {
            println!("{}", usage());
            return ExitCode::SUCCESS;
        }
        Err(msg) => {
            eprintln!("didactum-airplay-bridge: {msg}\n{}", usage());
            return ExitCode::from(2);
        }
    };

    let audio = Arc::new(NoopAudioHandler);
    let video = Arc::new(BridgeVideoHandler::new(
        config.socket.clone(),
        tokio::runtime::Handle::current(),
    ));

    let mut server = match start_server(&config, audio, video).await {
        Ok(srv) => srv,
        Err(err) => {
            eprintln!("didactum-airplay-bridge: failed to start AirPlay server: {err}");
            return ExitCode::FAILURE;
        }
    };

    let info = server.service_info();
    eprintln!(
        "didactum-airplay-bridge: advertising '{}' on port {} -> {}",
        info.airplay_name,
        info.port,
        config.socket.display()
    );

    wait_for_shutdown_signal().await;
    server.stop().await;
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use tokio::io::AsyncReadExt;
    use tokio::net::UnixListener;

    #[test]
    fn parse_args_accepts_full_and_default_options() {
        let cfg = parse_args([
            "didactum-airplay-bridge",
            "--name",
            "Didactum Sephira",
            "--socket",
            "/tmp/airplay.sock",
            "--port",
            "7100",
            "--hwaddr",
            "AA:BB:CC:DD:EE:FF",
        ])
        .expect("parse full args")
        .expect("config");

        assert_eq!(cfg.name, "Didactum Sephira");
        assert_eq!(cfg.socket, PathBuf::from("/tmp/airplay.sock"));
        assert_eq!(cfg.port, Some(7100));
        assert_eq!(cfg.hwaddr, Some([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]));

        let minimal = parse_args(["didactum-airplay-bridge", "--socket=/tmp/min.sock"])
            .expect("parse minimal")
            .expect("config");
        assert_eq!(minimal.name, "Didactum");
        assert_eq!(minimal.port, None);
        assert_eq!(minimal.hwaddr, None);

        assert!(parse_args(["didactum-airplay-bridge"]).is_err());
        assert!(parse_args(["didactum-airplay-bridge", "--socket", "/tmp/a", "--hwaddr", "ZZ"]).is_err());
    }

    #[tokio::test]
    async fn video_session_streams_hello_sps_pps_idr_and_bye_over_unix_socket() {
        let sock_path = PathBuf::from(format!(
            "/tmp/dact-ab-test-{}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).expect("bind test unix socket");

        let handler = BridgeVideoHandler::new(sock_path.clone(), tokio::runtime::Handle::current());
        let mut session = handler.video_init();

        // Build AVCC config (4-byte NAL length, 1 SPS, 1 PPS).
        let sps = [0x67u8, 0x42, 0xC0, 0x0A];
        let pps = [0x68u8, 0xCE, 0x38, 0x80];
        let mut avcc = vec![0x01, 0x42, 0xC0, 0x0A, 0xFF, 0xE1];
        avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(&sps);
        avcc.push(1);
        avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(&pps);

        session.on_video(VideoPacket {
            kind: PacketKind::AvcC,
            timestamp: 1,
            payload: Bytes::from(avcc),
        });

        // Build length-prefixed IDR payload (NAL type 5).
        let idr = [0x65u8, 0x88, 0x84, 0x00, 0x11];
        let mut idr_avcc = Vec::new();
        idr_avcc.extend_from_slice(&(idr.len() as u32).to_be_bytes());
        idr_avcc.extend_from_slice(&idr);
        session.on_video(VideoPacket {
            kind: PacketKind::Payload,
            timestamp: 2,
            payload: Bytes::from(idr_avcc),
        });

        session.on_video_end();
        drop(session);

        let (mut peer, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .expect("accept timeout")
            .expect("accept");

        let mut received = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), peer.read_to_end(&mut received))
            .await
            .expect("read timeout")
            .expect("read");

        // Parse length-prefixed frames from the wire stream.
        let mut frames = Vec::new();
        let mut pos = 0usize;
        while pos + 4 <= received.len() {
            let len = u32::from_be_bytes([
                received[pos],
                received[pos + 1],
                received[pos + 2],
                received[pos + 3],
            ]) as usize;
            pos += 4;
            frames.push(received[pos..pos + len].to_vec());
            pos += len;
        }
        assert_eq!(pos, received.len(), "stream must end on exact frame boundary");
        assert_eq!(frames.len(), 4, "expected Hello + AvcC + IDR + Bye");
        assert_eq!(frames[0], b"DACT\x01AirPlay Screen");
        assert_eq!(
            frames[1],
            vec![
                0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x0A, 0x00, 0x00, 0x00, 0x01, 0x68, 0xCE,
                0x38, 0x80
            ]
        );
        // IDR frame must have SPS/PPS prepended automatically.
        let mut expected_idr = frames[1].clone();
        expected_idr.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x00, 0x11]);
        assert_eq!(frames[2], expected_idr);
        assert_eq!(frames[3], b"DACT\x02");

        let _ = std::fs::remove_file(&sock_path);
    }
}
