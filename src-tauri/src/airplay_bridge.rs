//! MIT-clean local Unix domain socket ingest server (`<data_dir>/airplay-ingest.sock`, mode `0600`)
//! for an optional, separately-distributed AirPlay Screen Mirroring bridge (`didactum-airplay-bridge`).
//!
//! Wire framing protocol:
//! Each message on the Unix stream is `[u32 big-endian length][payload bytes]`:
//! - `length == 0`: keepalive heartbeat (ignored).
//! - `payload` starting with `b"DACT\x01"`: optional Hello carrying UTF-8 device name.
//! - `payload` starting with `b"DACT\x02"`: graceful disconnect (`Bye`).
//! - Any other payload: raw H.264 Annex-B access unit decoded via [`crate::video_decode::H264Decoder`]
//!   into [`crate::cast::CastReceiver::ingest_decoded_frame`].

use std::io;
use std::path::{Path, PathBuf};

use tokio::io::{AsyncRead, AsyncReadExt};

/// Filename of the local Unix domain socket under `<data_dir>`.
pub const AIRPLAY_BRIDGE_SOCKET_NAME: &str = "airplay-ingest.sock";
/// Default device label when the bridge streams Annex-B H.264 without an explicit Hello message.
pub const DEFAULT_BRIDGE_DEVICE_NAME: &str = "AirPlay Mirroring";
/// Upper bound on a single length-prefixed frame (4 MiB) to protect against malformed lengths.
pub const MAX_BRIDGE_FRAME_BYTES: usize = 4 * 1024 * 1024;

const MAGIC_HELLO: &[u8; 5] = b"DACT\x01";
const MAGIC_BYE: &[u8; 5] = b"DACT\x02";

/// Returns the canonical socket path `<data_dir>/airplay-ingest.sock`.
pub fn socket_path_for(data_dir: &Path) -> PathBuf {
    data_dir.join(AIRPLAY_BRIDGE_SOCKET_NAME)
}

/// Decoded wire message received from a local `didactum-airplay-bridge` peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeMessage {
    KeepAlive,
    Hello { device_name: String },
    H264AnnexB(Vec<u8>),
    Bye,
}

#[derive(Debug)]
pub enum BridgeError {
    Io(io::Error),
    FrameTooLarge(usize),
    TruncatedFrame { expected: usize, got: usize },
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(err) => write!(f, "airplay bridge I/O error: {err}"),
            Self::FrameTooLarge(len) => write!(
                f,
                "airplay bridge frame size {len} exceeds {MAX_BRIDGE_FRAME_BYTES} byte cap"
            ),
            Self::TruncatedFrame { expected, got } => write!(
                f,
                "airplay bridge connection closed mid-frame (expected {expected} bytes, got {got})"
            ),
        }
    }
}

impl std::error::Error for BridgeError {}

impl From<io::Error> for BridgeError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

fn sanitize_bridge_device_name(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(48)
        .collect();
    if cleaned.is_empty() {
        DEFAULT_BRIDGE_DEVICE_NAME.to_string()
    } else {
        cleaned
    }
}

/// Encodes a raw Annex-B H.264 payload with its 4-byte big-endian length prefix.
pub fn encode_frame(payload: &[u8]) -> Result<Vec<u8>, BridgeError> {
    if payload.len() > MAX_BRIDGE_FRAME_BYTES {
        return Err(BridgeError::FrameTooLarge(payload.len()));
    }
    let len_u32 = u32::try_from(payload.len()).map_err(|_| BridgeError::FrameTooLarge(payload.len()))?;
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&len_u32.to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Encodes an optional Hello control frame setting the connected device display name.
pub fn encode_hello(device_name: &str) -> Vec<u8> {
    let clean = sanitize_bridge_device_name(device_name);
    let mut payload = Vec::with_capacity(MAGIC_HELLO.len() + clean.len());
    payload.extend_from_slice(MAGIC_HELLO);
    payload.extend_from_slice(clean.as_bytes());
    let len_u32 = payload.len() as u32;
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&len_u32.to_be_bytes());
    out.extend_from_slice(&payload);
    out
}

/// Encodes a clean disconnect (`Bye`) control frame.
pub fn encode_bye() -> Vec<u8> {
    let len_u32 = MAGIC_BYE.len() as u32;
    let mut out = Vec::with_capacity(4 + MAGIC_BYE.len());
    out.extend_from_slice(&len_u32.to_be_bytes());
    out.extend_from_slice(MAGIC_BYE);
    out
}

/// Parses one length-prefixed frame from an async byte stream.
/// Returns `Ok(None)` on clean EOF at a frame boundary.
pub async fn read_bridge_message<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<Option<BridgeMessage>, BridgeError> {
    let mut len_buf = [0u8; 4];
    let mut read_so_far = 0usize;
    while read_so_far < 4 {
        let n = reader.read(&mut len_buf[read_so_far..]).await?;
        if n == 0 {
            if read_so_far == 0 {
                return Ok(None);
            }
            return Err(BridgeError::TruncatedFrame {
                expected: 4,
                got: read_so_far,
            });
        }
        read_so_far += n;
    }

    let payload_len = u32::from_be_bytes(len_buf) as usize;
    if payload_len == 0 {
        return Ok(Some(BridgeMessage::KeepAlive));
    }
    if payload_len > MAX_BRIDGE_FRAME_BYTES {
        return Err(BridgeError::FrameTooLarge(payload_len));
    }

    let mut payload = vec![0u8; payload_len];
    let mut offset = 0usize;
    while offset < payload_len {
        let n = reader.read(&mut payload[offset..]).await?;
        if n == 0 {
            return Err(BridgeError::TruncatedFrame {
                expected: payload_len,
                got: offset,
            });
        }
        offset += n;
    }

    if payload.starts_with(MAGIC_HELLO) {
        let name_str = std::str::from_utf8(&payload[MAGIC_HELLO.len()..]).unwrap_or("");
        return Ok(Some(BridgeMessage::Hello {
            device_name: sanitize_bridge_device_name(name_str),
        }));
    }
    if payload == MAGIC_BYE {
        return Ok(Some(BridgeMessage::Bye));
    }
    Ok(Some(BridgeMessage::H264AnnexB(payload)))
}

#[cfg(unix)]
mod unix_server {
    use std::fs;
    use std::io;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, PoisonError};

    use tokio::net::{UnixListener, UnixStream};
    use tokio::sync::watch;
    use tokio::task::{JoinHandle, JoinSet};

    use super::{
        read_bridge_message, socket_path_for, BridgeMessage, DEFAULT_BRIDGE_DEVICE_NAME,
    };
    use crate::cast::CastReceiver;
    use crate::video_decode::H264Decoder;

    /// Local Unix domain socket server (`<data_dir>/airplay-ingest.sock`, mode `0600`) accepting
    /// length-prefixed Annex-B H.264 frames and decoding them into [`CastReceiver`].
    #[derive(Debug)]
    pub struct AirPlayBridgeServer {
        socket_path: PathBuf,
        shutdown_tx: watch::Sender<bool>,
        accept_task: Option<JoinHandle<()>>,
    }

    impl AirPlayBridgeServer {
        /// Starts listening on `<data_dir>/airplay-ingest.sock` with `0600` permissions.
        pub async fn start(data_dir: &Path, receiver: Arc<CastReceiver>) -> io::Result<Self> {
            fs::create_dir_all(data_dir)?;
            let socket_path = socket_path_for(data_dir);
            remove_stale_socket(&socket_path)?;

            let listener = UnixListener::bind(&socket_path)?;
            if let Err(err) = fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600)) {
                let _ = fs::remove_file(&socket_path);
                return Err(err);
            }

            let (shutdown_tx, shutdown_rx) = watch::channel(false);
            let accept_task = tokio::spawn(run_accept_loop(listener, receiver, shutdown_rx));

            Ok(Self {
                socket_path,
                shutdown_tx,
                accept_task: Some(accept_task),
            })
        }

        pub fn socket_path(&self) -> &Path {
            &self.socket_path
        }

        /// Stops the accept loop, aborts every active bridge peer task, and removes the socket file.
        pub async fn stop(mut self) {
            let _ = self.shutdown_tx.send(true);
            if let Some(handle) = self.accept_task.take() {
                let _ = handle.await;
            }
            let _ = fs::remove_file(&self.socket_path);
        }
    }

    impl Drop for AirPlayBridgeServer {
        fn drop(&mut self) {
            let _ = self.shutdown_tx.send(true);
            if let Some(handle) = self.accept_task.take() {
                handle.abort();
            }
            let _ = fs::remove_file(&self.socket_path);
        }
    }

    fn remove_stale_socket(path: &Path) -> io::Result<()> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }

    async fn run_accept_loop(
        listener: UnixListener,
        receiver: Arc<CastReceiver>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let (active_client_tx, active_client_rx) = watch::channel(0u64);
        let mut next_client_id: u64 = 0;
        let mut clients = JoinSet::new();
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                Some(_) = clients.join_next(), if !clients.is_empty() => {}
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _peer)) => {
                            next_client_id = next_client_id.wrapping_add(1).max(1);
                            let client_id = next_client_id;
                            let _ = active_client_tx.send(client_id);
                            let rx = Arc::clone(&receiver);
                            let peer_shutdown = shutdown_rx.clone();
                            let peer_active = active_client_rx.clone();
                            clients.spawn(async move {
                                serve_bridge_client(stream, rx, peer_shutdown, client_id, peer_active).await;
                            });
                        }
                        Err(err) => {
                            tracing::debug!(error = %err, "airplay bridge accept error");
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        }
                    }
                }
            }
        }
        clients.abort_all();
        while clients.join_next().await.is_some() {}
    }

    async fn serve_bridge_client(
        mut stream: UnixStream,
        receiver: Arc<CastReceiver>,
        mut shutdown_rx: watch::Receiver<bool>,
        client_id: u64,
        mut active_client_rx: watch::Receiver<u64>,
    ) {
        let device_name = Arc::new(Mutex::new(DEFAULT_BRIDGE_DEVICE_NAME.to_string()));
        let cb_device = Arc::clone(&device_name);
        let cb_receiver = Arc::clone(&receiver);
        let cb_active = active_client_rx.clone();

        let mut decoder = match H264Decoder::new(move |jpeg, width, height| {
            if *cb_active.borrow() != client_id {
                return;
            }
            let name = cb_device
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            cb_receiver.ingest_decoded_frame(&name, jpeg, Some(width), Some(height));
        }) {
            Ok(dec) => dec,
            Err(err) => {
                tracing::warn!(error = %err, "failed to initialize H.264 decoder for airplay bridge");
                return;
            }
        };

        let mut server_shutting_down = false;
        loop {
            if *active_client_rx.borrow() != client_id {
                break;
            }
            let msg = tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        server_shutting_down = true;
                        break;
                    }
                    continue;
                }
                res = active_client_rx.changed() => {
                    if res.is_err() || *active_client_rx.borrow() != client_id {
                        break;
                    }
                    continue;
                }
                res = read_bridge_message(&mut stream) => match res {
                    Ok(Some(msg)) => msg,
                    Ok(None) => break,
                    Err(err) => {
                        tracing::debug!(error = %err, "airplay bridge peer closed with protocol error");
                        break;
                    }
                }
            };

            match msg {
                BridgeMessage::KeepAlive => {}
                BridgeMessage::Hello { device_name: next } => {
                    *device_name.lock().unwrap_or_else(PoisonError::into_inner) = next;
                }
                BridgeMessage::H264AnnexB(annexb) => {
                    if let Err(err) = decoder.push_annexb(&annexb) {
                        tracing::debug!(error = %err, "airplay bridge H.264 frame decode error");
                    }
                }
                BridgeMessage::Bye => break,
            }
        }

        if !server_shutting_down
            && !*shutdown_rx.borrow()
            && *active_client_rx.borrow() == client_id
        {
            receiver.handle_sender_disconnected();
        }
    }
}

#[cfg(unix)]
pub use unix_server::AirPlayBridgeServer;

#[cfg(not(unix))]
#[derive(Debug)]
pub struct AirPlayBridgeServer {
    socket_path: PathBuf,
}

#[cfg(not(unix))]
impl AirPlayBridgeServer {
    pub async fn start(
        data_dir: &Path,
        _receiver: std::sync::Arc<crate::cast::CastReceiver>,
    ) -> io::Result<Self> {
        let _ = _receiver;
        Ok(Self {
            socket_path: socket_path_for(data_dir),
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub async fn stop(self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[tokio::test]
    async fn framing_roundtrips_hello_keepalive_annexb_and_bye() {
        let annexb = vec![
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x0A, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x38,
        ];
        let mut wire = Vec::new();
        wire.extend_from_slice(&encode_hello("  Classroom iPad\n "));
        wire.extend_from_slice(&0u32.to_be_bytes()); // KeepAlive
        wire.extend_from_slice(&encode_frame(&annexb).expect("encode annexb"));
        wire.extend_from_slice(&encode_bye());

        let mut cursor = Cursor::new(wire);
        assert_eq!(
            read_bridge_message(&mut cursor).await.unwrap(),
            Some(BridgeMessage::Hello {
                device_name: "Classroom iPad".to_string()
            })
        );
        assert_eq!(
            read_bridge_message(&mut cursor).await.unwrap(),
            Some(BridgeMessage::KeepAlive)
        );
        assert_eq!(
            read_bridge_message(&mut cursor).await.unwrap(),
            Some(BridgeMessage::H264AnnexB(annexb))
        );
        assert_eq!(
            read_bridge_message(&mut cursor).await.unwrap(),
            Some(BridgeMessage::Bye)
        );
        assert_eq!(read_bridge_message(&mut cursor).await.unwrap(), None);
    }

    #[tokio::test]
    async fn framing_rejects_oversized_frame_and_truncated_payload() {
        let too_big = (MAX_BRIDGE_FRAME_BYTES as u32) + 1;
        let mut cursor = Cursor::new(too_big.to_be_bytes().to_vec());
        match read_bridge_message(&mut cursor).await {
            Err(BridgeError::FrameTooLarge(n)) => assert_eq!(n, too_big as usize),
            other => panic!("expected FrameTooLarge, got {other:?}"),
        }

        let mut truncated = Vec::new();
        truncated.extend_from_slice(&16u32.to_be_bytes());
        truncated.extend_from_slice(&[0x00, 0x00, 0x01, 0x65]); // only 4 of 16 bytes
        let mut cursor2 = Cursor::new(truncated);
        match read_bridge_message(&mut cursor2).await {
            Err(BridgeError::TruncatedFrame { expected, got }) => {
                assert_eq!(expected, 16);
                assert_eq!(got, 4);
            }
            other => panic!("expected TruncatedFrame, got {other:?}"),
        }

        let oversized_vec = vec![0u8; MAX_BRIDGE_FRAME_BYTES + 1];
        assert!(matches!(
            encode_frame(&oversized_vec),
            Err(BridgeError::FrameTooLarge(_))
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_socket_server_sets_0600_accepts_frames_and_cleans_up_on_stop_and_drop() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;
        use tokio::io::AsyncWriteExt;
        use tokio::net::UnixStream;

        use crate::cast::CastReceiver;

        // Short path under /tmp so macOS `sun_path` (104-byte limit) always fits.
        let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
        let dir = PathBuf::from(format!("/tmp/didactum-ab-{short_id}"));
        std::fs::create_dir_all(&dir).unwrap();

        let (tx, _rx) = tokio::sync::broadcast::channel(16);
        let receiver = Arc::new(CastReceiver::with_tls_dir(
            dir.join("snaps"),
            dir.join("tls"),
            tx,
        ));

        let server = AirPlayBridgeServer::start(&dir, Arc::clone(&receiver))
            .await
            .expect("start AirPlayBridgeServer");
        let sock_path = server.socket_path().to_path_buf();
        assert_eq!(sock_path, dir.join(AIRPLAY_BRIDGE_SOCKET_NAME));
        assert!(sock_path.exists(), "socket file must exist while running");

        let mode = std::fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "airplay-ingest.sock must be mode 0600");

        // Connect as a local bridge peer, send Hello + SPS/PPS Annex-B frame + Bye.
        let mut client = UnixStream::connect(&sock_path)
            .await
            .expect("connect to airplay-ingest.sock");
        client.write_all(&encode_hello("Sephira iPad")).await.unwrap();
        let sps_pps = vec![
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x0A, 0xD9, 0x0F, 0x88, 0x40,
            0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x38, 0x80,
        ];
        client
            .write_all(&encode_frame(&sps_pps).unwrap())
            .await
            .unwrap();
        client.write_all(&encode_bye()).await.unwrap();
        client.flush().await.unwrap();
        drop(client);

        // Explicit stop removes the socket file cleanly.
        server.stop().await;
        assert!(
            !sock_path.exists(),
            "airplay-ingest.sock must be removed on stop()"
        );

        // Starting again and dropping also removes the socket file cleanly.
        let server2 = AirPlayBridgeServer::start(&dir, Arc::clone(&receiver))
            .await
            .expect("restart AirPlayBridgeServer");
        assert!(sock_path.exists());
        drop(server2);
        assert!(
            !sock_path.exists(),
            "airplay-ingest.sock must be removed on Drop"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn airplay_bye_and_eof_clear_connected_device_and_live_frame() {
        use std::sync::Arc;
        use std::time::Duration;
        use tokio::io::AsyncWriteExt;
        use tokio::net::UnixStream;

        use crate::cast::CastReceiver;

        let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
        let dir = PathBuf::from(format!("/tmp/didactum-ab-disc-{short_id}"));
        std::fs::create_dir_all(&dir).unwrap();

        let (tx, _rx) = tokio::sync::broadcast::channel(16);
        let receiver = Arc::new(CastReceiver::with_tls_dir(
            dir.join("snaps"),
            dir.join("tls"),
            tx,
        ));

        let server = AirPlayBridgeServer::start(&dir, Arc::clone(&receiver))
            .await
            .expect("start AirPlayBridgeServer");
        let sock_path = server.socket_path().to_path_buf();

        let minimal_jpeg = vec![
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x01, 0xE0, 0x02, 0x80, 0x01, 0x01, 0x11,
            0x00, 0xFF, 0xD9,
        ];

        // 1. Explicit Bye disconnects cleanly.
        receiver.ingest_decoded_frame("AirPlay Screen", minimal_jpeg.clone(), Some(640), Some(480));
        assert_eq!(receiver.status().connected_device.as_deref(), Some("AirPlay Screen"));
        assert_eq!(receiver.status().frame_seq, 1);

        let mut client = UnixStream::connect(&sock_path).await.expect("connect");
        client.write_all(&encode_hello("AirPlay Screen")).await.unwrap();
        client.write_all(&encode_bye()).await.unwrap();
        client.flush().await.unwrap();
        drop(client);

        for _ in 0..50 {
            if receiver.status().connected_device.is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let after_bye = receiver.status();
        assert_eq!(after_bye.connected_device, None, "Bye must clear connected_device");
        assert_eq!(after_bye.frame_seq, 0, "Bye must reset frame_seq");
        assert!(!receiver.has_live_frame(), "Bye must clear live frame");

        // 2. Abrupt EOF (sender killed / dropped) also disconnects cleanly.
        receiver.ingest_decoded_frame("AirPlay iPad", minimal_jpeg, Some(640), Some(480));
        assert_eq!(receiver.status().connected_device.as_deref(), Some("AirPlay iPad"));
        let client2 = UnixStream::connect(&sock_path).await.expect("connect2");
        drop(client2);

        for _ in 0..50 {
            if receiver.status().connected_device.is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let after_eof = receiver.status();
        assert_eq!(after_eof.connected_device, None, "EOF must clear connected_device");
        assert_eq!(after_eof.frame_seq, 0, "EOF must reset frame_seq");

        server.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn superseded_bridge_client_exit_does_not_kill_newer_client_stream() {
        use std::sync::Arc;
        use std::time::Duration;
        use tokio::io::AsyncWriteExt;
        use tokio::net::UnixStream;

        use crate::cast::CastReceiver;

        let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
        let dir = PathBuf::from(format!("/tmp/didactum-ab-race-{short_id}"));
        std::fs::create_dir_all(&dir).unwrap();

        let (tx, _rx) = tokio::sync::broadcast::channel(16);
        let receiver = Arc::new(CastReceiver::with_tls_dir(
            dir.join("snaps"),
            dir.join("tls"),
            tx,
        ));
        let server = AirPlayBridgeServer::start(&dir, Arc::clone(&receiver))
            .await
            .expect("start AirPlayBridgeServer");
        let sock_path = server.socket_path().to_path_buf();

        let minimal_jpeg = vec![
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x01, 0xE0, 0x02, 0x80, 0x01, 0x01, 0x11,
            0x00, 0xFF, 0xD9,
        ];

        // Client 1 connects first.
        let mut client1 = UnixStream::connect(&sock_path).await.expect("connect1");
        client1.write_all(&encode_hello("Old iPad")).await.unwrap();
        client1.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;

        // Client 2 connects BEFORE client 1 closes, and becomes the active stream.
        let mut client2 = UnixStream::connect(&sock_path).await.expect("connect2");
        client2.write_all(&encode_hello("New iPad")).await.unwrap();
        client2.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        receiver.ingest_decoded_frame("New iPad", minimal_jpeg, Some(640), Some(480));

        // Client 1 now sends Bye and closes: MUST NOT disconnect Client 2's live stream!
        let _ = client1.write_all(&encode_bye()).await;
        drop(client1);
        tokio::time::sleep(Duration::from_millis(80)).await;

        let status = receiver.status();
        assert_eq!(
            status.connected_device.as_deref(),
            Some("New iPad"),
            "old bridge client exit must not wipe newer client's connected_device"
        );
        assert_eq!(status.frame_seq, 1, "old bridge client exit must not reset newer client's frame_seq");
        assert!(receiver.has_live_frame(), "old bridge client exit must not clear newer client's frame");

        // When Client 2 disconnects, it DOES clear the stream cleanly.
        let _ = client2.write_all(&encode_bye()).await;
        drop(client2);
        for _ in 0..40 {
            if receiver.status().connected_device.is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(receiver.status().connected_device, None);

        server.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
