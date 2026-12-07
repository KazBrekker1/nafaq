//! User-configured relays: URL/SSRF validation, saved presets and the active
//! relay, the live handshake probe, and the shareable contact address and
//! relay setup URI formats.

use std::fmt;
use std::net::IpAddr;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use base64::Engine;
use iroh::{RelayUrl, SecretKey};
use iroh_relay::client::{ClientBuilder, ConnectError};
use iroh_relay::http::ProtocolVersion;
use iroh_relay::protos::handshake;
use serde::{Deserialize, Serialize};

use crate::call_auth::is_dialable_public_ip;
use crate::connection::canonical_node_id;
use crate::node::{RELAY_URL, RELAY_URL_PARSED};
use crate::storage::Storage;

pub const DEFAULT_RELAY_ID: &str = "default";
const DEFAULT_RELAY_NAME: &str = "Nafaq relay";
const PRESETS_KEY: &str = "relay_presets_v1";
const ACTIVE_KEY: &str = "active_relay_id";
const CONTACT_PREFIXES: [&str; 2] = ["nafaq://", "nafaq:"];
const SETUP_URI_PREFIX: &str = "nafaq-relay-v1:";
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_URL_LEN: usize = 512;
const MAX_NAME_LEN: usize = 64;
const MAX_TOKEN_LEN: usize = 1024;
const MAX_SETUP_URI_LEN: usize = 4096;
const URL_B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

// ── Validation ──────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayUrlError {
    Invalid(&'static str),
    Blocked,
    Unresolved,
}

impl RelayUrlError {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "invalid_url",
            Self::Blocked => "blocked_host",
            Self::Unresolved => "no_answer",
        }
    }
}

impl fmt::Display for RelayUrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(why) => write!(f, "invalid relay URL: {why}"),
            Self::Blocked => f.write_str("relay host is not a public internet address"),
            Self::Unresolved => f.write_str("relay host did not resolve"),
        }
    }
}

impl std::error::Error for RelayUrlError {}

fn host_ip(host: &str) -> Option<IpAddr> {
    host.trim_start_matches('[').trim_end_matches(']').parse().ok()
}

/// Syntax-level check of a relay URL from a user or peer: `https://` only,
/// a host, no credentials/query/fragment, and no loopback or private IP
/// literal. No DNS (see `check_public_relay_host`).
pub fn validate_relay_url(input: &str) -> Result<RelayUrl, RelayUrlError> {
    let input = input.trim();
    if input.is_empty() || input.len() > MAX_URL_LEN {
        return Err(RelayUrlError::Invalid("empty or too long"));
    }
    let url: RelayUrl = input.parse().map_err(|_| RelayUrlError::Invalid("not a URL"))?;
    if url.scheme() != "https" {
        return Err(RelayUrlError::Invalid("must use https://"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(RelayUrlError::Invalid("must not contain credentials"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(RelayUrlError::Invalid("must not contain a query or fragment"));
    }
    let host = url.host_str().filter(|h| !h.is_empty()).ok_or(RelayUrlError::Invalid("missing host"))?;
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return Err(RelayUrlError::Blocked);
    }
    if host_ip(&host).is_some_and(|ip| !is_dialable_public_ip(ip)) {
        return Err(RelayUrlError::Blocked);
    }
    Ok(url)
}

/// Resolves the relay host and rejects it if any address it maps to is not
/// public unicast (DNS pointing at loopback/LAN is an SSRF vector too).
pub async fn check_public_relay_host(url: &RelayUrl) -> Result<(), RelayUrlError> {
    let host = url.host_str().ok_or(RelayUrlError::Invalid("missing host"))?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let port = url.port_or_known_default().unwrap_or(443);
    let addrs: Vec<_> = tokio::time::timeout(PROBE_TIMEOUT, tokio::net::lookup_host((host, port)))
        .await
        .map_err(|_| RelayUrlError::Unresolved)?
        .map_err(|_| RelayUrlError::Unresolved)?
        .collect();
    if addrs.is_empty() {
        return Err(RelayUrlError::Unresolved);
    }
    if addrs.iter().any(|a| !is_dialable_public_ip(a.ip())) {
        return Err(RelayUrlError::Blocked);
    }
    Ok(())
}

/// Syntax + DNS check, tolerating a failed lookup (we may just be offline).
pub async fn validate_public_relay_url(input: &str) -> Result<RelayUrl, RelayUrlError> {
    let url = validate_relay_url(input)?;
    match check_public_relay_host(&url).await {
        Ok(()) | Err(RelayUrlError::Unresolved) => Ok(url),
        Err(e) => Err(e),
    }
}

/// Canonical display form: no trailing slash.
pub fn display_url(url: &RelayUrl) -> String {
    url.as_str().trim_end_matches('/').to_string()
}

pub fn is_default_relay(url: &RelayUrl) -> bool {
    *url == *RELAY_URL_PARSED
}

/// The relay to dial `peer_id` on: its stored relay if valid, else ours.
pub fn resolve_peer_relay(storage: &Storage, peer_id: &str) -> RelayUrl {
    storage
        .contact_relay_url(peer_id)
        .ok()
        .flatten()
        .and_then(|url| validate_relay_url(&url).ok())
        .unwrap_or_else(|| RELAY_URL_PARSED.clone())
}

// ── Presets & the active relay ──────────────────────────────────────

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedRelay {
    pub id: String,
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_token: Option<String>,
}

impl fmt::Debug for SavedRelay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SavedRelay")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("url", &self.url)
            .field("auth_token", &self.auth_token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl SavedRelay {
    pub fn default_preset() -> Self {
        Self {
            id: DEFAULT_RELAY_ID.into(),
            name: DEFAULT_RELAY_NAME.into(),
            url: RELAY_URL.into(),
            auth_token: None,
        }
    }

    pub fn is_default(&self) -> bool {
        self.id == DEFAULT_RELAY_ID
    }
}

fn custom_presets(storage: &Storage) -> Vec<SavedRelay> {
    let raw = storage.get_meta(PRESETS_KEY).ok().flatten().unwrap_or_default();
    if raw.is_empty() {
        return Vec::new();
    }
    serde_json::from_str(&raw).unwrap_or_else(|e| {
        tracing::warn!("ignoring unreadable relay presets: {e}");
        Vec::new()
    })
}

fn store_custom_presets(storage: &Storage, presets: &[SavedRelay]) -> Result<()> {
    storage.set_meta(PRESETS_KEY, &serde_json::to_string(presets)?)
}

/// The built-in default followed by the user's presets.
pub fn list_presets(storage: &Storage) -> Vec<SavedRelay> {
    std::iter::once(SavedRelay::default_preset()).chain(custom_presets(storage)).collect()
}

pub fn find_preset(storage: &Storage, id: &str) -> Option<SavedRelay> {
    list_presets(storage).into_iter().find(|p| p.id == id)
}

/// The persisted active preset, falling back to the default if it vanished.
pub fn active_preset(storage: &Storage) -> SavedRelay {
    storage
        .get_meta(ACTIVE_KEY)
        .ok()
        .flatten()
        .and_then(|id| find_preset(storage, &id))
        .unwrap_or_else(SavedRelay::default_preset)
}

pub fn set_active_relay_id(storage: &Storage, id: &str) -> Result<()> {
    storage.set_meta(ACTIVE_KEY, id)
}

/// Creates (`id: None`) or replaces a custom preset. `url` must already be
/// validated.
pub fn save_preset(
    storage: &Storage,
    id: Option<&str>,
    name: &str,
    url: &RelayUrl,
    auth_token: Option<String>,
) -> Result<SavedRelay> {
    if id == Some(DEFAULT_RELAY_ID) {
        bail!("The default relay can't be edited");
    }
    let name = name.trim();
    if name.chars().count() > MAX_NAME_LEN {
        bail!("Relay name too long");
    }
    let auth_token = auth_token.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    if auth_token.as_ref().is_some_and(|t| t.len() > MAX_TOKEN_LEN) {
        bail!("Relay token too long");
    }
    let mut presets = custom_presets(storage);
    let preset = SavedRelay {
        id: id.map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_string),
        name: if name.is_empty() {
            url.host_str().unwrap_or_default().to_string()
        } else {
            name.to_string()
        },
        url: display_url(url),
        auth_token,
    };
    match presets.iter_mut().find(|p| p.id == preset.id) {
        Some(existing) => *existing = preset.clone(),
        None if id.is_some() => bail!("Unknown relay preset"),
        None => presets.push(preset.clone()),
    }
    store_custom_presets(storage, &presets)?;
    Ok(preset)
}

pub fn delete_preset(storage: &Storage, id: &str) -> Result<()> {
    if id == DEFAULT_RELAY_ID {
        bail!("The default relay can't be deleted");
    }
    if active_preset(storage).id == id {
        bail!("Switch to another relay before deleting the active one");
    }
    let mut presets = custom_presets(storage);
    let before = presets.len();
    presets.retain(|p| p.id != id);
    if presets.len() == before {
        bail!("Unknown relay preset");
    }
    store_custom_presets(storage, &presets)
}

/// The relay the running endpoint is homed on.
#[derive(Clone)]
pub struct ActiveRelay {
    pub id: String,
    pub url: RelayUrl,
    pub auth_token: Option<String>,
    /// Handshake RTT last measured by the relay monitor.
    pub rtt_ms: Option<u32>,
}

pub type SharedRelay = Arc<RwLock<ActiveRelay>>;

impl ActiveRelay {
    pub fn from_preset(preset: &SavedRelay) -> Result<Self> {
        let url = validate_relay_url(&preset.url)?;
        Ok(Self {
            id: preset.id.clone(),
            url,
            auth_token: preset.auth_token.clone(),
            rtt_ms: None,
        })
    }

    /// The persisted active preset, or the default if it no longer parses.
    pub fn load(storage: &Storage) -> Self {
        Self::from_preset(&active_preset(storage))
            .unwrap_or_else(|_| Self::from_preset(&SavedRelay::default_preset()).expect("default relay is valid"))
    }

    pub fn relay_config(&self) -> iroh::RelayConfig {
        let config = iroh::RelayConfig::from(self.url.clone());
        match &self.auth_token {
            Some(token) => config.with_auth_token(token.clone()),
            None => config,
        }
    }

    pub fn is_custom(&self) -> bool {
        !is_default_relay(&self.url)
    }
}

pub fn read_relay(relay: &SharedRelay) -> ActiveRelay {
    relay.read().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn write_relay(relay: &SharedRelay) -> std::sync::RwLockWriteGuard<'_, ActiveRelay> {
    relay.write().unwrap_or_else(|e| e.into_inner())
}

// ── Probe ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayProbeResult {
    pub ok: bool,
    pub normalized_url: Option<String>,
    pub tls_ok: bool,
    pub public_host_ok: bool,
    pub protocol_version: Option<String>,
    pub access_ok: bool,
    pub rtt_ms: Option<u32>,
    pub error_kind: Option<String>,
    pub error_message: Option<String>,
}

impl RelayProbeResult {
    fn fail(mut self, kind: &str, message: impl fmt::Display) -> Self {
        self.error_kind = Some(kind.into());
        self.error_message = Some(message.to_string());
        self
    }
}

/// One real relay handshake (TLS + WebSocket upgrade + challenge), returning
/// its wall-clock time. Callers probing a relay we are *not* currently homed
/// on pass our real `SecretKey` so allowlist relays accept the probe; callers
/// probing the already-active relay (or measuring RTT on it) pass `None` to
/// use a throwaway key and avoid knocking our live endpoint off its relay.
pub async fn relay_handshake(
    url: &RelayUrl,
    auth_token: Option<&str>,
    min_version: ProtocolVersion,
    secret_key: Option<SecretKey>,
) -> Result<u32, ConnectError> {
    let tls = iroh_relay::tls::CaTlsConfig::default()
        .client_config(iroh_relay::tls::default_provider())?;
    let key = secret_key.unwrap_or_else(SecretKey::generate);
    let mut builder = ClientBuilder::new(url.clone(), key, iroh::dns::DnsResolver::new())
        .tls_client_config(tls)
        .min_protocol_version(min_version);
    if let Some(token) = auth_token {
        builder = builder.auth_token(token);
    }
    let started = Instant::now();
    let client = builder.connect().await?;
    let rtt = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
    drop(client);
    Ok(rtt)
}

fn error_chain(err: &dyn std::error::Error) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(inner) = source {
        // Transparent wrappers repeat their source's message.
        let inner_text = inner.to_string();
        if !text.contains(&inner_text) {
            text.push_str(": ");
            text.push_str(&inner_text);
        }
        source = inner.source();
    }
    text
}

/// `(error_kind, tls_ok)` for a failed handshake.
fn classify_connect_error(err: &ConnectError) -> (&'static str, bool) {
    let text = error_chain(err);
    let status = |code: &str| text.contains(&format!("status code {code}"));
    match err {
        ConnectError::Dial { .. } | ConnectError::Tls { .. } => ("no_answer", false),
        ConnectError::NoCommonProtocolVersion { .. } | ConnectError::BadVersionHeader { .. } => {
            ("old_protocol", true)
        }
        ConnectError::Handshake {
            source: handshake::Error::ServerDeniedAuth { .. },
            ..
        } => ("access_denied", true),
        ConnectError::UnexpectedUpgradeStatus { code, .. } if matches!(code.as_u16(), 401 | 403) => {
            ("access_denied", true)
        }
        ConnectError::Websocket { .. } if status("401") || status("403") => ("access_denied", true),
        // Relays older than 1.6 answer a v3-only offer with HTTP 400.
        ConnectError::Websocket { .. } if status("400") => ("old_protocol", true),
        _ => ("not_a_relay", true),
    }
}

/// Validates `input`, checks its host resolves to public addresses, then runs
/// one v3 handshake against it.
pub async fn probe_relay(
    input: &str,
    auth_token: Option<&str>,
    secret_key: Option<SecretKey>,
) -> RelayProbeResult {
    let result = RelayProbeResult::default();
    let url = match validate_relay_url(input) {
        Ok(url) => url,
        Err(e) => return result.fail(e.kind(), e),
    };
    let mut result = RelayProbeResult {
        normalized_url: Some(display_url(&url)),
        ..result
    };
    if let Err(e) = check_public_relay_host(&url).await {
        return result.fail(e.kind(), e);
    }
    result.public_host_ok = true;
    let auth_token = auth_token.map(str::trim).filter(|t| !t.is_empty());
    match tokio::time::timeout(
        PROBE_TIMEOUT,
        relay_handshake(&url, auth_token, ProtocolVersion::V3, secret_key),
    )
    .await
    {
        Err(_) => result.fail("no_answer", "relay did not answer within 10 s"),
        Ok(Err(e)) => {
            let (kind, tls_ok) = classify_connect_error(&e);
            result.tls_ok = tls_ok;
            result.fail(kind, error_chain(&e))
        }
        Ok(Ok(rtt)) => RelayProbeResult {
            ok: true,
            tls_ok: true,
            access_ok: true,
            protocol_version: Some(ProtocolVersion::V3.to_str().into()),
            rtt_ms: Some(rtt),
            ..result
        },
    }
}

// ── Contact address ─────────────────────────────────────────────────

/// `node_id` on the default relay (backwards compatible), else
/// `nafaq:<node_id>@<host[:port][/path]>`.
pub fn format_contact_address(node_id: &str, relay_url: &RelayUrl) -> String {
    if is_default_relay(relay_url) {
        return node_id.to_string();
    }
    let host = display_url(relay_url);
    format!("nafaq:{node_id}@{}", host.trim_start_matches("https://"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedContactAddress {
    pub node_id: String,
    /// `None` = the default relay.
    pub relay_url: Option<String>,
}

fn relay_from_host(host: &str) -> Result<Option<String>> {
    let host = host.trim();
    let url = if host.contains("://") {
        host.to_string()
    } else {
        format!("https://{host}")
    };
    let url = validate_relay_url(&url)?;
    Ok((!is_default_relay(&url)).then(|| display_url(&url)))
}

pub fn parse_contact_address(input: &str) -> Result<ParsedContactAddress> {
    let input = input.trim();
    if input.len() > MAX_URL_LEN + 128 {
        bail!("Contact address too long");
    }
    let prefixed = CONTACT_PREFIXES.iter().find_map(|p| {
        input
            .get(..p.len())
            .filter(|head| head.eq_ignore_ascii_case(p))
            .map(|_| &input[p.len()..])
    });
    let (id, relay_url) = match prefixed {
        None => (input, None),
        Some(rest) => {
            let (id, host) = rest.split_once('@').ok_or_else(|| anyhow!("Contact address has no relay host"))?;
            (id, relay_from_host(host)?)
        }
    };
    let node_id = parse_node_id(id)?;
    Ok(ParsedContactAddress { node_id, relay_url })
}

fn parse_node_id(id: &str) -> Result<String> {
    let id = id.trim();
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("Invalid node id");
    }
    canonical_node_id(id).ok_or_else(|| anyhow!("Invalid node id"))
}

// ── Relay setup URI ─────────────────────────────────────────────────

#[derive(Serialize, Deserialize)]
struct SetupPayload {
    url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    contact_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    contact_name: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelaySetup {
    pub url: String,
    pub name: Option<String>,
    pub auth_token: Option<String>,
    pub contact_node_id: Option<String>,
    pub contact_name: Option<String>,
}

impl fmt::Debug for RelaySetup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelaySetup")
            .field("url", &self.url)
            .field("name", &self.name)
            .field("auth_token", &self.auth_token.as_ref().map(|_| "<redacted>"))
            .field("contact_node_id", &self.contact_node_id)
            .field("contact_name", &self.contact_name)
            .finish()
    }
}

/// `nafaq-relay-v1:<base64url(json)>`.
pub fn encode_relay_setup_uri(setup: &RelaySetup) -> Result<String> {
    let payload = SetupPayload {
        url: setup.url.clone(),
        name: setup.name.clone(),
        token: setup.auth_token.clone(),
        contact_node_id: setup.contact_node_id.clone(),
        contact_name: setup.contact_name.clone(),
    };
    Ok(format!("{SETUP_URI_PREFIX}{}", URL_B64.encode(serde_json::to_vec(&payload)?)))
}

pub fn decode_relay_setup_uri(uri: &str) -> Result<RelaySetup> {
    let uri = uri.trim();
    if uri.len() > MAX_SETUP_URI_LEN {
        bail!("Relay setup link too long");
    }
    let encoded = uri
        .strip_prefix(SETUP_URI_PREFIX)
        .ok_or_else(|| anyhow!("Not a nafaq relay setup link"))?;
    let bytes = URL_B64
        .decode(encoded)
        .map_err(|_| anyhow!("Relay setup link is not valid base64"))?;
    let payload: SetupPayload =
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("Relay setup link is malformed"))?;
    let url = validate_relay_url(&payload.url)?;
    let trimmed = |s: Option<String>, max: usize| {
        s.map(|s| s.trim().chars().take(max).collect::<String>()).filter(|s| !s.is_empty())
    };
    Ok(RelaySetup {
        url: display_url(&url),
        name: trimmed(payload.name, MAX_NAME_LEN),
        auth_token: trimmed(payload.token, MAX_TOKEN_LEN),
        contact_node_id: payload.contact_node_id.as_deref().map(parse_node_id).transpose()?,
        contact_name: trimmed(payload.contact_name, MAX_NAME_LEN),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node_id() -> String {
        SecretKey::generate().public().to_string()
    }

    #[test]
    fn relay_url_validation_rejects_unsafe_and_accepts_public_https() {
        for bad in [
            "http://relay.example.com",
            "ftp://relay.example.com",
            "https://localhost",
            "https://foo.localhost",
            "https://127.0.0.1",
            "https://10.1.2.3",
            "https://192.168.1.1",
            "https://172.16.0.1",
            "https://169.254.169.254",
            "https://100.64.0.1",
            "https://0.0.0.0",
            "https://[::1]",
            "https://[fc00::1]",
            "https://[fe80::1]",
            "https://[::ffff:127.0.0.1]",
            "https://user:pass@relay.example.com",
            "https://relay.example.com/?x=1",
            "",
            "not a url",
        ] {
            assert!(validate_relay_url(bad).is_err(), "{bad} should be rejected");
        }
        assert_eq!(validate_relay_url("http://x.example").unwrap_err().kind(), "invalid_url");
        assert_eq!(validate_relay_url("https://10.0.0.1").unwrap_err().kind(), "blocked_host");

        let url = validate_relay_url(" https://relay.example.com/ ").unwrap();
        assert_eq!(display_url(&url), "https://relay.example.com");
        assert_eq!(
            display_url(&validate_relay_url("https://relay.example.com:8443/iroh").unwrap()),
            "https://relay.example.com:8443/iroh"
        );
        assert!(validate_relay_url("https://8.8.8.8").is_ok());
        assert!(validate_relay_url(RELAY_URL).is_ok());
    }

    #[tokio::test]
    async fn public_host_check_rejects_private_ip_literals_without_dns() {
        let url: RelayUrl = "https://127.0.0.1".parse().unwrap();
        assert_eq!(check_public_relay_host(&url).await, Err(RelayUrlError::Blocked));
        let url: RelayUrl = "https://8.8.8.8".parse().unwrap();
        assert_eq!(check_public_relay_host(&url).await, Ok(()));
    }

    #[tokio::test]
    async fn probe_reports_invalid_and_blocked_before_dialing() {
        let invalid = probe_relay("http://relay.example.com", None, None).await;
        assert!(!invalid.ok);
        assert_eq!(invalid.error_kind.as_deref(), Some("invalid_url"));
        let blocked = probe_relay("https://192.168.0.10", None, None).await;
        assert_eq!(blocked.error_kind.as_deref(), Some("blocked_host"));
        assert!(!blocked.public_host_ok);
    }

    #[test]
    fn contact_address_round_trips() {
        let id = node_id();
        let default = RELAY_URL_PARSED.clone();
        assert_eq!(format_contact_address(&id, &default), id);
        assert_eq!(
            parse_contact_address(&id).unwrap(),
            ParsedContactAddress { node_id: id.clone(), relay_url: None }
        );

        let custom = validate_relay_url("https://relay.example.com").unwrap();
        let address = format_contact_address(&id, &custom);
        assert_eq!(address, format!("nafaq:{id}@relay.example.com"));
        let parsed = parse_contact_address(&address).unwrap();
        assert_eq!(parsed.relay_url.as_deref(), Some("https://relay.example.com"));
        assert_eq!(parsed.node_id, id);

        let with_port = validate_relay_url("https://relay.example.com:8443/iroh/").unwrap();
        let address = format_contact_address(&id, &with_port);
        assert_eq!(address, format!("nafaq:{id}@relay.example.com:8443/iroh"));
        assert_eq!(
            parse_contact_address(&address).unwrap().relay_url.as_deref(),
            Some("https://relay.example.com:8443/iroh")
        );

        let upper = format!("NAFAQ://{}@https://relay.example.com/", id.to_uppercase());
        assert_eq!(parse_contact_address(&upper).unwrap().node_id, id);
        let on_default = format!("nafaq:{id}@iroh-relay.sanad.ink");
        assert_eq!(parse_contact_address(&on_default).unwrap().relay_url, None);

        for bad in [
            "nafaq:abc@relay.example.com".to_string(),
            format!("nafaq:{id}"),
            format!("nafaq:{id}@127.0.0.1"),
            format!("nafaq:{id}@http://relay.example.com"),
            format!("nafaq:{id}@"),
            "zz".repeat(32),
        ] {
            assert!(parse_contact_address(&bad).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn relay_setup_uri_round_trips() {
        let id = node_id();
        let full = RelaySetup {
            url: "https://relay.example.com".into(),
            name: Some("Home".into()),
            auth_token: Some("s3cret".into()),
            contact_node_id: Some(id.clone()),
            contact_name: Some("Alice".into()),
        };
        let uri = encode_relay_setup_uri(&full).unwrap();
        assert!(uri.starts_with(SETUP_URI_PREFIX));
        assert_eq!(decode_relay_setup_uri(&uri).unwrap(), full);

        let bare = RelaySetup {
            url: "https://relay.example.com".into(),
            name: None,
            auth_token: None,
            contact_node_id: None,
            contact_name: None,
        };
        let uri = encode_relay_setup_uri(&bare).unwrap();
        let json = String::from_utf8(URL_B64.decode(&uri[SETUP_URI_PREFIX.len()..]).unwrap()).unwrap();
        assert_eq!(json, r#"{"url":"https://relay.example.com"}"#);
        assert_eq!(decode_relay_setup_uri(&uri).unwrap(), bare);

        assert!(decode_relay_setup_uri("nafaq-relay-v1:%%%").is_err());
        assert!(decode_relay_setup_uri("https://relay.example.com").is_err());
        let private = RelaySetup { url: "https://10.0.0.1".into(), ..bare.clone() };
        assert!(decode_relay_setup_uri(&encode_relay_setup_uri(&private).unwrap()).is_err());
        let bad_contact = RelaySetup { contact_node_id: Some("nope".into()), ..bare };
        assert!(decode_relay_setup_uri(&encode_relay_setup_uri(&bad_contact).unwrap()).is_err());
    }

    #[test]
    fn preset_crud_protects_default_and_active() {
        let storage = Storage::open_in_memory().unwrap();
        assert_eq!(list_presets(&storage), vec![SavedRelay::default_preset()]);
        assert!(active_preset(&storage).is_default());

        let url = validate_relay_url("https://relay.example.com/").unwrap();
        let saved = save_preset(&storage, None, " Home ", &url, Some(" tok ".into())).unwrap();
        assert_eq!(saved.name, "Home");
        assert_eq!(saved.url, "https://relay.example.com");
        assert_eq!(saved.auth_token.as_deref(), Some("tok"));
        assert_eq!(list_presets(&storage).len(), 2);

        let renamed = save_preset(&storage, Some(&saved.id), "Work", &url, None).unwrap();
        assert_eq!(find_preset(&storage, &saved.id).unwrap(), renamed);
        assert!(save_preset(&storage, Some("missing"), "x", &url, None).is_err());
        assert!(save_preset(&storage, Some(DEFAULT_RELAY_ID), "x", &url, None).is_err());
        assert!(!format!("{:?}", SavedRelay { auth_token: Some("tok".into()), ..renamed.clone() }).contains(r#""tok""#));

        set_active_relay_id(&storage, &saved.id).unwrap();
        assert_eq!(active_preset(&storage).id, saved.id);
        assert!(ActiveRelay::load(&storage).is_custom());
        assert!(delete_preset(&storage, &saved.id).is_err(), "active preset");
        assert!(delete_preset(&storage, DEFAULT_RELAY_ID).is_err(), "default preset");

        set_active_relay_id(&storage, DEFAULT_RELAY_ID).unwrap();
        delete_preset(&storage, &saved.id).unwrap();
        assert!(delete_preset(&storage, &saved.id).is_err());
        assert_eq!(list_presets(&storage).len(), 1);

        // A dangling active id falls back to the default.
        set_active_relay_id(&storage, "gone").unwrap();
        assert!(active_preset(&storage).is_default());
        assert!(!ActiveRelay::load(&storage).is_custom());
    }

    #[test]
    fn active_relay_config_carries_token() {
        let preset = SavedRelay {
            id: "x".into(),
            name: "x".into(),
            url: "https://relay.example.com".into(),
            auth_token: Some("tok".into()),
        };
        let active = ActiveRelay::from_preset(&preset).unwrap();
        assert_eq!(active.relay_config().auth_token.as_deref(), Some("tok"));
        assert!(active.is_custom());
    }
}
