//! Shared Nafaq ALPNs, stream identifiers, frame limits, and wire message enums.
//!
//! Intentionally pure Rust + `serde`/`serde_json` only (no `iroh` dependency)
//! so both `src-tauri` and `crates/nafaq-wasm` can share the exact wire format
//! without version conflicts.

use serde::{Deserialize, Serialize};

/// Call protocol ALPN.
/// v2: one QUIC uni-stream per video frame.
/// v3: every connection starts with a mandatory `CallAuth` frame proving
/// possession of the call's room secret.
pub const NAFAQ_CALL_ALPN: &[u8] = b"nafaq/call/3";

/// Direct-message protocol ALPN.
pub const NAFAQ_DM_ALPN: &[u8] = b"nafaq/dm/1";

/// Default Nafaq relay URL.
pub const DEFAULT_RELAY_URL: &str = "https://iroh-relay.sanad.ink";

/// Stream type identifiers written as a 1-byte prefix on bidi streams.
pub const STREAM_CHAT: u8 = 0x03;
pub const STREAM_CONTROL: u8 = 0x04;
pub const STREAM_DM: u8 = 0x05;

/// Frame size cap for chat streams (raw UTF-8, max 64 KiB).
pub const MAX_CHAT_FRAME_BYTES: usize = 64 * 1024;

/// Frame size cap for control streams (small JSON `ControlAction`s).
pub const MAX_CONTROL_FRAME_BYTES: usize = 64 * 1024;

/// Frame size cap for DM streams. Covers 64 KiB JSON-escaped text frames
/// as well as inline base64 voice notes (~1.4 MiB raw audio) from browser/PWA
/// peers that do not run `iroh-blobs`.
pub const MAX_DM_FRAME_BYTES: usize = 2 * 1024 * 1024;

/// Direct-message wire enum shared by native and WASM peers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DmMessage {
    Text {
        content: String,
        timestamp: u64,
        /// Client-generated message id, used for delivery ACKs and dedup.
        /// Optional + defaulted so frames from an older peer (which never
        /// sent this field) still deserialize cleanly.
        #[serde(default)]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_preview: Option<String>,
    },
    /// Sender → receiver: a file is available over `iroh-blobs` under the
    /// BLAKE3 `hash` (hex). The receiver fetches it only after the user
    /// accepts, then confirms with `FileAck`.
    FileOffer {
        id: String,
        name: String,
        size: u64,
        hash: String,
    },
    /// Receiver → sender: the offered file `id` was fetched and saved.
    FileAck {
        id: String,
    },
    CallInvite {
        ticket: String,
    },
    CallDecline,
    /// Caller gives up on a pending invite (explicit cancel or ring timeout)
    /// before the callee answered.
    CallCancel,
    /// Delivery acknowledgement for a `Text` or `VoiceNote` message carrying an `id`.
    Ack {
        id: String,
    },
    Heartbeat,
    /// Receiver → sender: the offered file `id` was declined (by the user,
    /// or because the fetch/save failed).
    FileReject {
        id: String,
        reason: String,
    },
    /// Sender → trusted contact: "reach me on this relay from now on".
    /// Sent on every DM connect and when we switch relays; ignored from
    /// non-contacts.
    RelayUpdate {
        relay_url: String,
    },
    /// Sender → trusted contact: a voice note stored in `iroh-blobs` and/or
    /// carried inline as base64 (for browser/PWA interoperability).
    VoiceNote {
        id: String,
        #[serde(default)]
        hash: String,
        mime: String,
        #[serde(default)]
        size: u64,
        duration_ms: u64,
        #[serde(default)]
        timestamp: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data_base64: Option<String>,
    },
    /// Group DM room creation / membership sync.
    GroupInvite {
        room_id: String,
        room_name: String,
        members: Vec<String>,
        #[serde(default)]
        timestamp: i64,
    },
    /// Group DM text message fanned out to room members.
    GroupText {
        id: String,
        room_id: String,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to_id: Option<String>,
        #[serde(default)]
        timestamp: i64,
    },
    /// Member left a group DM room.
    GroupLeave {
        room_id: String,
        #[serde(default)]
        timestamp: i64,
    },
}

/// Control actions sent between call peers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ControlAction {
    Heartbeat,
    Mute { muted: bool },
    VideoOff { off: bool },
    PeerAnnounce { peer_id: String, ticket: String },
    VideoQualityRequest { layer: VideoLayerRequest },
    KeyframeRequest { layer: VideoLayerRequest },
    SetDisplayName { name: String },
    /// Legacy: no longer honored (a remote peer must not steer our encoder).
    /// Kept so frames from older peers still deserialize.
    PerPeerQualityBps { bitrate_bps: u32 },
    /// First frame on every `nafaq/call/3` control stream: proves the sender
    /// holds the call's room secret.
    CallAuth { mac: String },
    /// Sent once per call connection after setup. Additive: 0.14.x peers drop
    /// the unknown variant and keep reading the control stream.
    Capabilities {
        #[serde(default)]
        gop_video: bool,
        #[serde(default)]
        simulcast: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoLayerRequest {
    High,
    Low,
    None,
}

impl VideoLayerRequest {
    pub fn to_u8(self) -> u8 {
        match self {
            Self::High => 0,
            Self::Low => 1,
            Self::None => 2,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_have_expected_values() {
        assert_eq!(NAFAQ_CALL_ALPN, b"nafaq/call/3");
        assert_eq!(NAFAQ_DM_ALPN, b"nafaq/dm/1");
        assert_eq!(DEFAULT_RELAY_URL, "https://iroh-relay.sanad.ink");
        assert_eq!(STREAM_CHAT, 0x03);
        assert_eq!(STREAM_CONTROL, 0x04);
        assert_eq!(STREAM_DM, 0x05);
        assert_eq!(MAX_CHAT_FRAME_BYTES, 64 * 1024);
        assert_eq!(MAX_CONTROL_FRAME_BYTES, 64 * 1024);
        assert_eq!(MAX_DM_FRAME_BYTES, 2 * 1024 * 1024);
    }

    #[test]
    fn dm_message_wire_format_roundtrip() {
        let text = DmMessage::Text {
            content: "hello".into(),
            timestamp: 1700000000000,
            id: Some("msg-1".into()),
            reply_to_id: None,
            reply_preview: None,
        };
        let json = serde_json::to_string(&text).unwrap();
        assert_eq!(
            json,
            r#"{"type":"text","content":"hello","timestamp":1700000000000,"id":"msg-1"}"#
        );

        let legacy: DmMessage =
            serde_json::from_str(r#"{"type":"text","content":"hi","timestamp":42}"#).unwrap();
        assert!(matches!(legacy, DmMessage::Text { id: None, .. }));

        let ack = DmMessage::Ack { id: "msg-1".into() };
        assert_eq!(
            serde_json::to_string(&ack).unwrap(),
            r#"{"type":"ack","id":"msg-1"}"#
        );

        assert_eq!(
            serde_json::to_string(&DmMessage::CallDecline).unwrap(),
            r#"{"type":"call_decline"}"#
        );
        assert_eq!(
            serde_json::to_string(&DmMessage::CallCancel).unwrap(),
            r#"{"type":"call_cancel"}"#
        );
        assert_eq!(
            serde_json::to_string(&DmMessage::Heartbeat).unwrap(),
            r#"{"type":"heartbeat"}"#
        );

        let voice: DmMessage = serde_json::from_str(
            r#"{"type":"voice_note","id":"v-1","mime":"audio/webm","duration_ms":2100,"data_base64":"AQID","timestamp":201}"#,
        )
        .unwrap();
        assert!(matches!(
            voice,
            DmMessage::VoiceNote {
                id,
                data_base64: Some(b64),
                duration_ms: 2100,
                ..
            } if id == "v-1" && b64 == "AQID"
        ));

        let group_invite = DmMessage::GroupInvite {
            room_id: "r-1".into(),
            room_name: "Crew".into(),
            members: vec!["a".into(), "b".into()],
            timestamp: 100,
        };
        let gjson = serde_json::to_string(&group_invite).unwrap();
        assert!(matches!(
            serde_json::from_str::<DmMessage>(&gjson).unwrap(),
            DmMessage::GroupInvite { room_id, .. } if room_id == "r-1"
        ));

        let unknown = serde_json::from_str::<DmMessage>(r#"{"type":"future_variant"}"#);
        assert!(unknown.is_err());
    }

    #[test]
    fn control_action_and_video_layer_roundtrip() {
        let auth = ControlAction::CallAuth {
            mac: "deadbeef".into(),
        };
        assert_eq!(
            serde_json::to_string(&auth).unwrap(),
            r#"{"action":"call_auth","mac":"deadbeef"}"#
        );

        let caps: ControlAction = serde_json::from_str(r#"{"action":"capabilities"}"#).unwrap();
        assert!(matches!(
            caps,
            ControlAction::Capabilities {
                gop_video: false,
                simulcast: false
            }
        ));

        assert_eq!(VideoLayerRequest::High.to_u8(), 0);
        assert_eq!(VideoLayerRequest::Low.to_u8(), 1);
        assert_eq!(VideoLayerRequest::None.to_u8(), 2);
    }
}
