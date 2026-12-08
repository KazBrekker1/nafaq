//! Localhost binary WebSocket carrying call media between the webview and
//! Rust, replacing per-frame Tauri IPC (JSON/base64) for audio and video.
//!
//! Bound to `127.0.0.1:0`; every connection must present `?token=<hex>` (a
//! random 32-byte secret only handed to our own webview via
//! `get_media_ws_info`), checked in constant time before the upgrade, so other
//! local processes or web pages can't inject or tap media.
//!
//! Client → Rust:
//! - `0x01 [ts_us u64 LE][pcm i16 LE…]` 20 ms mono 48 kHz PCM to encode
//! - `0x02 [ts_us u64 LE][flags u8: bit0 keyframe, bit1 layer][h264 annex-b…]`
//!   pre-encoded
//! - `0x03 [w u16 LE][h u16 LE][flags u8: bit0 force kf, bit1 layer][ts_us u64 LE][rgba…]`
//! - `0x04 [webcodecs_receive_enabled u8]`
//!
//! `layer` is the simulcast layer: 0 = High, 1 = Low.
//!
//! Rust → client:
//! - `0x12 [peer_len u8][peer_id][ts_us u64 LE][flags u8: bit0 keyframe][h264…]`
//! - `0x13 [peer_len u8][peer_id][ts_us u64 LE][w u16 LE][h u16 LE][jpeg…]`
//! - `0x15 [flags u8]` which layers to encode and which need an IDR now:
//!   bit0 need_high, bit1 need_low, bit2 high_keyframe, bit3 low_keyframe
//! - `0x16 [mix_ts_us u64 LE][peer_count u8]` then per peer
//!   `[peer_len u8][peer_id][rms u8][peer_ts_us u64 LE]`, then 960 × i16 LE
//!   mixed PCM (see `audio_mixer::rms_level` for the rms scale)

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use anyhow::Result;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;

use crate::audio_mixer::MixedAudioFrame;
use crate::quality::{LayerDemand, VideoLayer};

pub const MSG_AUDIO_IN: u8 = 0x01;
pub const MSG_H264_IN: u8 = 0x02;
pub const MSG_RGBA_IN: u8 = 0x03;
pub const MSG_RECEIVE_MODE: u8 = 0x04;
pub const MSG_H264_OUT: u8 = 0x12;
pub const MSG_JPEG_OUT: u8 = 0x13;
pub const MSG_LAYER_DEMAND: u8 = 0x15;
pub const MSG_AUDIO_MIXED_OUT: u8 = 0x16;

/// Largest inbound message: a 1920×1080 RGBA frame plus header, with room.
const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_RGBA_DIMENSION: u16 = 4096;
const OUTBOUND_QUEUE: usize = 512;

/// A decoded client → Rust message.
#[derive(Debug, Clone, PartialEq)]
pub enum ClientMedia {
    Audio {
        ts_us: u64,
        pcm: Vec<i16>,
    },
    EncodedVideo {
        ts_us: u64,
        layer: VideoLayer,
        data: Vec<u8>,
    },
    RawVideo {
        width: u16,
        height: u16,
        force_keyframe: bool,
        layer: VideoLayer,
        ts_us: u64,
        rgba: Vec<u8>,
    },
    /// Receive mode changed (or a client attached): ask peers for keyframes so
    /// the newly configured decoder can start.
    RequestKeyframes,
}

/// Parses one binary client message. `0x04` is returned as `Err(Some(bool))`
/// style via `ParsedClientMessage` so the server can update its state.
#[derive(Debug, PartialEq)]
pub enum ParsedClientMessage {
    Media(ClientMedia),
    ReceiveMode { webcodecs: bool },
}

fn flags_layer(flags: u8) -> VideoLayer {
    if flags & 0x02 != 0 {
        VideoLayer::Low
    } else {
        VideoLayer::High
    }
}

pub fn parse_client_message(data: &[u8]) -> Option<ParsedClientMessage> {
    let (&kind, body) = data.split_first()?;
    match kind {
        MSG_AUDIO_IN => {
            let ts_us = u64::from_le_bytes(body.get(..8)?.try_into().ok()?);
            let pcm_bytes = &body[8..];
            if pcm_bytes.is_empty() || pcm_bytes.len() % 2 != 0 {
                return None;
            }
            let pcm = pcm_bytes
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]))
                .collect();
            Some(ParsedClientMessage::Media(ClientMedia::Audio { ts_us, pcm }))
        }
        MSG_H264_IN => {
            let ts_us = u64::from_le_bytes(body.get(..8)?.try_into().ok()?);
            let flags = *body.get(8)?;
            let data = body[9..].to_vec();
            if data.is_empty() {
                return None;
            }
            Some(ParsedClientMessage::Media(ClientMedia::EncodedVideo {
                ts_us,
                layer: flags_layer(flags),
                data,
            }))
        }
        MSG_RGBA_IN => {
            let width = u16::from_le_bytes(body.get(..2)?.try_into().ok()?);
            let height = u16::from_le_bytes(body.get(2..4)?.try_into().ok()?);
            let flags = *body.get(4)?;
            let ts_us = u64::from_le_bytes(body.get(5..13)?.try_into().ok()?);
            let rgba = &body[13..];
            if width == 0
                || height == 0
                || width > MAX_RGBA_DIMENSION
                || height > MAX_RGBA_DIMENSION
                || rgba.len() != width as usize * height as usize * 4
            {
                return None;
            }
            Some(ParsedClientMessage::Media(ClientMedia::RawVideo {
                width,
                height,
                force_keyframe: flags & 1 != 0,
                layer: flags_layer(flags),
                ts_us,
                rgba: rgba.to_vec(),
            }))
        }
        MSG_RECEIVE_MODE => Some(ParsedClientMessage::ReceiveMode {
            webcodecs: *body.first()? != 0,
        }),
        _ => None,
    }
}

fn peer_header(kind: u8, peer_id: &str, ts_us: u64, extra: usize) -> Option<Vec<u8>> {
    let peer = peer_id.as_bytes();
    let peer_len = u8::try_from(peer.len()).ok()?;
    let mut out = Vec::with_capacity(1 + 1 + peer.len() + 8 + extra);
    out.push(kind);
    out.push(peer_len);
    out.extend_from_slice(peer);
    out.extend_from_slice(&ts_us.to_le_bytes());
    Some(out)
}

pub fn pack_h264_out(peer_id: &str, ts_us: u64, keyframe: bool, data: &[u8]) -> Option<Vec<u8>> {
    let mut out = peer_header(MSG_H264_OUT, peer_id, ts_us, 1 + data.len())?;
    out.push(u8::from(keyframe));
    out.extend_from_slice(data);
    Some(out)
}

pub fn pack_jpeg_out(peer_id: &str, ts_us: u64, width: u32, height: u32, jpeg: &[u8]) -> Option<Vec<u8>> {
    let width = u16::try_from(width).ok()?;
    let height = u16::try_from(height).ok()?;
    let mut out = peer_header(MSG_JPEG_OUT, peer_id, ts_us, 4 + jpeg.len())?;
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(jpeg);
    Some(out)
}

pub fn layer_demand_message(demand: LayerDemand) -> Vec<u8> {
    vec![MSG_LAYER_DEMAND, demand.flags()]
}

pub fn pack_audio_mixed_out(frame: &MixedAudioFrame) -> Option<Vec<u8>> {
    let peer_count = u8::try_from(frame.peers.len()).ok()?;
    let mut out = Vec::with_capacity(10 + frame.peers.len() * 74 + frame.pcm.len() * 2);
    out.push(MSG_AUDIO_MIXED_OUT);
    out.extend_from_slice(&frame.mix_ts_us.to_le_bytes());
    out.push(peer_count);
    for (peer_id, rms, peer_ts_us) in &frame.peers {
        out.push(u8::try_from(peer_id.len()).ok()?);
        out.extend_from_slice(peer_id.as_bytes());
        out.push(*rms);
        out.extend_from_slice(&peer_ts_us.to_le_bytes());
    }
    for sample in &frame.pcm {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    Some(out)
}

/// Constant-time check of the `token` query parameter.
fn request_token_matches(query: Option<&str>, expected: &str) -> bool {
    let presented = query
        .unwrap_or("")
        .split('&')
        .find_map(|pair| pair.strip_prefix("token="))
        .unwrap_or("");
    presented.len() == expected.len()
        && constant_time_eq::constant_time_eq(presented.as_bytes(), expected.as_bytes())
}

/// Where decoded client messages go. Audio and video are separate bounded
/// queues so a slow video encode never delays audio; a full queue drops the
/// newest frame rather than building latency.
#[derive(Clone)]
pub struct ClientMediaSinks {
    pub audio: mpsc::Sender<ClientMedia>,
    pub video: mpsc::Sender<ClientMedia>,
}

pub struct MediaWsServer {
    token: String,
    clients: AtomicUsize,
    webcodecs_receive: AtomicBool,
    out_tx: broadcast::Sender<Bytes>,
    sinks: ClientMediaSinks,
    listener: std::sync::Mutex<Option<Listener>>,
}

struct Listener {
    addr: SocketAddr,
    accept_task: JoinHandle<()>,
}

impl MediaWsServer {
    pub async fn start(sinks: ClientMediaSinks) -> Result<Arc<Self>> {
        let token = {
            use rand::RngExt;
            let bytes: [u8; 32] = rand::rng().random();
            hex::encode(bytes)
        };
        let (out_tx, _) = broadcast::channel(OUTBOUND_QUEUE);
        let server = Arc::new(Self {
            token,
            clients: AtomicUsize::new(0),
            webcodecs_receive: AtomicBool::new(false),
            out_tx,
            sinks,
            listener: std::sync::Mutex::new(None),
        });
        server.rebind().await?;
        Ok(server)
    }

    /// Listens on a fresh port, replacing the previous listener. iOS reclaims
    /// listening sockets while the app is suspended and the old one then never
    /// accepts again, so this runs on every resume. Attached clients keep
    /// their own sockets; new ones pick up the new address from `url()`.
    pub async fn rebind(self: &Arc<Self>) -> Result<()> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let accept_server = Arc::downgrade(self);
        let accept_task = tokio::spawn(async move {
            loop {
                let stream = match listener.accept().await {
                    Ok((stream, _)) => stream,
                    Err(e) => {
                        // e.g. EMFILE: back off instead of spinning.
                        tracing::warn!("media ws accept failed: {e}");
                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                        continue;
                    }
                };
                let Some(server) = accept_server.upgrade() else {
                    break;
                };
                tokio::spawn(async move {
                    if let Err(e) = server.serve(stream).await {
                        tracing::debug!("media ws connection ended: {e}");
                    }
                });
            }
        });
        let old = self
            .listener
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(Listener { addr, accept_task });
        if let Some(old) = old {
            old.accept_task.abort();
        }
        tracing::info!("Media WebSocket listening on ws://{addr}");
        Ok(())
    }

    pub fn url(&self) -> String {
        match &*self.listener.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(listener) => format!("ws://{}", listener.addr),
            None => String::new(),
        }
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    /// True while at least one authenticated client is attached. The receive
    /// forwarders skip all decoding while this is false.
    pub fn has_clients(&self) -> bool {
        self.clients.load(Ordering::Acquire) > 0
    }

    pub fn webcodecs_receive_enabled(&self) -> bool {
        self.webcodecs_receive.load(Ordering::Acquire)
    }

    /// Queues a Rust → client message for every attached client.
    pub fn send(&self, message: Vec<u8>) {
        if self.has_clients() {
            let _ = self.out_tx.send(Bytes::from(message));
        }
    }

    pub fn send_layer_demand(&self, demand: LayerDemand) {
        self.send(layer_demand_message(demand));
    }

    pub fn shutdown(&self) {
        if let Some(listener) = self.listener.lock().unwrap_or_else(|e| e.into_inner()).take() {
            listener.accept_task.abort();
        }
    }

    async fn serve(self: Arc<Self>, stream: TcpStream) -> Result<()> {
        let _ = stream.set_nodelay(true);
        let expected = self.token.clone();
        let auth = move |request: &Request, response: Response| -> std::result::Result<Response, ErrorResponse> {
            if request_token_matches(request.uri().query(), &expected) {
                Ok(response)
            } else {
                let mut reject = ErrorResponse::new(Some("unauthorized".to_string()));
                *reject.status_mut() = StatusCode::UNAUTHORIZED;
                Err(reject)
            }
        };
        let mut config = WebSocketConfig::default();
        config.max_message_size = Some(MAX_MESSAGE_BYTES);
        config.max_frame_size = Some(MAX_MESSAGE_BYTES);
        let ws = tokio_tungstenite::accept_hdr_async_with_config(stream, auth, Some(config)).await?;

        let (mut sink, mut source) = ws.split();
        let mut out_rx = self.out_tx.subscribe();
        self.clients.fetch_add(1, Ordering::AcqRel);
        let _guard = ClientGuard(self.clone());
        // A new receiver needs a keyframe to start decoding.
        let _ = self.sinks.video.try_send(ClientMedia::RequestKeyframes);

        let writer = tokio::spawn(async move {
            loop {
                match out_rx.recv().await {
                    Ok(bytes) => {
                        if sink.send(Message::Binary(bytes)).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::debug!("media ws client lagged by {n} frames");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        while let Some(message) = source.next().await {
            let message = match message {
                Ok(message) => message,
                Err(_) => break,
            };
            match message {
                Message::Binary(data) => self.dispatch(&data),
                Message::Close(_) => break,
                _ => {}
            }
        }
        writer.abort();
        Ok(())
    }

    fn dispatch(&self, data: &[u8]) {
        match parse_client_message(data) {
            Some(ParsedClientMessage::ReceiveMode { webcodecs }) => {
                let previous = self.webcodecs_receive.swap(webcodecs, Ordering::AcqRel);
                if previous != webcodecs {
                    let _ = self.sinks.video.try_send(ClientMedia::RequestKeyframes);
                }
            }
            Some(ParsedClientMessage::Media(media @ ClientMedia::Audio { .. })) => {
                crate::media_stats::bump(&crate::media_stats::STATS.ws_in_audio);
                let _ = self.sinks.audio.try_send(media);
            }
            Some(ParsedClientMessage::Media(media)) => {
                crate::media_stats::bump(&crate::media_stats::STATS.ws_in_video);
                let _ = self.sinks.video.try_send(media);
            }
            None => tracing::debug!("ignoring malformed media ws message"),
        }
    }
}

struct ClientGuard(Arc<MediaWsServer>);

impl Drop for ClientGuard {
    fn drop(&mut self) {
        self.0.clients.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Drop for MediaWsServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio_tungstenite::tungstenite::Error as WsError;

    async fn server() -> (Arc<MediaWsServer>, mpsc::Receiver<ClientMedia>, mpsc::Receiver<ClientMedia>) {
        let (audio, audio_rx) = mpsc::channel(16);
        let (video, video_rx) = mpsc::channel(16);
        let server = MediaWsServer::start(ClientMediaSinks { audio, video }).await.unwrap();
        (server, audio_rx, video_rx)
    }

    #[tokio::test]
    async fn rejects_missing_or_wrong_token_with_401() {
        let (server, _a, _v) = server().await;
        for url in [
            server.url(),
            format!("{}/?token=deadbeef", server.url()),
            format!("{}/?token={}", server.url(), "0".repeat(64)),
        ] {
            match tokio_tungstenite::connect_async(url).await {
                Err(WsError::Http(response)) => assert_eq!(response.status(), StatusCode::UNAUTHORIZED),
                other => panic!("expected 401, got {other:?}"),
            }
        }
        assert!(!server.has_clients());
    }

    #[tokio::test]
    async fn rebind_moves_to_a_new_port_and_keeps_attached_clients() {
        let (server, mut audio_rx, mut video_rx) = server().await;
        let old_url = server.url();
        let (mut attached, _) = tokio_tungstenite::connect_async(format!("{old_url}/?token={}", server.token()))
            .await
            .unwrap();
        assert_eq!(video_rx.recv().await.unwrap(), ClientMedia::RequestKeyframes);

        server.rebind().await.unwrap();
        assert_ne!(server.url(), old_url);
        assert!(tokio_tungstenite::connect_async(format!("{old_url}/?token={}", server.token())).await.is_err());
        tokio_tungstenite::connect_async(format!("{}/?token={}", server.url(), server.token()))
            .await
            .unwrap();
        assert_eq!(video_rx.recv().await.unwrap(), ClientMedia::RequestKeyframes);

        let mut audio = vec![MSG_AUDIO_IN];
        audio.extend_from_slice(&5u64.to_le_bytes());
        audio.extend_from_slice(&7i16.to_le_bytes());
        attached.send(Message::Binary(audio.into())).await.unwrap();
        assert_eq!(audio_rx.recv().await.unwrap(), ClientMedia::Audio { ts_us: 5, pcm: vec![7] });
    }

    #[tokio::test]
    async fn authenticated_client_round_trips_binary_frames() {
        let (server, mut audio_rx, mut video_rx) = server().await;
        let url = format!("{}/?token={}", server.url(), server.token());
        let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();

        // Attaching asks peers for keyframes.
        assert_eq!(video_rx.recv().await.unwrap(), ClientMedia::RequestKeyframes);
        tokio::time::timeout(Duration::from_secs(2), async {
            while !server.has_clients() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

        // 0x01 audio.
        let mut audio = vec![MSG_AUDIO_IN];
        audio.extend_from_slice(&1234u64.to_le_bytes());
        for s in [1i16, -2, 3] {
            audio.extend_from_slice(&s.to_le_bytes());
        }
        ws.send(Message::Binary(audio.into())).await.unwrap();
        assert_eq!(
            audio_rx.recv().await.unwrap(),
            ClientMedia::Audio { ts_us: 1234, pcm: vec![1, -2, 3] }
        );

        // 0x02 encoded video.
        let mut h264 = vec![MSG_H264_IN];
        h264.extend_from_slice(&99u64.to_le_bytes());
        h264.push(1);
        h264.extend_from_slice(&[0, 0, 1, 0x65]);
        ws.send(Message::Binary(h264.clone().into())).await.unwrap();
        assert_eq!(
            video_rx.recv().await.unwrap(),
            ClientMedia::EncodedVideo { ts_us: 99, layer: VideoLayer::High, data: vec![0, 0, 1, 0x65] }
        );
        // bit1 tags the Low layer.
        h264[9] = 0x03;
        ws.send(Message::Binary(h264.into())).await.unwrap();
        assert_eq!(
            video_rx.recv().await.unwrap(),
            ClientMedia::EncodedVideo { ts_us: 99, layer: VideoLayer::Low, data: vec![0, 0, 1, 0x65] }
        );

        // 0x03 rgba.
        let mut rgba = vec![MSG_RGBA_IN];
        rgba.extend_from_slice(&2u16.to_le_bytes());
        rgba.extend_from_slice(&1u16.to_le_bytes());
        rgba.push(0x03);
        rgba.extend_from_slice(&7u64.to_le_bytes());
        rgba.extend_from_slice(&[9u8; 8]);
        ws.send(Message::Binary(rgba.into())).await.unwrap();
        assert_eq!(
            video_rx.recv().await.unwrap(),
            ClientMedia::RawVideo {
                width: 2,
                height: 1,
                force_keyframe: true,
                layer: VideoLayer::Low,
                ts_us: 7,
                rgba: vec![9; 8]
            }
        );

        // 0x04 switches receive mode and requests keyframes.
        assert!(!server.webcodecs_receive_enabled());
        ws.send(Message::Binary(vec![MSG_RECEIVE_MODE, 1].into())).await.unwrap();
        assert_eq!(video_rx.recv().await.unwrap(), ClientMedia::RequestKeyframes);
        assert!(server.webcodecs_receive_enabled());

        // Rust -> client frames, in order.
        let mixed = mixed_frame();
        server.send(pack_audio_mixed_out(&mixed).unwrap());
        server.send_layer_demand(LayerDemand {
            need_high: true,
            high_keyframe: true,
            ..Default::default()
        });
        let first = ws.next().await.unwrap().unwrap().into_data();
        assert_eq!(parse_mixed(&first), mixed);
        let second = ws.next().await.unwrap().unwrap().into_data();
        assert_eq!(second.as_ref(), &[MSG_LAYER_DEMAND, 0b0101]);

        ws.close(None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while server.has_clients() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("client count drops after close");
    }

    #[test]
    fn outbound_packers_match_the_documented_layout() {
        let h264 = pack_h264_out("ab", 0x0102, true, &[7, 8]).unwrap();
        assert_eq!(h264[0], MSG_H264_OUT);
        assert_eq!(h264[1], 2);
        assert_eq!(&h264[2..4], b"ab");
        assert_eq!(u64::from_le_bytes(h264[4..12].try_into().unwrap()), 0x0102);
        assert_eq!(h264[12], 1);
        assert_eq!(&h264[13..], &[7, 8]);

        let jpeg = pack_jpeg_out("ab", 3, 640, 360, &[0xff, 0xd8]).unwrap();
        assert_eq!(jpeg[0], MSG_JPEG_OUT);
        assert_eq!(u16::from_le_bytes(jpeg[12..14].try_into().unwrap()), 640);
        assert_eq!(u16::from_le_bytes(jpeg[14..16].try_into().unwrap()), 360);
        assert_eq!(&jpeg[16..], &[0xff, 0xd8]);

        assert!(pack_h264_out(&"x".repeat(300), 0, false, &[]).is_none(), "peer id > 255 bytes");
    }

    fn mixed_frame() -> MixedAudioFrame {
        MixedAudioFrame {
            mix_ts_us: 0x0102_0304_0506,
            peers: vec![("alice".into(), 200, 40_000), ("bob".into(), 3, 0xdead_beef)],
            pcm: (0..crate::audio_mixer::MIX_FRAME_SAMPLES as i32).map(|i| (i * 37 - 16_000) as i16).collect(),
        }
    }

    /// Mirror of the client-side `0x16` decoder.
    fn parse_mixed(data: &[u8]) -> MixedAudioFrame {
        assert_eq!(data[0], MSG_AUDIO_MIXED_OUT);
        let mix_ts_us = u64::from_le_bytes(data[1..9].try_into().unwrap());
        let mut at = 10;
        let peers = (0..data[9])
            .map(|_| {
                let len = data[at] as usize;
                let id = String::from_utf8(data[at + 1..at + 1 + len].to_vec()).unwrap();
                at += 1 + len;
                let rms = data[at];
                let ts = u64::from_le_bytes(data[at + 1..at + 9].try_into().unwrap());
                at += 9;
                (id, rms, ts)
            })
            .collect();
        let pcm = data[at..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        MixedAudioFrame { mix_ts_us, peers, pcm }
    }

    #[test]
    fn mixed_audio_and_layer_demand_match_the_documented_layout() {
        let frame = mixed_frame();
        let packed = pack_audio_mixed_out(&frame).unwrap();
        // 1 + 8 + 1 + (1 + 5 + 1 + 8) + (1 + 3 + 1 + 8) + 1920
        assert_eq!(packed.len(), 10 + 15 + 13 + 1920);
        assert_eq!(&packed[10..16], b"\x05alice");
        assert_eq!(parse_mixed(&packed), frame);

        let long = MixedAudioFrame {
            peers: vec![("x".repeat(300), 0, 0)],
            ..frame.clone()
        };
        assert!(pack_audio_mixed_out(&long).is_none(), "peer id > 255 bytes");

        let all = LayerDemand {
            need_high: true,
            need_low: true,
            high_keyframe: true,
            low_keyframe: true,
        };
        assert_eq!(layer_demand_message(all), vec![MSG_LAYER_DEMAND, 0x0f]);
        let low_only = LayerDemand {
            need_low: true,
            low_keyframe: true,
            ..Default::default()
        };
        assert_eq!(layer_demand_message(low_only), vec![0x15, 0x0a]);
        assert_eq!(layer_demand_message(LayerDemand::default()), vec![0x15, 0x00]);
    }

    #[test]
    fn malformed_client_messages_are_rejected() {
        assert_eq!(parse_client_message(&[]), None);
        assert_eq!(parse_client_message(&[0x7f, 1, 2]), None);
        assert_eq!(parse_client_message(&[MSG_AUDIO_IN, 1, 2, 3]), None, "short ts");
        let mut odd = vec![MSG_AUDIO_IN];
        odd.extend_from_slice(&0u64.to_le_bytes());
        odd.push(1);
        assert_eq!(parse_client_message(&odd), None, "odd pcm length");
        let mut rgba = vec![MSG_RGBA_IN];
        rgba.extend_from_slice(&2u16.to_le_bytes());
        rgba.extend_from_slice(&2u16.to_le_bytes());
        rgba.push(0);
        rgba.extend_from_slice(&0u64.to_le_bytes());
        rgba.extend_from_slice(&[0u8; 15]);
        assert_eq!(parse_client_message(&rgba), None, "rgba size mismatch");
    }

    #[test]
    fn token_check_requires_exact_match() {
        assert!(request_token_matches(Some("token=abc"), "abc"));
        assert!(request_token_matches(Some("x=1&token=abc"), "abc"));
        assert!(!request_token_matches(Some("token=abcd"), "abc"));
        assert!(!request_token_matches(Some("token="), "abc"));
        assert!(!request_token_matches(None, "abc"));
    }
}
