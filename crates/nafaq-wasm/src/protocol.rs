//! Exact Nafaq ALPNs, stream types, and wire framing shared via `nafaq-protocol`.

pub use nafaq_protocol::{
    ControlAction, DmMessage, VideoLayerRequest, DEFAULT_RELAY_URL, MAX_CHAT_FRAME_BYTES,
    MAX_CONTROL_FRAME_BYTES, MAX_DM_FRAME_BYTES, NAFAQ_CALL_ALPN, NAFAQ_DM_ALPN, STREAM_CHAT,
    STREAM_CONTROL, STREAM_DM,
};

const FRAME_READ_SLICE: usize = 16 * 1024;

/// Write a length-prefixed message to a QUIC stream.
/// Format: `[len: u32 big-endian][payload: len bytes]`
pub async fn write_framed(
    send: &mut iroh::endpoint::SendStream,
    data: &[u8],
) -> Result<(), iroh::endpoint::WriteError> {
    let len = (data.len() as u32).to_be_bytes();
    send.write_all(&len).await?;
    send.write_all(data).await?;
    Ok(())
}

/// Read a length-prefixed message from a QUIC stream.
/// Returns `Ok(None)` if the frame exceeds `max_len`.
pub async fn read_framed(
    recv: &mut iroh::endpoint::RecvStream,
    max_len: usize,
) -> Result<Option<Vec<u8>>, iroh::endpoint::ReadExactError> {
    let mut len_buf = [0u8; 4];
    recv.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > max_len {
        return Ok(None);
    }
    let mut buf = Vec::with_capacity(len.min(FRAME_READ_SLICE));
    while buf.len() < len {
        let start = buf.len();
        let slice = (len - start).min(FRAME_READ_SLICE);
        buf.resize(start + slice, 0);
        recv.read_exact(&mut buf[start..]).await?;
    }
    Ok(Some(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alpn_and_stream_constants_match_native() {
        assert_eq!(NAFAQ_CALL_ALPN, b"nafaq/call/3");
        assert_eq!(NAFAQ_DM_ALPN, b"nafaq/dm/1");
        assert_eq!(DEFAULT_RELAY_URL, "https://iroh-relay.sanad.ink");
        assert_eq!(STREAM_CHAT, 0x03);
        assert_eq!(STREAM_CONTROL, 0x04);
        assert_eq!(STREAM_DM, 0x05);
        assert_eq!(MAX_DM_FRAME_BYTES, 2 * 1024 * 1024);
    }

    #[test]
    fn dm_message_wire_format_matches_native() {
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

        let ack = DmMessage::Ack { id: "msg-1".into() };
        assert_eq!(
            serde_json::to_string(&ack).unwrap(),
            r#"{"type":"ack","id":"msg-1"}"#
        );

        let invite = DmMessage::CallInvite {
            ticket: "endpoint123".into(),
        };
        assert_eq!(
            serde_json::to_string(&invite).unwrap(),
            r#"{"type":"call_invite","ticket":"endpoint123"}"#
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

        // Older peer without `id` field deserializes cleanly.
        let legacy: DmMessage =
            serde_json::from_str(r#"{"type":"text","content":"hi","timestamp":42}"#).unwrap();
        assert!(matches!(legacy, DmMessage::Text { id: None, .. }));
    }

    #[test]
    fn control_action_wire_format_matches_native() {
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
    }
}
