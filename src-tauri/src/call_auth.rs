//! Per-call capability auth for `nafaq/call/3`.
//!
//! A call is a room identified by a random 32-byte `room_secret`. The secret
//! travels inside the call ticket (`nafaq-call-v1:…`) that the host hands out
//! (invite DM, copy/paste), and every peer that holds it can prove so to every
//! other peer: right after opening its control stream each side sends
//! `ControlAction::CallAuth { mac }`, a keyed BLAKE3 MAC over both node ids.
//! A peer that only knows someone's endpoint address (e.g. a relayed
//! `PeerAnnounce`, or a stale ticket from an earlier call) can't produce it, so
//! it can't join the call or receive our media.

use std::net::IpAddr;

use anyhow::{anyhow, bail, Result};
use base64::Engine;
use iroh::TransportAddr;
use iroh_tickets::endpoint::EndpointTicket;
use iroh_tickets::Ticket;

pub const CALL_TICKET_PREFIX: &str = "nafaq-call-v1:";
const AUTH_DOMAIN: &[u8] = b"nafaq-call-auth-v3\0";
const URL_B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// What a joiner needs: where to dial, and the room secret to prove with.
#[derive(Clone, PartialEq, Eq)]
pub struct CallTicket {
    pub endpoint_ticket: String,
    pub room_secret: [u8; 32],
}

impl std::fmt::Debug for CallTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallTicket")
            .field("endpoint_ticket", &self.endpoint_ticket)
            .field("room_secret", &"<redacted>")
            .finish()
    }
}

impl CallTicket {
    pub fn new(endpoint_ticket: String, room_secret: [u8; 32]) -> Self {
        Self {
            endpoint_ticket,
            room_secret,
        }
    }

    pub fn encode(&self) -> String {
        let mut payload = Vec::with_capacity(32 + self.endpoint_ticket.len());
        payload.extend_from_slice(&self.room_secret);
        payload.extend_from_slice(self.endpoint_ticket.as_bytes());
        format!("{CALL_TICKET_PREFIX}{}", URL_B64.encode(payload))
    }

    /// Parses and validates a call ticket, including the inner endpoint
    /// ticket (whose relays must be public `https://` hosts).
    pub fn decode(raw: &str) -> Result<Self> {
        let encoded = raw
            .trim()
            .strip_prefix(CALL_TICKET_PREFIX)
            .ok_or_else(|| anyhow!("not a nafaq call ticket"))?;
        let payload = URL_B64
            .decode(encoded)
            .map_err(|_| anyhow!("call ticket is not valid base64"))?;
        if payload.len() <= 32 {
            bail!("call ticket is truncated");
        }
        let mut room_secret = [0u8; 32];
        room_secret.copy_from_slice(&payload[..32]);
        let endpoint_ticket = String::from_utf8(payload[32..].to_vec())
            .map_err(|_| anyhow!("call ticket endpoint is not UTF-8"))?;
        crate::node::parse_external_ticket(&endpoint_ticket)?;
        Ok(Self {
            endpoint_ticket,
            room_secret,
        })
    }
}

/// Fresh random room secret for a new call.
pub fn generate_room_secret() -> [u8; 32] {
    use rand::RngExt;
    rand::rng().random()
}

fn auth_hash(room_secret: &[u8; 32], sender_id: &str, receiver_id: &str) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new_keyed(room_secret);
    hasher.update(AUTH_DOMAIN);
    hasher.update(sender_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(receiver_id.as_bytes());
    hasher.finalize()
}

/// Hex MAC proving `sender_id` holds `room_secret`, bound to `receiver_id`
/// (so a captured MAC can't be replayed towards a different peer).
pub fn compute_auth_mac(room_secret: &[u8; 32], sender_id: &str, receiver_id: &str) -> String {
    hex::encode(auth_hash(room_secret, sender_id, receiver_id).as_bytes())
}

/// Constant-time check of a peer's `CallAuth` MAC.
pub fn verify_auth_mac(
    room_secret: &[u8; 32],
    sender_id: &str,
    receiver_id: &str,
    mac_hex: &str,
) -> bool {
    let expected = compute_auth_mac(room_secret, sender_id, receiver_id);
    // Lengths are public (always 64 hex chars for a well-formed MAC).
    expected.len() == mac_hex.len()
        && constant_time_eq::constant_time_eq(expected.as_bytes(), mac_hex.as_bytes())
}

pub(crate) fn is_dialable_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !(v4.is_loopback()
                || v4.is_unspecified()
                || v4.is_link_local()
                || v4.is_private()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                // 100.64.0.0/10 carrier-grade NAT / Tailscale.
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_dialable_public_ip(IpAddr::V4(v4));
            }
            let seg0 = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                // fe80::/10 link-local, fc00::/7 unique-local.
                || (seg0 & 0xffc0) == 0xfe80
                || (seg0 & 0xfe00) == 0xfc00)
        }
    }
}

/// Validates a ticket received in a remote `PeerAnnounce`. Beyond the
/// public-relay check, direct addresses pointing into loopback, link-local
/// or private ranges are stripped (unless `allow_private_ips`, for local
/// tests): otherwise any call peer could make us dial arbitrary hosts on our
/// own LAN. Fails if no dialable address is left.
pub fn validate_announced_ticket(ticket_str: &str, allow_private_ips: bool) -> Result<EndpointTicket> {
    let ticket = crate::node::parse_external_ticket(ticket_str)?;
    if allow_private_ips {
        return Ok(ticket);
    }
    let addr = ticket.endpoint_addr();
    let kept: Vec<TransportAddr> = addr
        .addrs
        .iter()
        .filter(|transport| match transport {
            TransportAddr::Ip(socket) => is_dialable_public_ip(socket.ip()),
            TransportAddr::Relay(_) => true,
            _ => false,
        })
        .cloned()
        .collect();
    if kept.is_empty() {
        bail!("announced ticket has no public or relay address");
    }
    if kept.len() == addr.addrs.len() {
        return Ok(ticket);
    }
    Ok(EndpointTicket::new(iroh::EndpointAddr::from_parts(addr.id, kept)))
}

/// Re-encodes a validated announced ticket (possibly stripped of private
/// addresses) for caching and relaying.
pub fn sanitized_announced_ticket(ticket_str: &str, allow_private_ips: bool) -> Result<(EndpointTicket, String)> {
    let ticket = validate_announced_ticket(ticket_str, allow_private_ips)?;
    let encoded = ticket.encode_string();
    Ok((ticket, encoded))
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::{EndpointAddr, SecretKey};

    fn relay_ticket(extra: &[&str]) -> (iroh::PublicKey, String) {
        let id = SecretKey::generate().public();
        let mut addrs = vec![TransportAddr::Relay(crate::node::RELAY_URL_PARSED.clone())];
        for ip in extra {
            addrs.push(TransportAddr::Ip(ip.parse().unwrap()));
        }
        (
            id,
            EndpointTicket::new(EndpointAddr::from_parts(id, addrs)).encode_string(),
        )
    }

    #[test]
    fn call_ticket_round_trips_and_rejects_garbage() {
        let (_, endpoint_ticket) = relay_ticket(&[]);
        let ticket = CallTicket::new(endpoint_ticket.clone(), [9u8; 32]);
        let encoded = ticket.encode();
        assert!(encoded.starts_with(CALL_TICKET_PREFIX));
        let decoded = CallTicket::decode(&encoded).unwrap();
        assert_eq!(decoded, ticket);

        assert!(CallTicket::decode(&endpoint_ticket).is_err(), "bare endpoint ticket");
        assert!(CallTicket::decode("nafaq-call-v1:%%%").is_err());
        let short = format!("{CALL_TICKET_PREFIX}{}", URL_B64.encode([1u8; 20]));
        assert!(CallTicket::decode(&short).is_err());
        let bad_inner = format!(
            "{CALL_TICKET_PREFIX}{}",
            URL_B64.encode([[1u8; 32].as_slice(), b"not-a-ticket"].concat())
        );
        assert!(CallTicket::decode(&bad_inner).is_err());
    }

    #[test]
    fn auth_mac_accepts_valid_and_rejects_wrong_secret_or_direction() {
        let secret = [3u8; 32];
        let mac = compute_auth_mac(&secret, "alice", "bob");
        assert_eq!(mac.len(), 64);
        assert!(verify_auth_mac(&secret, "alice", "bob", &mac));
        assert!(!verify_auth_mac(&[4u8; 32], "alice", "bob", &mac), "wrong room");
        assert!(!verify_auth_mac(&secret, "bob", "alice", &mac), "reflected");
        assert!(!verify_auth_mac(&secret, "alice", "carol", &mac), "replayed");
        assert!(!verify_auth_mac(&secret, "alice", "bob", ""), "empty");
        assert!(!verify_auth_mac(&secret, "alice", "bob", &mac[..63]));
    }

    #[test]
    fn announced_ticket_strips_private_addresses() {
        let (id, ticket) = relay_ticket(&["127.0.0.1:1", "192.168.1.5:2", "[fe80::1]:3", "8.8.8.8:4"]);
        let validated = validate_announced_ticket(&ticket, false).unwrap();
        let addrs = &validated.endpoint_addr().addrs;
        assert_eq!(validated.endpoint_addr().id, id);
        assert_eq!(addrs.len(), 2, "relay + public ip remain: {addrs:?}");
        assert!(addrs.iter().all(|a| match a {
            TransportAddr::Ip(s) => s.ip().to_string() == "8.8.8.8",
            _ => true,
        }));
        // Tests may keep loopback.
        assert_eq!(
            validate_announced_ticket(&ticket, true).unwrap().endpoint_addr().addrs.len(),
            5
        );
    }

    #[test]
    fn announced_ticket_with_only_private_addresses_is_rejected() {
        let id = SecretKey::generate().public();
        let ticket = EndpointTicket::new(EndpointAddr::from_parts(
            id,
            [TransportAddr::Ip("10.0.0.2:5".parse().unwrap())],
        ))
        .encode_string();
        assert!(validate_announced_ticket(&ticket, false).is_err());
        assert!(validate_announced_ticket(&ticket, true).is_ok());
    }
}
