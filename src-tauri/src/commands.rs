use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use base64::Engine;
use iroh::SecretKey;
use tauri::{Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_store::StoreExt;

use crate::blobs;
use crate::call_auth::CallTicket;
use crate::codec::{AudioEncoder, VideoEncoder};
use crate::connection::{canonical_node_id, ConnectionManager};
use crate::identity::{self, IdentityStatus};
use crate::messages::{Contact, ControlAction, DmMessage, Event, RelayStatusKind};
use crate::node;
use crate::relay_config::{self, ActiveRelay, ParsedContactAddress, RelayProbeResult, RelaySetup};
use crate::runtime::{NodeHandles, NodeRuntime};
use crate::state::{AppState, IdentityPhase, IdentityRuntimeState};
use crate::storage::{
    CallHistoryEntry, ConversationSummary, GroupMessage, GroupRoomSummary, Storage, StoredDmMessage,
};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

const MAX_TICKET_LEN: usize = 4096;
const MAX_CHAT_LEN: usize = 64 * 1024; // 64 KB
const MAX_RESOLUTION: u32 = 4096;
const MAX_DISPLAY_NAME_LEN: usize = 64;
const MAX_PASSPHRASE_LEN: usize = 1024;
const MAX_BACKUP_LEN: usize = 4096;
const DEFAULT_DM_PAGE: u32 = 200;
const MAX_DM_PAGE: u32 = 2000;
const FILE_PROGRESS_MIN_BYTES: u64 = 256 * 1024;
const FILE_PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(100);

/// Every peer id crossing the command boundary is parsed as an
/// `iroh::PublicKey` and re-rendered canonically, so it matches the ids
/// connections, storage and presence are keyed by.
fn canonical_peer(peer_id: &str) -> Result<String, String> {
    if peer_id.len() > 256 {
        return Err("Invalid peer id".into());
    }
    canonical_node_id(peer_id).ok_or_else(|| "Invalid peer id".to_string())
}

fn validate_resolution(width: u32, height: u32) -> Result<(), String> {
    if width == 0 || width > MAX_RESOLUTION || height == 0 || height > MAX_RESOLUTION {
        return Err("Invalid resolution".into());
    }
    Ok(())
}

fn err_string(e: impl std::fmt::Display) -> String {
    e.to_string()
}

// ── Identity ────────────────────────────────────────────────────────

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityStatusResponse {
    pub status: IdentityPhase,
    pub node_id: Option<String>,
    pub expected_node_id: Option<String>,
    pub storage_backend: Option<String>,
    pub reason: Option<String>,
}

#[tauri::command]
pub async fn get_identity_status(state: State<'_, AppState>) -> Result<IdentityStatusResponse, String> {
    let identity = state.identity_state.read().await;
    Ok(IdentityStatusResponse {
        status: identity.phase,
        node_id: identity.node_id.clone(),
        expected_node_id: identity.expected_node_id.clone(),
        storage_backend: identity.storage_backend.clone(),
        reason: identity.reason.clone(),
    })
}

#[tauri::command]
pub async fn export_identity_backup(passphrase: String, state: State<'_, AppState>) -> Result<String, String> {
    if passphrase.len() > MAX_PASSPHRASE_LEN {
        return Err("Passphrase too long".into());
    }
    let key = state
        .identity_state
        .read()
        .await
        .secret_key
        .clone()
        .ok_or("No identity loaded to back up")?;
    // Argon2id is deliberately expensive: keep it off the async workers.
    tokio::task::spawn_blocking(move || identity::export_encrypted_backup(&key, &passphrase))
        .await
        .map_err(err_string)?
        .map_err(err_string)
}

#[tauri::command]
pub async fn import_identity_backup(
    backup: String,
    passphrase: String,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<String, String> {
    if backup.len() > MAX_BACKUP_LEN || passphrase.len() > MAX_PASSPHRASE_LEN {
        return Err("Backup or passphrase too long".into());
    }
    let _guard = state.identity_lock.lock().await;
    let storage = state.storage.clone();
    let (key, backend) = tokio::task::spawn_blocking(move || -> anyhow::Result<(SecretKey, String)> {
        let key = identity::import_encrypted_backup(&backup, &passphrase)?;
        let backend = identity::default_secret_backend(&app);
        let store = app.store("settings.json")?;
        identity::persist_identity_to_backend(backend.as_ref(), &store, &storage, &key)?;
        Ok((key, backend.backend_name().to_string()))
    })
    .await
    .map_err(err_string)?
    .map_err(err_string)?;
    restart_node(&state, key, &backend, IdentityStatus::LoadedPersistent).await
}

#[tauri::command]
pub async fn reset_identity(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<String, String> {
    let _guard = state.identity_lock.lock().await;
    let storage = state.storage.clone();
    let (key, backend) = tokio::task::spawn_blocking(move || -> anyhow::Result<(SecretKey, String)> {
        let backend = identity::default_secret_backend(&app);
        let store = app.store("settings.json")?;
        let loaded = identity::reset_identity_with_backend(backend.as_ref(), &store, &storage)?;
        Ok((loaded.secret_key, loaded.storage_backend.to_string()))
    })
    .await
    .map_err(err_string)?
    .map_err(err_string)?;
    restart_node(&state, key, &backend, IdentityStatus::CreatedPersistent).await
}

/// Stops the running node (if any) and starts one with `key`, live.
async fn restart_node(
    state: &AppState,
    key: SecretKey,
    backend: &str,
    legacy_status: IdentityStatus,
) -> Result<String, String> {
    use std::sync::atomic::Ordering;
    state.identity_epoch.fetch_add(1, Ordering::AcqRel);
    state.node_starting.store(true, Ordering::Release);
    state.abort_active_downloads();
    let previous = state.runtime.write().await.take();
    if let Some(previous) = previous {
        previous.shutdown().await;
    }
    *state.identity_state.write().await = IdentityRuntimeState::ready(key.clone(), backend, legacy_status);
    let started = NodeRuntime::start(&state.runtime_deps, key).await;
    let result = match started {
        Ok(runtime) => {
            let node_id = runtime.handles.endpoint.id().to_string();
            *state.runtime.write().await = Some(runtime);
            Ok(node_id)
        }
        Err(e) => Err(format!("Identity saved, but networking failed to start: {e}")),
    };
    state.node_starting.store(false, Ordering::Release);
    result
}

// ── Node / relay ────────────────────────────────────────────────────

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeInfo {
    pub id: String,
    pub ticket: Option<String>,
    pub relay_status: RelayStatusKind,
    pub iroh_version: &'static str,
    pub identity_status: IdentityPhase,
    pub relay_url: String,
    pub is_custom_relay: bool,
    pub relay_rtt_ms: Option<u32>,
}

/// Never blocks on the network: offline or in recovery mode it reports what
/// it knows.
#[tauri::command]
pub async fn get_node_info(state: State<'_, AppState>) -> Result<NodeInfo, String> {
    let identity = state.identity_state.read().await.clone();
    let node = state.node_now().await;
    let relay = active_relay(&state, node.as_ref());
    let (id, ticket, relay_status) = match node {
        Some(node) => (
            node.endpoint.id().to_string(),
            node.latest_ticket.lock().await.clone(),
            node.relay_status.lock().await.clone(),
        ),
        None => (
            identity.node_id.or(identity.expected_node_id).unwrap_or_default(),
            None,
            if state.node_is_starting() {
                RelayStatusKind::Starting
            } else {
                RelayStatusKind::Offline
            },
        ),
    };
    Ok(NodeInfo {
        id,
        ticket,
        relay_status,
        iroh_version: node::IROH_VERSION,
        identity_status: identity.phase,
        relay_url: relay_config::display_url(&relay.url),
        is_custom_relay: relay.is_custom(),
        relay_rtt_ms: relay.rtt_ms,
    })
}

/// Wakes the relay monitor now instead of after its backoff.
#[tauri::command]
pub async fn retry_relay(state: State<'_, AppState>) -> Result<(), String> {
    state.node().await?.relay_retry_notify.notify_one();
    Ok(())
}

// ── Relays ──────────────────────────────────────────────────────────

/// The running node's relay, or the persisted choice while it's down.
fn active_relay(state: &AppState, node: Option<&NodeHandles>) -> ActiveRelay {
    match node {
        Some(node) => relay_config::read_relay(&node.relay),
        None => ActiveRelay::load(&state.storage),
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayPresetView {
    pub id: String,
    pub name: String,
    pub url: String,
    pub has_token: bool,
    pub is_default: bool,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContactRef {
    pub node_id: String,
    pub display_name: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayConfigSnapshot {
    pub active_id: String,
    pub active_url: String,
    pub is_custom: bool,
    pub presets: Vec<RelayPresetView>,
    pub in_call: bool,
    /// Contacts that hear about a switch right away.
    pub online_contacts: Vec<ContactRef>,
    /// Contacts that learn the new relay when they next connect.
    pub offline_contact_count: usize,
}

async fn relay_snapshot(state: &AppState) -> Result<RelayConfigSnapshot, String> {
    let node = state.node_now().await;
    let active = active_relay(state, node.as_ref());
    let (presence, in_call) = match &node {
        Some(node) => (node.presence.snapshot().await, node.conn_manager.in_call().await),
        None => (HashMap::new(), false),
    };
    let (online, offline): (Vec<Contact>, Vec<Contact>) = list_contacts(state)?
        .into_iter()
        .filter(|c| !c.blocked)
        .partition(|c| presence.get(&c.node_id).copied().unwrap_or(false));
    Ok(RelayConfigSnapshot {
        active_id: active.id.clone(),
        active_url: relay_config::display_url(&active.url),
        is_custom: active.is_custom(),
        presets: relay_config::list_presets(&state.storage)
            .into_iter()
            .map(|p| RelayPresetView {
                is_default: p.is_default(),
                has_token: p.auth_token.is_some(),
                id: p.id,
                name: p.name,
                url: p.url,
            })
            .collect(),
        in_call,
        online_contacts: online
            .into_iter()
            .map(|c| ContactRef {
                node_id: c.node_id,
                display_name: c.display_name,
            })
            .collect(),
        offline_contact_count: offline.len(),
    })
}

#[tauri::command]
pub async fn get_relay_config(state: State<'_, AppState>) -> Result<RelayConfigSnapshot, String> {
    relay_snapshot(&state).await
}

#[tauri::command]
pub async fn probe_relay(
    url: String,
    auth_token: Option<String>,
    state: State<'_, AppState>,
) -> Result<RelayProbeResult, String> {
    // Use our real key when probing a different relay so allowlist relays
    // accept us; use a throwaway key if probing the relay we're already on
    // (connecting twice with the same key kicks the live endpoint off).
    let node = state.node_now().await;
    let active_url = active_relay(&state, node.as_ref()).url;
    let same_as_active = relay_config::validate_relay_url(&url)
        .map(|parsed| parsed == active_url)
        .unwrap_or(false);
    let key = if same_as_active {
        None
    } else {
        state.identity_state.read().await.secret_key.clone()
    };
    Ok(relay_config::probe_relay(&url, auth_token.as_deref(), key).await)
}

/// Applies `preset` live, or just records it if the node isn't running.
async fn apply_relay(state: &AppState, preset: &relay_config::SavedRelay) -> Result<(), String> {
    match state.node_now().await {
        Some(node) => node.switch_relay(&state.storage, preset).await.map_err(err_string),
        None => relay_config::set_active_relay_id(&state.storage, &preset.id).map_err(err_string),
    }
}

#[tauri::command]
pub async fn save_relay_preset(
    name: String,
    url: String,
    auth_token: Option<String>,
    id: Option<String>,
    state: State<'_, AppState>,
) -> Result<RelayConfigSnapshot, String> {
    let url = relay_config::validate_public_relay_url(&url).await.map_err(err_string)?;
    let node = state.node_now().await;
    let edits_active = id.is_some() && id.as_deref() == Some(active_relay(&state, node.as_ref()).id.as_str());
    if edits_active {
        if let Some(node) = &node {
            if node.conn_manager.in_call().await {
                return Err("Can't change the active relay during a call".into());
            }
        }
    }
    let preset = relay_config::save_preset(&state.storage, id.as_deref(), &name, &url, auth_token)
        .map_err(err_string)?;
    if edits_active {
        apply_relay(&state, &preset).await?;
    }
    relay_snapshot(&state).await
}

#[tauri::command]
pub async fn delete_relay_preset(id: String, state: State<'_, AppState>) -> Result<RelayConfigSnapshot, String> {
    relay_config::delete_preset(&state.storage, &id).map_err(err_string)?;
    relay_snapshot(&state).await
}

#[tauri::command]
pub async fn switch_relay(id: String, state: State<'_, AppState>) -> Result<RelayConfigSnapshot, String> {
    let preset = relay_config::find_preset(&state.storage, &id).ok_or("Unknown relay preset")?;
    apply_relay(&state, &preset).await?;
    relay_snapshot(&state).await
}

/// A `nafaq-relay-v1:` link for preset `id` (token included), optionally
/// carrying our own contact details.
#[tauri::command]
pub async fn export_relay_setup_uri(
    id: String,
    include_contact: bool,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let preset = relay_config::find_preset(&state.storage, &id).ok_or("Unknown relay preset")?;
    let (contact_node_id, contact_name) = if include_contact {
        let node_id = state.identity_state.read().await.node_id.clone();
        let name = app
            .store("settings.json")
            .ok()
            .and_then(|store| store.get("display_name"))
            .and_then(|v| v.as_str().map(String::from));
        (node_id, name)
    } else {
        (None, None)
    };
    relay_config::encode_relay_setup_uri(&RelaySetup {
        url: preset.url,
        name: Some(preset.name),
        auth_token: preset.auth_token,
        contact_node_id,
        contact_name,
    })
    .map_err(err_string)
}

#[tauri::command]
pub fn parse_relay_setup_uri(uri: String) -> Result<RelaySetup, String> {
    relay_config::decode_relay_setup_uri(&uri).map_err(err_string)
}

#[tauri::command]
pub fn parse_contact_address(input: String) -> Result<ParsedContactAddress, String> {
    relay_config::parse_contact_address(&input).map_err(err_string)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareAddressInfo {
    pub address: String,
    pub node_id: String,
    pub relay_url: String,
    pub is_custom_relay: bool,
}

#[tauri::command]
pub async fn get_share_address(state: State<'_, AppState>) -> Result<ShareAddressInfo, String> {
    let node = state.node_now().await;
    let node_id = match &node {
        Some(node) => node.endpoint.id().to_string(),
        None => state
            .identity_state
            .read()
            .await
            .node_id
            .clone()
            .ok_or("No identity loaded")?,
    };
    let relay = active_relay(&state, node.as_ref());
    Ok(ShareAddressInfo {
        address: relay_config::format_contact_address(&node_id, &relay.url),
        node_id,
        relay_url: relay_config::display_url(&relay.url),
        is_custom_relay: relay.is_custom(),
    })
}

#[derive(serde::Serialize)]
pub struct MediaWsInfo {
    pub url: String,
    pub token: String,
}

#[tauri::command]
pub async fn get_media_ws_info(state: State<'_, AppState>) -> Result<MediaWsInfo, String> {
    Ok(MediaWsInfo {
        url: state.media_ws.url(),
        token: state.media_ws.token().to_string(),
    })
}

/// WebView console output (warnings, errors, media stats) mirrored into the
/// backend log, so one log holds both sides of a call problem.
#[tauri::command]
pub fn frontend_log(level: String, message: String) {
    let message: String = message.chars().take(4000).collect();
    match level.as_str() {
        "error" => tracing::error!(target: "nafaq::webview", "{message}"),
        "warn" => tracing::warn!(target: "nafaq::webview", "{message}"),
        _ => tracing::info!(target: "nafaq::webview", "{message}"),
    }
}

/// The recent diagnostic log (Settings → copy), to paste into a bug report.
#[tauri::command]
pub fn read_diagnostic_log() -> String {
    crate::logfile::tail()
}

/// A call ticket to join on startup (`NAFAQ_DEV_AUTOJOIN`), for driving a
/// call against the headless media bot (`media_bot.rs`) without clicking.
/// Only whoever launches the process can set it, so release builds honour it
/// too: that is how the signed bundle gets tested end to end.
#[tauri::command]
pub fn dev_autojoin_ticket() -> Option<String> {
    std::env::var("NAFAQ_DEV_AUTOJOIN").ok().filter(|t| !t.is_empty())
}

/// Counterpart of `dev_autojoin_ticket` for driving an app-to-app call on
/// one machine: with `NAFAQ_DEV_AUTOHOST=<file>` set, the app hosts a call on
/// startup and writes the call ticket to that file for the joiner.
#[tauri::command]
pub fn dev_autohost_publish(ticket: Option<String>) -> Result<bool, String> {
    #[cfg(not(debug_assertions))]
    {
        let _ = ticket;
        return Ok(false);
    }
    #[cfg(debug_assertions)]
    {
        let Some(path) = std::env::var("NAFAQ_DEV_AUTOHOST").ok().filter(|p| !p.is_empty()) else {
            return Ok(false);
        };
        if let Some(ticket) = ticket {
            std::fs::write(&path, ticket).map_err(err_string)?;
        }
        Ok(true)
    }
}

/// Layout tour for visual checks (`NAFAQ_DEV_TOUR=<file>`): the frontend
/// walks the screens at several window sizes and reports each step here; a
/// script watching the file captures the window. No-ops unless the env var
/// is set by whoever launched the app.
fn dev_tour_file() -> Option<String> {
    std::env::var("NAFAQ_DEV_TOUR").ok().filter(|p| !p.is_empty())
}

#[tauri::command]
pub fn dev_tour_enabled() -> bool {
    dev_tour_file().is_some()
}

#[tauri::command]
pub fn dev_tour_resize(window: tauri::Window, width: f64, height: f64) -> Result<(), String> {
    if dev_tour_file().is_none() {
        return Ok(());
    }
    // Onto the primary display first: a window on a narrow monitor is
    // clamped to that monitor's width.
    let _ = window.set_position(tauri::LogicalPosition::new(40.0, 60.0));
    window
        .set_size(tauri::LogicalSize::new(width, height))
        .map_err(err_string)
}

#[tauri::command]
pub fn dev_tour_ready(step: String) -> Result<(), String> {
    #[cfg(not(debug_assertions))]
    {
        let _ = step;
        return Ok(());
    }
    #[cfg(debug_assertions)]
    {
        let Some(path) = dev_tour_file() else {
            return Ok(());
        };
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(err_string)?;
        writeln!(file, "{step}").map_err(err_string)
    }
}

/// Pauses presence gossip while a mobile app is backgrounded.
#[tauri::command]
pub async fn set_app_foreground(foreground: bool, state: State<'_, AppState>) -> Result<(), String> {
    if let Some(node) = state.node_now().await {
        node.presence.set_foreground(foreground).await;
    }
    Ok(())
}

// ── Calls ───────────────────────────────────────────────────────────

/// Opens (or keeps) a call session and returns its `nafaq-call-v1:` ticket.
/// Refreshing the invite during a call reuses the same room secret.
#[tauri::command]
pub async fn create_call(state: State<'_, AppState>) -> Result<String, String> {
    let node = state.node().await?;
    let conn = &node.conn_manager;
    // The session must be open before the ticket leaves us (a fast joiner
    // can't race the gate); rolled back below if we can't produce one.
    let (room_secret, newly_opened) = conn.begin_call_session();

    let existing = node.latest_ticket.lock().await.clone();
    let endpoint_ticket = match existing {
        Some(ticket) => ticket,
        None => match node::generate_ticket_when_online(&node.endpoint).await {
            Ok(ticket) => {
                let mut latest = node.latest_ticket.lock().await;
                if latest.as_deref() != Some(ticket.as_str()) {
                    *latest = Some(ticket.clone());
                    drop(latest);
                    conn.event_bus().send(Event::TicketRefreshed {
                        ticket: ticket.clone(),
                    });
                }
                ticket
            }
            Err(e) => {
                if newly_opened {
                    conn.rollback_call_session(room_secret).await;
                }
                return Err(e.to_string());
            }
        },
    };
    Ok(CallTicket::new(endpoint_ticket, room_secret).encode())
}

#[tauri::command]
pub async fn join_call(ticket: String, state: State<'_, AppState>) -> Result<String, String> {
    if ticket.len() > MAX_TICKET_LEN {
        return Err("Ticket too large".into());
    }
    let call_ticket = CallTicket::decode(&ticket).map_err(err_string)?;
    let node = state.node().await?;
    let conn = &node.conn_manager;
    let previous = conn.active_call_secret();
    if previous.is_some_and(|s| s != call_ticket.room_secret) && conn.peer_count().await > 0 {
        return Err("Already in another call".into());
    }
    conn.set_active_call(Some(call_ticket.room_secret));
    let started = Instant::now();
    tracing::info!("Joining call");
    match conn
        .connect_to_peer_with_ticket(&node.endpoint, &call_ticket.endpoint_ticket)
        .await
    {
        // setup_connection already emits PeerConnected.
        Ok(peer_id) => {
            tracing::info!("Joined call in {:.1}s", started.elapsed().as_secs_f32());
            Ok(peer_id)
        }
        Err(e) => {
            tracing::warn!("Joining call failed after {:.1}s: {e}", started.elapsed().as_secs_f32());
            // Don't leave the gate open (or pointing at the wrong room) on
            // a failed join, and never reopen a session that `leave_call_session`
            // cleared while we were dialing.
            if conn.peer_count().await == 0
                && conn.active_call_secret() == Some(call_ticket.room_secret)
            {
                conn.set_active_call(previous);
            }
            Err(e.to_string())
        }
    }
}

/// The local user left the call screen: stop accepting inbound call dials.
#[tauri::command]
pub async fn leave_call_session(state: State<'_, AppState>) -> Result<(), String> {
    let node = state.node().await?;
    if node.conn_manager.peer_count().await == 0 {
        node.conn_manager.set_active_call(None);
    }
    Ok(())
}

#[tauri::command]
pub async fn end_call(peer_id: String, state: State<'_, AppState>) -> Result<(), String> {
    let peer_id = canonical_peer(&peer_id)?;
    state
        .node()
        .await?
        .conn_manager
        .disconnect_peer(&peer_id)
        .await
        .map_err(err_string)
}

/// Caller gives up on a pending invite before the callee answered. Best-effort
/// notifies the callee, and closes our call session unless a call is live.
#[tauri::command]
pub async fn cancel_call(peer_id: String, state: State<'_, AppState>) -> Result<(), String> {
    let peer_id = canonical_peer(&peer_id)?;
    let node = state.node().await?;
    if let Err(e) = node.conn_manager.send_dm(&peer_id, &DmMessage::CallCancel).await {
        tracing::warn!("Failed to deliver call cancel to {peer_id}: {e}");
    }
    if node.conn_manager.peer_count().await == 0 {
        node.conn_manager.set_active_call(None);
    }
    Ok(())
}

#[tauri::command]
pub async fn send_call_decline(peer_id: String, state: State<'_, AppState>) -> Result<(), String> {
    let peer_id = canonical_peer(&peer_id)?;
    state
        .node()
        .await?
        .conn_manager
        .send_dm(&peer_id, &DmMessage::CallDecline)
        .await
        .map_err(err_string)
}

#[tauri::command]
pub async fn send_chat(peer_id: String, message: String, state: State<'_, AppState>) -> Result<(), String> {
    let peer_id = canonical_peer(&peer_id)?;
    if message.len() > MAX_CHAT_LEN {
        return Err("Message too long".into());
    }
    state
        .node()
        .await?
        .conn_manager
        .send_chat(&peer_id, &message)
        .await
        .map_err(err_string)
}

#[tauri::command]
pub async fn send_chat_all(message: String, state: State<'_, AppState>) -> Result<Vec<String>, String> {
    if message.len() > MAX_CHAT_LEN {
        return Err("Message too long".into());
    }
    Ok(state.node().await?.conn_manager.send_chat_to_all(&message).await)
}

#[tauri::command]
pub async fn send_control(
    peer_id: String,
    action: ControlAction,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let peer_id = canonical_peer(&peer_id)?;
    // The webview may only send user-facing call controls. PeerAnnounce,
    // CallAuth and PerPeerQualityBps are backend-only signaling.
    match &action {
        ControlAction::Mute { .. }
        | ControlAction::VideoOff { .. }
        | ControlAction::VideoQualityRequest { .. }
        | ControlAction::KeyframeRequest { .. } => {}
        ControlAction::SetDisplayName { name } => {
            if name.len() > MAX_DISPLAY_NAME_LEN {
                return Err("Display name too long".into());
            }
        }
        _ => return Err("Control action not allowed from frontend".into()),
    }
    state
        .node()
        .await?
        .conn_manager
        .send_control(&peer_id, &action)
        .await
        .map_err(err_string)
}

// ── Codecs ──────────────────────────────────────────────────────────

/// `bitrate_bps`/`fps` are the current call-size profile; omitted means the
/// default 1:1 profile.
#[tauri::command]
pub async fn init_codecs(
    width: u32,
    height: u32,
    bitrate_bps: Option<u32>,
    fps: Option<f32>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    validate_resolution(width, height)?;
    let (default_bps, default_fps, _, _) = crate::connection::ConnectionManager::quality_profile_for_peers(1);
    let (bitrate_bps, fps) =
        validate_rate(bitrate_bps.unwrap_or(default_bps), fps.unwrap_or(default_fps as f32))?;
    *state.audio_codec.encoder.lock().await = Some(AudioEncoder::new().map_err(err_string)?);
    *state.video_codec.encoder.lock().await =
        Some(VideoEncoder::new_with_config(width, height, bitrate_bps, fps).map_err(err_string)?);
    *state.video_codec.low_encoder.lock().await = None;
    tracing::info!("Codecs initialized: {width}x{height} @ {bitrate_bps}bps {fps}fps");
    Ok(())
}

fn validate_rate(bitrate_bps: u32, fps: f32) -> Result<(u32, f32), String> {
    if !(50_000..=4_000_000).contains(&bitrate_bps) {
        return Err(format!("Invalid bitrate {bitrate_bps}"));
    }
    if !(1.0..=60.0).contains(&fps) {
        return Err(format!("Invalid fps {fps}"));
    }
    Ok((bitrate_bps, fps))
}

#[tauri::command]
pub async fn destroy_codecs(state: State<'_, AppState>) -> Result<(), String> {
    *state.audio_codec.encoder.lock().await = None;
    state.audio_codec.decoders.lock().await.clear();
    *state.video_codec.encoder.lock().await = None;
    *state.video_codec.low_encoder.lock().await = None;
    tracing::info!("Codecs destroyed");
    Ok(())
}

/// Resolution change only: keeps the encoder's profile *and* its current
/// congestion-reduced rate.
#[tauri::command]
pub async fn reinit_video_encoder(width: u32, height: u32, state: State<'_, AppState>) -> Result<(), String> {
    validate_resolution(width, height)?;
    let mut guard = state.video_codec.encoder.lock().await;
    // No encoder means the codecs were destroyed (call ended): a late resize
    // must not resurrect one.
    let Some(previous) = guard.as_ref() else {
        tracing::debug!("Ignoring video encoder reinit: codecs are not initialized");
        return Ok(());
    };
    let rebuilt = VideoEncoder::rebuilt_from(
        previous,
        width,
        height,
        previous.base_bitrate_bps(),
        previous.base_fps(),
    )
    .map_err(err_string)?;
    *guard = Some(rebuilt);
    tracing::info!("Video encoder reinitialized: {width}x{height}");
    Ok(())
}

#[tauri::command]
pub async fn reinit_video_encoder_with_config(
    width: u32,
    height: u32,
    bitrate_bps: u32,
    fps: f32,
    state: State<'_, AppState>,
) -> Result<(), String> {
    validate_resolution(width, height)?;
    let (bitrate_bps, fps) = validate_rate(bitrate_bps, fps)?;
    let mut guard = state.video_codec.encoder.lock().await;
    let Some(previous) = guard.as_ref() else {
        tracing::debug!("Ignoring video encoder reinit: codecs are not initialized");
        return Ok(());
    };
    let rebuilt =
        VideoEncoder::rebuilt_from(previous, width, height, bitrate_bps, fps).map_err(err_string)?;
    *guard = Some(rebuilt);
    tracing::info!("Video encoder reinitialized: {width}x{height} @ {bitrate_bps}bps {fps}fps");
    Ok(())
}

/// Same shape as the `quality-profile-changed` event payload.
#[derive(serde::Serialize)]
pub struct QualityProfile {
    peer_count: usize,
    bitrate_bps: u32,
    fps: u32,
    max_width: u32,
    max_height: u32,
}

#[tauri::command]
pub async fn get_quality_profile(state: State<'_, AppState>) -> Result<QualityProfile, String> {
    let peer_count = match state.node_now().await {
        Some(node) => node.conn_manager.peer_count().await,
        None => 0,
    };
    let (bitrate_bps, fps, max_width, max_height) =
        crate::connection::ConnectionManager::quality_profile_for_peers(peer_count);
    Ok(QualityProfile {
        peer_count,
        bitrate_bps,
        fps,
        max_width,
        max_height,
    })
}

// ── Presence ────────────────────────────────────────────────────────

#[tauri::command]
pub async fn get_presence_snapshot(state: State<'_, AppState>) -> Result<HashMap<String, bool>, String> {
    match state.node_now().await {
        Some(node) => {
            let mut snapshot = node.presence.snapshot().await;
            for peer_id in node.conn_manager.connected_dm_peer_ids().await {
                snapshot.insert(peer_id, true);
            }
            Ok(snapshot)
        }
        None => Ok(HashMap::new()),
    }
}

// ── Contacts ────────────────────────────────────────────────────────

/// Imports a legacy `contacts.json` store into SQLite (once), canonicalizing
/// ids and dropping invalid/duplicate ones.
pub(crate) fn migrate_legacy_contacts(storage: &Storage, legacy: Vec<Contact>) -> usize {
    const MIGRATED_KEY: &str = "legacy_contacts_migrated";
    if storage.get_meta(MIGRATED_KEY).ok().flatten().is_some() {
        return 0;
    }
    let mut migrated = 0;
    let mut seen = std::collections::HashSet::new();
    for mut contact in legacy {
        let Some(id) = canonical_node_id(&contact.node_id) else {
            tracing::warn!("Skipping legacy contact with invalid id {:?}", contact.node_id);
            continue;
        };
        if !seen.insert(id.clone()) {
            continue;
        }
        contact.node_id = id;
        contact.display_name = contact.display_name.chars().take(MAX_DISPLAY_NAME_LEN).collect();
        match storage.upsert_contact(&contact) {
            Ok(()) => migrated += 1,
            Err(e) => tracing::warn!("Failed to migrate contact {}: {e}", contact.node_id),
        }
    }
    if let Err(e) = storage.set_meta(MIGRATED_KEY, "1") {
        tracing::warn!("Failed to record contact migration: {e}");
    }
    migrated
}

fn list_contacts(state: &AppState) -> Result<Vec<Contact>, String> {
    state.storage.list_contacts().map_err(err_string)
}

#[tauri::command]
pub async fn get_contacts(state: State<'_, AppState>) -> Result<Vec<Contact>, String> {
    list_contacts(&state)
}

async fn normalize_optional_relay(relay_url: Option<&str>) -> Result<Option<iroh::RelayUrl>, String> {
    match relay_url.map(str::trim).filter(|s| !s.is_empty()) {
        Some(url) => {
            let parsed = relay_config::validate_public_relay_url(url)
                .await
                .map_err(err_string)?;
            if relay_config::is_default_relay(&parsed) {
                Ok(None)
            } else {
                Ok(Some(parsed))
            }
        }
        None => Ok(None),
    }
}

#[tauri::command]
pub async fn add_contact(mut contact: Contact, state: State<'_, AppState>) -> Result<Vec<Contact>, String> {
    contact.node_id = canonical_peer(&contact.node_id)?;
    if contact.display_name.len() > MAX_DISPLAY_NAME_LEN {
        return Err("Display name too long".into());
    }
    // Adding someone as a contact trusts them.
    contact.blocked = false;
    // A relay from their address/QR is checked and normalized (default relay -> None);
    // `None` keeps whatever relay we already know for them.
    let relay = normalize_optional_relay(contact.relay_url.as_deref()).await?;
    contact.relay_url = relay.as_ref().map(relay_config::display_url);
    contact.relay_updated_at = relay.as_ref().map(|_| Storage::now_ms());
    state.storage.upsert_contact(&contact).map_err(err_string)?;
    if let Some(node) = state.node_now().await {
        if let (Some(url), Ok(key)) = (relay, contact.node_id.parse::<iroh::PublicKey>()) {
            node.presence.set_peer_relay(key, url);
        }
        if let Err(e) = node.presence.track_contact(&contact.node_id).await {
            tracing::warn!("presence track failed for {}: {e}", contact.node_id);
        }
    }
    list_contacts(&state)
}

#[tauri::command]
pub async fn set_contact_relay(
    node_id: String,
    relay_url: Option<String>,
    state: State<'_, AppState>,
) -> Result<Vec<Contact>, String> {
    let node_id = canonical_peer(&node_id)?;
    let validated = normalize_optional_relay(relay_url.as_deref()).await?;
    let stored = validated.as_ref().map(relay_config::display_url);
    state
        .storage
        .update_contact_relay(&node_id, stored.as_deref(), Storage::now_ms())
        .map_err(err_string)?;
    if let Some(node) = state.node_now().await {
        if let Ok(key) = node_id.parse::<iroh::PublicKey>() {
            node.presence
                .set_peer_relay(key, validated.unwrap_or_else(|| node::RELAY_URL_PARSED.clone()));
        }
    }
    list_contacts(&state)
}

#[tauri::command]
pub async fn rename_contact(
    node_id: String,
    display_name: String,
    state: State<'_, AppState>,
) -> Result<Vec<Contact>, String> {
    let node_id = canonical_peer(&node_id)?;
    if display_name.trim().is_empty() || display_name.len() > MAX_DISPLAY_NAME_LEN {
        return Err("Invalid display name".into());
    }
    if !state
        .storage
        .rename_contact(&node_id, display_name.trim())
        .map_err(err_string)?
    {
        return Err("Unknown contact".into());
    }
    list_contacts(&state)
}

#[tauri::command]
pub async fn set_contact_blocked(
    node_id: String,
    blocked: bool,
    state: State<'_, AppState>,
) -> Result<Vec<Contact>, String> {
    let node_id = canonical_peer(&node_id)?;
    state
        .storage
        .set_contact_blocked(&node_id, blocked)
        .map_err(err_string)?;
    if let Some(node) = state.node_now().await {
        if blocked {
            node.presence.untrack_contact(&node_id).await;
            node.conn_manager.drop_dm_peer(&node_id, b"blocked").await;
        } else if let Err(e) = node.presence.track_contact(&node_id).await {
            tracing::warn!("presence track failed for {node_id}: {e}");
        }
    }
    list_contacts(&state)
}

#[tauri::command]
pub async fn remove_contact(node_id: String, state: State<'_, AppState>) -> Result<Vec<Contact>, String> {
    let node_id = canonical_peer(&node_id)?;
    state.storage.remove_contact(&node_id).map_err(err_string)?;
    if let Some(node) = state.node_now().await {
        node.presence.untrack_contact(&node_id).await;
    }
    list_contacts(&state)
}

// ── DMs ─────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn connect_dm(node_id: String, state: State<'_, AppState>) -> Result<(), String> {
    let node_id = canonical_peer(&node_id)?;
    let node = state.node().await?;
    if node.conn_manager.peer_trust(&node_id) == crate::connection::PeerTrust::Blocked {
        return Err("Contact is blocked".into());
    }
    node.conn_manager.connect_dm(&node_id).await.map_err(err_string)
}

/// Legacy DM send. Texts go through the durable outbox (persisted first, and
/// queued for automatic retry if the peer is unreachable — the error is still
/// returned so the caller knows it didn't go out now). Call signals are sent
/// directly; backend-only variants (acks, file frames) are refused.
#[tauri::command]
pub async fn send_dm(peer_id: String, message: serde_json::Value, state: State<'_, AppState>) -> Result<(), String> {
    let peer_id = canonical_peer(&peer_id)?;
    let dm_msg: DmMessage = serde_json::from_value(message).map_err(err_string)?;
    let node = state.node().await?;
    let conn = &node.conn_manager;
    match &dm_msg {
        DmMessage::Text {
            content,
            id,
            reply_to_id,
            reply_preview,
            ..
        } => {
            if content.len() > MAX_CHAT_LEN {
                return Err("DM text too long".into());
            }
            let row = conn
                .persist_outgoing_text(
                    &peer_id,
                    content,
                    id.clone(),
                    reply_to_id.clone(),
                    reply_preview.clone(),
                )
                .map_err(err_string)?;
            conn.deliver_stored_text(&row).await.map_err(err_string)
        }
        DmMessage::CallInvite { ticket } => {
            if ticket.len() > MAX_TICKET_LEN {
                return Err("Ticket too large".into());
            }
            conn.send_dm(&peer_id, &dm_msg).await.map_err(err_string)
        }
        DmMessage::CallDecline | DmMessage::CallCancel | DmMessage::Heartbeat => {
            conn.send_dm(&peer_id, &dm_msg).await.map_err(err_string)
        }
        _ => Err("DM message type not allowed from frontend".into()),
    }
}

/// Persists a text DM and returns it immediately (status `sending`);
/// delivery happens in the background and reports via `dm-status-changed`.
#[tauri::command]
pub async fn send_dm_text(
    peer_id: String,
    content: String,
    reply_to_id: Option<String>,
    reply_preview: Option<String>,
    state: State<'_, AppState>,
) -> Result<StoredDmMessage, String> {
    let peer_id = canonical_peer(&peer_id)?;
    if content.is_empty() || content.len() > MAX_CHAT_LEN {
        return Err("Invalid message length".into());
    }
    let node = state.node().await?;
    let row = node
        .conn_manager
        .persist_outgoing_text(&peer_id, &content, None, reply_to_id, reply_preview)
        .map_err(err_string)?;
    spawn_delivery(node, row.clone());
    Ok(row)
}

fn spawn_delivery(node: NodeHandles, row: StoredDmMessage) {
    tokio::spawn(async move {
        if let Err(e) = node.conn_manager.deliver_stored_row(&row).await {
            tracing::info!("DM {} ({}) queued for {}: {e}", row.id, row.kind, row.peer_id);
        }
    });
}

#[tauri::command]
pub async fn retry_dm_message(id: String, state: State<'_, AppState>) -> Result<StoredDmMessage, String> {
    let row = state
        .storage
        .get_dm_message(&id)
        .map_err(err_string)?
        .ok_or("Unknown message")?;
    if row.direction != "out"
        || !matches!(row.kind.as_str(), "text" | "file" | "voice")
        || !matches!(row.status.as_str(), "queued" | "failed")
    {
        return Err("Only queued or failed outgoing messages can be retried".into());
    }
    spawn_delivery(state.node().await?, row.clone());
    Ok(row)
}

#[tauri::command]
pub async fn get_conversations(state: State<'_, AppState>) -> Result<Vec<ConversationSummary>, String> {
    state.storage.list_conversations().map_err(err_string)
}

#[tauri::command]
pub async fn get_dm_messages(
    peer_id: String,
    limit: Option<u32>,
    before_timestamp: Option<i64>,
    before_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<Vec<StoredDmMessage>, String> {
    let peer_id = canonical_peer(&peer_id)?;
    let limit = limit.unwrap_or(DEFAULT_DM_PAGE).clamp(1, MAX_DM_PAGE) as usize;
    state
        .storage
        .list_dm_messages(&peer_id, limit, before_timestamp, before_id.as_deref())
        .map_err(err_string)
}

#[tauri::command]
pub async fn delete_dm_message(
    peer_id: String,
    message_id: String,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    let peer_id = canonical_peer(&peer_id)?;
    let deleted = state
        .storage
        .delete_dm_message(&peer_id, &message_id)
        .map_err(err_string)?;
    let Some(row) = deleted else {
        return Ok(false);
    };
    gc_deleted_media_refs(
        &state,
        vec![(row.file_hash, row.local_path, row.kind)],
    )
    .await;
    Ok(true)
}

#[tauri::command]
pub async fn search_dm_messages(
    query: String,
    peer_id: Option<String>,
    limit: Option<u32>,
    state: State<'_, AppState>,
) -> Result<Vec<StoredDmMessage>, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return Ok(Vec::new());
    }
    let peer_id = match peer_id {
        Some(p) => Some(canonical_peer(&p)?),
        None => None,
    };
    let limit = limit.unwrap_or(50).clamp(1, 200) as usize;
    state
        .storage
        .search_dm_messages(trimmed, peer_id.as_deref(), limit)
        .map_err(err_string)
}

#[tauri::command]
pub async fn mark_dm_read(peer_id: String, state: State<'_, AppState>) -> Result<usize, String> {
    let peer_id = canonical_peer(&peer_id)?;
    state.storage.mark_conversation_read(&peer_id).map_err(err_string)
}

#[tauri::command]
pub async fn delete_conversation(peer_id: String, state: State<'_, AppState>) -> Result<usize, String> {
    let peer_id = canonical_peer(&peer_id)?;
    let media_refs = state
        .storage
        .list_peer_media_refs(&peer_id)
        .unwrap_or_default();
    let deleted = state
        .storage
        .delete_conversation(&peer_id)
        .map_err(err_string)?;
    gc_deleted_media_refs(&state, media_refs).await;
    Ok(deleted)
}

/// Best-effort GC for blobs and local voice note files after messages are deleted.
async fn gc_deleted_media_refs(
    state: &AppState,
    refs: Vec<(Option<String>, Option<String>, String)>,
) {
    let canonical_voice_dir = tokio::fs::canonicalize(state.app_data_dir.join("voice_notes"))
        .await
        .ok();
    let node = state.node_now().await;
    for (file_hash, local_path, kind) in refs {
        if let (Some(node), Some(hash_str)) = (&node, file_hash.as_deref()) {
            if !state.storage.is_blob_hash_referenced(hash_str).unwrap_or(true) {
                if let Ok(hash) = blobs::parse_hash(hash_str) {
                    node.blobs.remove_blob(hash).await;
                }
            }
        }
        if kind == "voice" {
            if let (Some(voice_dir), Some(path)) = (&canonical_voice_dir, local_path) {
                if let Ok(canonical_p) = tokio::fs::canonicalize(&path).await {
                    if canonical_p.starts_with(voice_dir) {
                        let _ = tokio::fs::remove_file(&canonical_p).await;
                    }
                }
            }
        }
    }
}

// ── Files (iroh-blobs) ──────────────────────────────────────────────

/// Persists an outgoing file offer and sends it over DM (or queues it in the
/// outbox if the peer is currently unreachable).
pub(crate) async fn offer_file(
    conn: &ConnectionManager,
    peer_id: &str,
    name: String,
    hash: iroh_blobs::Hash,
    size: u64,
    local_path: Option<String>,
) -> Result<StoredDmMessage, String> {
    let row = StoredDmMessage {
        id: uuid::Uuid::new_v4().to_string(),
        peer_id: peer_id.to_string(),
        direction: "out".into(),
        kind: "file".into(),
        content: String::new(),
        file_name: Some(name),
        file_size: Some(size),
        file_hash: Some(hash.to_hex()),
        local_path,
        status: "sending".into(),
        fail_reason: None,
        timestamp: Storage::now_ms(),
        is_read: true,
        is_request: false,
        reply_to_id: None,
        reply_preview: None,
        voice_duration_ms: None,
    };
    conn.storage().insert_dm_message(&row).map_err(err_string)?;
    // Best-effort immediate delivery; if peer is offline, `deliver_stored_file_offer`
    // transitions the row to `queued` so `flush_outbox` delivers it when online.
    let _ = conn.deliver_stored_file_offer(&row).await;
    Ok(conn
        .storage()
        .get_dm_message_for_peer(peer_id, &row.id)
        .ok()
        .flatten()
        .unwrap_or(row))
}

#[tauri::command]
pub async fn cancel_file_offer(
    peer_id: String,
    message_id: String,
    state: State<'_, AppState>,
) -> Result<StoredDmMessage, String> {
    let peer_id = canonical_peer(&peer_id)?;
    let mut row = state
        .storage
        .get_dm_message_for_peer(&peer_id, &message_id)
        .map_err(err_string)?
        .ok_or("Unknown file offer")?;
    if row.direction != "out" || row.kind != "file" {
        return Err("Not an outgoing file offer".into());
    }
    if !state
        .storage
        .transition_dm_status_for_peer(
            &peer_id,
            &message_id,
            &["queued", "sending", "offered", "failed"],
            "cancelled",
            Some("cancelled"),
        )
        .map_err(err_string)?
    {
        return Err(format!("File offer is already {}", row.status));
    }
    row.status = "cancelled".into();
    row.fail_reason = Some("cancelled".into());
    if let Some(node) = state.node_now().await {
        node.conn_manager
            .emit_dm_status(&peer_id, &message_id, "cancelled", Some("cancelled".into()));
    }
    Ok(row)
}

#[tauri::command]
pub async fn retry_file_offer(
    peer_id: String,
    message_id: String,
    state: State<'_, AppState>,
) -> Result<StoredDmMessage, String> {
    let peer_id = canonical_peer(&peer_id)?;
    let node = state.node().await?;
    let mut row = state
        .storage
        .get_dm_message_for_peer(&peer_id, &message_id)
        .map_err(err_string)?
        .ok_or("Unknown file offer")?;
    if row.direction != "out" || row.kind != "file" {
        return Err("Not an outgoing file offer".into());
    }
    if !state
        .storage
        .transition_dm_status_for_peer(
            &peer_id,
            &message_id,
            &["queued", "failed", "rejected", "cancelled"],
            "sending",
            None,
        )
        .map_err(err_string)?
    {
        return Err(format!("File offer is already {}", row.status));
    }
    row.status = "sending".into();
    row.fail_reason = None;
    node.conn_manager
        .emit_dm_status(&peer_id, &message_id, "sending", None);
    spawn_delivery(node, row.clone());
    Ok(row)
}

/// Opens the native file picker in Rust (the webview never supplies a path),
/// imports the chosen file into the blob store and offers it to `peer_id`.
#[tauri::command]
pub async fn pick_and_send_file(
    peer_id: String,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<StoredDmMessage>, String> {
    let peer_id = canonical_peer(&peer_id)?;
    let node = state.node().await?;
    let picked = tokio::task::spawn_blocking(move || app.dialog().file().blocking_pick_file())
        .await
        .map_err(err_string)?;
    let Some(picked) = picked else {
        return Ok(None); // user cancelled
    };
    let path: PathBuf = picked
        .into_path()
        .map_err(|_| "This file can't be read directly; use send_staged_file".to_string())?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(blobs::sanitize_file_name)
        .ok_or("Invalid file name")?;
    let (hash, size) = node.blobs.import_path(&path).await.map_err(err_string)?;
    offer_file(&node.conn_manager, &peer_id, name, hash, size, Some(path.to_string_lossy().to_string()))
        .await
        .map(Some)
}

async fn decode_bounded_base64(
    encoded: String,
    max_bytes: u64,
    too_large_msg: String,
    empty_or_invalid_size_msg: String,
) -> Result<Vec<u8>, String> {
    // base64 is 4/3 the size: reject before decoding anything huge.
    if encoded.len() as u64 > max_bytes / 3 * 4 + 4 {
        return Err(too_large_msg);
    }
    let bytes = tokio::task::spawn_blocking(move || B64.decode(encoded.as_bytes()))
        .await
        .map_err(err_string)?
        .map_err(|_| "Invalid base64".to_string())?;
    if bytes.is_empty() || bytes.len() as u64 > max_bytes {
        return Err(empty_or_invalid_size_msg);
    }
    Ok(bytes)
}

/// Android SAF / WebView fallback: the webview hands over the bytes (base64,
/// ≤ 50 MiB). Never a filesystem path.
#[tauri::command]
pub async fn send_staged_file(
    peer_id: String,
    name: String,
    bytes_base64: String,
    state: State<'_, AppState>,
) -> Result<StoredDmMessage, String> {
    let peer_id = canonical_peer(&peer_id)?;
    let size_err = format!("File too large (max {} bytes)", blobs::MAX_STAGED_FILE_SIZE);
    let bytes = decode_bounded_base64(
        bytes_base64,
        blobs::MAX_STAGED_FILE_SIZE,
        size_err.clone(),
        size_err,
    )
    .await?;
    let node = state.node().await?;
    let (hash, size) = node.blobs.import_bytes(bytes).await.map_err(err_string)?;
    offer_file(&node.conn_manager, &peer_id, blobs::sanitize_file_name(&name), hash, size, None).await
}

fn incoming_offer(storage: &Storage, peer_id: &str, file_id: &str) -> Result<StoredDmMessage, String> {
    let row = storage
        .get_dm_message_for_peer(peer_id, file_id)
        .map_err(err_string)?
        .ok_or("Unknown file")?;
    if row.direction != "in" || row.kind != "file" {
        return Err("Unknown file".into());
    }
    if row.file_hash.is_none() || row.file_name.is_none() {
        return Err("File offer is incomplete".into());
    }
    Ok(row)
}

fn downloads_dir(app: &tauri::AppHandle, app_data_dir: &std::path::Path) -> PathBuf {
    app.path()
        .download_dir()
        .unwrap_or_else(|_| app_data_dir.join("downloads"))
}

/// A validated, accepted offer ready to download.
pub(crate) struct AcceptedOffer {
    pub row: StoredDmMessage,
    pub peer_key: iroh::PublicKey,
    pub hash: iroh_blobs::Hash,
    pub total: u64,
    pub name: String,
}

/// Validates an incoming offer and moves it to `receiving`.
pub(crate) fn begin_file_accept(storage: &Storage, peer_id: &str, file_id: &str) -> Result<AcceptedOffer, String> {
    let mut row = incoming_offer(storage, peer_id, file_id)?;
    let hash = blobs::parse_hash(row.file_hash.as_deref().unwrap_or_default()).map_err(err_string)?;
    let peer_key: iroh::PublicKey = peer_id.parse().map_err(|_| "Invalid peer id".to_string())?;
    let total = row.file_size.unwrap_or(0).min(blobs::MAX_FILE_SIZE);
    if !storage
        .transition_dm_status_for_peer(peer_id, file_id, &["offered", "failed"], "receiving", None)
        .map_err(err_string)?
    {
        return Err(format!("File is already {}", row.status));
    }
    row.status = "receiving".into();
    let name = row.file_name.clone().unwrap_or_else(|| "download".into());
    Ok(AcceptedOffer {
        row,
        peer_key,
        hash,
        total,
        name,
    })
}

/// Fetches an accepted offer from its sender, saves it into the first
/// writable of `dirs` (collision-free), records it, emits progress/saved (or
/// failed) events and acks the sender. Returns the saved path.
pub(crate) async fn download_offered_file(
    conn: &ConnectionManager,
    blobs: &blobs::BlobsService,
    endpoint: &iroh::Endpoint,
    offer: AcceptedOffer,
    dirs: &[PathBuf],
) -> Result<PathBuf, String> {
    let storage = conn.storage();
    let bus = conn.event_bus();
    let peer_id = offer.row.peer_id.clone();
    let file_id = offer.row.id.clone();
    let total = offer.total;
    let fail = |reason: String| {
        conn.fail_incoming_transfer(&peer_id, &file_id, reason.clone());
        reason
    };
    let relay = crate::relay_config::resolve_peer_relay(storage, &peer_id);
    let mut last_bytes = 0u64;
    let mut last_at = Instant::now();
    bus.send(Event::DmFileProgress {
        peer_id: peer_id.clone(),
        file_id: file_id.clone(),
        received: 0,
        total,
    });
    let fetched = blobs
        .fetch_from_peer(endpoint, offer.peer_key, relay, offer.hash, total, |received| {
            if received.saturating_sub(last_bytes) >= FILE_PROGRESS_MIN_BYTES
                || last_at.elapsed() >= FILE_PROGRESS_MIN_INTERVAL
                || received >= total
            {
                last_bytes = received;
                last_at = Instant::now();
                bus.send(Event::DmFileProgress {
                    peer_id: peer_id.clone(),
                    file_id: file_id.clone(),
                    received,
                    total,
                });
            }
        })
        .await;
    if let Err(e) = fetched {
        return Err(fail(e.to_string()));
    }
    let mut saved = Err("no download directory".to_string());
    for dir in dirs {
        match blobs.export_unique(offer.hash, dir, &offer.name).await {
            Ok(path) => {
                saved = Ok(path);
                break;
            }
            Err(e) => {
                tracing::warn!("saving to {} failed: {e}", dir.display());
                saved = Err(e.to_string());
            }
        }
    }
    let path = match saved {
        Ok(path) => path,
        Err(e) => return Err(fail(format!("could not save file: {e}"))),
    };
    // Best-effort GC: the received file is now exported to disk, so untag the
    // blob copy in the store.
    blobs.remove_blob(offer.hash).await;
    let local_path = path.to_string_lossy().to_string();
    if !matches!(
        storage.update_dm_file_saved_for_peer(&peer_id, &file_id, &local_path),
        Ok(true)
    ) {
        let _ = tokio::fs::remove_file(&path).await;
        return Err("transfer cancelled".to_string());
    }
    bus.send(Event::DmFileSaved {
        peer_id: peer_id.clone(),
        file_id: file_id.clone(),
        local_path,
    });
    if let Err(e) = conn
        .send_dm(&peer_id, &DmMessage::FileAck { id: file_id.clone() })
        .await
    {
        tracing::debug!("FileAck for {file_id} to {peer_id} not delivered: {e}");
    }
    Ok(path)
}

struct ActiveDownloadGuard {
    downloads: std::sync::Arc<std::sync::Mutex<HashMap<(String, String), tokio::task::AbortHandle>>>,
    key: (String, String),
}

impl Drop for ActiveDownloadGuard {
    fn drop(&mut self) {
        self.downloads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

/// Accepts an offered file: fetches it from the sender over iroh-blobs in the
/// background (`dm-file-progress`), saves it to Downloads (`dm-file-saved`)
/// and acks the sender (`FileAck`). Returns the row, now `receiving`.
#[tauri::command]
pub async fn accept_file_offer(
    peer_id: String,
    file_id: String,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<StoredDmMessage, String> {
    let peer_id = canonical_peer(&peer_id)?;
    let node = state.node().await?;
    let offer = begin_file_accept(&state.storage, &peer_id, &file_id)?;
    let row = offer.row.clone();
    let dirs = vec![
        downloads_dir(&app, &state.app_data_dir),
        state.app_data_dir.join("downloads"),
    ];
    let downloads = state.active_downloads.clone();
    let key = (peer_id, file_id);
    {
        let mut map = downloads.lock().unwrap_or_else(|e| e.into_inner());
        let task_downloads = downloads.clone();
        let guard_key = key.clone();
        let handle = tokio::spawn(async move {
            let _guard = ActiveDownloadGuard {
                downloads: task_downloads,
                key: guard_key.clone(),
            };
            if let Err(e) =
                download_offered_file(&node.conn_manager, &node.blobs, &node.endpoint, offer, &dirs).await
            {
                tracing::warn!("file download {} failed: {e}", guard_key.1);
            }
        });
        if let Some(prev) = map.insert(key, handle.abort_handle()) {
            prev.abort();
        }
    }
    Ok(row)
}

#[tauri::command]
pub async fn cancel_file_download(
    peer_id: Option<String>,
    message_id: String,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    let peer_id = match peer_id {
        Some(raw) => Some(canonical_peer(&raw)?),
        None => None,
    };
    let (aborted, target_peers) = {
        let mut map = state
            .active_downloads
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(ref pid) = peer_id {
            if let Some(handle) = map.remove(&(pid.clone(), message_id.clone())) {
                handle.abort();
                (true, vec![pid.clone()])
            } else {
                (false, vec![pid.clone()])
            }
        } else {
            let matching_keys: Vec<(String, String)> = map
                .keys()
                .filter(|(_, id)| id == &message_id)
                .cloned()
                .collect();
            let mut peers = Vec::with_capacity(matching_keys.len());
            for key in matching_keys {
                if let Some(handle) = map.remove(&key) {
                    handle.abort();
                    peers.push(key.0);
                }
            }
            (!peers.is_empty(), peers)
        }
    };

    let mut transitioned = false;
    let peers_to_update = if !target_peers.is_empty() {
        target_peers
    } else if let Ok(Some(row)) = state.storage.get_dm_message(&message_id) {
        vec![row.peer_id]
    } else {
        Vec::new()
    };

    let node = state.node_now().await;
    for pid in peers_to_update {
        if matches!(
            state.storage.transition_dm_status_for_peer(
                &pid,
                &message_id,
                &["receiving"],
                "failed",
                Some("cancelled"),
            ),
            Ok(true)
        ) {
            transitioned = true;
            if let Some(ref node) = node {
                node.conn_manager.event_bus().send(Event::DmFileTransferFailed {
                    peer_id: pid,
                    file_id: message_id.clone(),
                    reason: Some("cancelled".to_string()),
                });
            }
        }
    }
    Ok(transitioned || aborted)
}

#[tauri::command]
pub async fn reject_file_offer(
    peer_id: String,
    file_id: String,
    reason: Option<String>,
    state: State<'_, AppState>,
) -> Result<StoredDmMessage, String> {
    let peer_id = canonical_peer(&peer_id)?;
    let mut row = incoming_offer(&state.storage, &peer_id, &file_id)?;
    let reason: String = reason
        .unwrap_or_else(|| "declined".to_string())
        .chars()
        .take(200)
        .collect();
    if !state
        .storage
        .transition_dm_status_for_peer(
            &peer_id,
            &file_id,
            &["offered", "failed"],
            "rejected",
            Some(&reason),
        )
        .map_err(err_string)?
    {
        return Err(format!("File is already {}", row.status));
    }
    row.status = "rejected".into();
    row.fail_reason = Some(reason.clone());
    if let Some(node) = state.node_now().await {
        let reject = DmMessage::FileReject {
            id: file_id.clone(),
            reason,
        };
        if let Err(e) = node.conn_manager.send_dm(&peer_id, &reject).await {
            tracing::debug!("FileReject for {file_id} not delivered: {e}");
        }
    }
    Ok(row)
}

// ── Voice Notes ─────────────────────────────────────────────────────

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceNoteData {
    pub data_base64: String,
    pub mime: String,
}

#[tauri::command]
pub async fn send_voice_note(
    peer_id: String,
    audio_base64: String,
    mime: String,
    duration_ms: u64,
    state: State<'_, AppState>,
) -> Result<StoredDmMessage, String> {
    let peer_id = canonical_peer(&peer_id)?;
    let clean_mime: String = mime.trim().chars().take(64).collect();
    if !clean_mime.starts_with("audio/") {
        return Err("Invalid audio MIME type".into());
    }
    let bytes = decode_bounded_base64(
        audio_base64,
        blobs::MAX_VOICE_NOTE_SIZE,
        format!(
            "Voice note too large (max {} bytes)",
            blobs::MAX_VOICE_NOTE_SIZE
        ),
        "Invalid voice note size".into(),
    )
    .await?;
    let node = state.node().await?;
    let id = uuid::Uuid::new_v4().to_string();
    let voice_dir = state.app_data_dir.join("voice_notes");
    tokio::fs::create_dir_all(&voice_dir)
        .await
        .map_err(err_string)?;
    let ext = crate::connection::voice_extension_for_mime(&clean_mime);
    let local_file = voice_dir.join(format!("{id}.{ext}"));
    tokio::fs::write(&local_file, &bytes)
        .await
        .map_err(err_string)?;
    let (hash, size) = node.blobs.import_bytes(bytes).await.map_err(err_string)?;
    let row = StoredDmMessage {
        id,
        peer_id: peer_id.clone(),
        direction: "out".into(),
        kind: "voice".into(),
        content: String::new(),
        file_name: Some(clean_mime),
        file_size: Some(size),
        file_hash: Some(hash.to_hex()),
        local_path: Some(local_file.to_string_lossy().to_string()),
        status: "sending".into(),
        fail_reason: None,
        timestamp: Storage::now_ms(),
        is_read: true,
        is_request: false,
        reply_to_id: None,
        reply_preview: None,
        voice_duration_ms: Some(duration_ms),
    };
    state.storage.insert_dm_message(&row).map_err(err_string)?;
    spawn_delivery(node, row.clone());
    Ok(row)
}

#[tauri::command]
pub async fn read_voice_note(
    path_or_id: String,
    state: State<'_, AppState>,
) -> Result<VoiceNoteData, String> {
    let voice_dir = state.app_data_dir.join("voice_notes");
    let (candidate_path, mime) = if let Ok(Some(row)) = state.storage.get_dm_message(&path_or_id) {
        if row.kind != "voice" {
            return Err("Not a voice note".into());
        }
        let path = row
            .local_path
            .ok_or_else(|| "Voice note not downloaded yet".to_string())?;
        let mime = row
            .file_name
            .unwrap_or_else(|| "audio/webm".to_string());
        (PathBuf::from(path), mime)
    } else {
        let p = PathBuf::from(&path_or_id);
        let mime = crate::connection::voice_mime_for_extension(&p).to_string();
        (p, mime)
    };
    let canonical_dir = tokio::fs::canonicalize(&voice_dir)
        .await
        .map_err(|_| "Voice notes directory unavailable".to_string())?;
    let canonical_file = tokio::fs::canonicalize(&candidate_path)
        .await
        .map_err(|_| "Voice note file not found".to_string())?;
    if !canonical_file.starts_with(&canonical_dir) {
        return Err("Access denied".into());
    }
    let bytes = tokio::fs::read(&canonical_file).await.map_err(err_string)?;
    if bytes.len() as u64 > blobs::MAX_VOICE_NOTE_SIZE {
        return Err("Voice note too large".into());
    }
    Ok(VoiceNoteData {
        data_base64: B64.encode(bytes),
        mime,
    })
}

// ── Call History ────────────────────────────────────────────────────

#[tauri::command]
pub async fn list_call_history(
    peer_id: Option<String>,
    limit: Option<u32>,
    state: State<'_, AppState>,
) -> Result<Vec<CallHistoryEntry>, String> {
    let peer_id = match peer_id {
        Some(p) => Some(canonical_peer(&p)?),
        None => None,
    };
    let limit = limit.unwrap_or(100).clamp(1, 500) as usize;
    state
        .storage
        .list_call_history(peer_id.as_deref(), limit)
        .map_err(err_string)
}

#[tauri::command]
pub async fn record_call_event(
    peer_id: String,
    direction: String,
    status: String,
    video: Option<bool>,
    duration_secs: Option<u64>,
    timestamp: Option<u64>,
    state: State<'_, AppState>,
) -> Result<CallHistoryEntry, String> {
    let peer_id = canonical_peer(&peer_id)?;
    if !matches!(direction.as_str(), "in" | "out") {
        return Err("Invalid call direction".into());
    }
    if !matches!(status.as_str(), "answered" | "missed" | "declined" | "cancelled") {
        return Err("Invalid call status".into());
    }
    let entry = CallHistoryEntry {
        id: uuid::Uuid::new_v4().to_string(),
        peer_id,
        direction,
        status,
        video: video.unwrap_or(false),
        duration_secs: duration_secs.unwrap_or(0),
        timestamp: timestamp.unwrap_or_else(Storage::now_ms),
    };
    state
        .storage
        .insert_call_history(&entry)
        .map_err(err_string)?;
    Ok(entry)
}

// ── Group DMs ───────────────────────────────────────────────────────

fn spawn_group_fanout(
    conn: std::sync::Arc<ConnectionManager>,
    recipients: Vec<String>,
    frame: DmMessage,
    label: &'static str,
) {
    tokio::spawn(async move {
        let sends = recipients.into_iter().map(|peer_id| {
            let conn = conn.clone();
            let frame = frame.clone();
            async move {
                if let Err(e) = conn.send_dm(&peer_id, &frame).await {
                    tracing::info!("{label} to {peer_id} failed: {e}");
                }
            }
        });
        futures_util::future::join_all(sends).await;
    });
}

#[tauri::command]
pub async fn create_group_room(
    name: String,
    member_peer_ids: Vec<String>,
    state: State<'_, AppState>,
) -> Result<GroupRoomSummary, String> {
    let clean_name: String = name.trim().chars().take(MAX_DISPLAY_NAME_LEN).collect();
    if clean_name.is_empty() {
        return Err("Group name cannot be empty".into());
    }
    let node = state.node().await?;
    let local_id = node.endpoint.id().to_string();
    let mut members = Vec::with_capacity(member_peer_ids.len() + 1);
    for raw in member_peer_ids {
        let canon = canonical_peer(&raw)?;
        if canon != local_id && !members.contains(&canon) {
            members.push(canon);
        }
    }
    if members.is_empty() {
        return Err("Group requires at least one other member".into());
    }
    let room_id = uuid::Uuid::new_v4().to_string();
    let now = Storage::now_ms();
    state
        .storage
        .upsert_group_room(&room_id, &clean_name, &local_id, now, now)
        .map_err(err_string)?;
    let mut all_member_ids = vec![local_id.clone()];
    all_member_ids.extend(members.iter().cloned());
    for m in &all_member_ids {
        let display_name = state
            .storage
            .get_contact(m)
            .ok()
            .flatten()
            .map(|c| c.display_name);
        state
            .storage
            .add_group_member(&room_id, m, display_name.as_deref(), now)
            .map_err(err_string)?;
    }
    let summary = state
        .storage
        .get_group_room(&room_id)
        .map_err(err_string)?
        .ok_or("Failed to load created group room")?;
    node.conn_manager.event_bus().send(Event::GroupRoomUpdated {
        room: summary.clone(),
    });
    let invite = DmMessage::GroupInvite {
        room_id,
        room_name: clean_name,
        members: all_member_ids,
        timestamp: now as i64,
    };
    spawn_group_fanout(node.conn_manager.clone(), members, invite, "GroupInvite");
    Ok(summary)
}

#[tauri::command]
pub async fn list_group_rooms(state: State<'_, AppState>) -> Result<Vec<GroupRoomSummary>, String> {
    state.storage.list_group_rooms().map_err(err_string)
}

#[tauri::command]
pub async fn list_group_messages(
    room_id: String,
    limit: Option<u32>,
    before_timestamp: Option<i64>,
    state: State<'_, AppState>,
) -> Result<Vec<GroupMessage>, String> {
    if !blobs::is_valid_transfer_id(&room_id) {
        return Err("Invalid room id".into());
    }
    let limit = limit.unwrap_or(DEFAULT_DM_PAGE).clamp(1, MAX_DM_PAGE) as usize;
    state
        .storage
        .list_group_messages(&room_id, limit, before_timestamp)
        .map_err(err_string)
}

#[tauri::command]
pub async fn send_group_message(
    room_id: String,
    content: String,
    reply_to_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<GroupMessage, String> {
    if !blobs::is_valid_transfer_id(&room_id) {
        return Err("Invalid room id".into());
    }
    if content.is_empty() || content.len() > MAX_CHAT_LEN {
        return Err("Invalid message length".into());
    }
    let room = state
        .storage
        .get_group_room(&room_id)
        .map_err(err_string)?
        .ok_or("Unknown group room")?;
    let node = state.node().await?;
    let local_id = node.endpoint.id().to_string();
    let now = Storage::now_ms();
    let clean_reply = reply_to_id.filter(|r| blobs::is_valid_transfer_id(r));
    let msg = GroupMessage {
        id: uuid::Uuid::new_v4().to_string(),
        room_id: room_id.clone(),
        sender_id: local_id.clone(),
        sender_name: None,
        content: content.clone(),
        reply_to_id: clean_reply.clone(),
        timestamp: now,
    };
    state
        .storage
        .insert_group_message(&msg)
        .map_err(err_string)?;
    let frame = DmMessage::GroupText {
        id: msg.id.clone(),
        room_id,
        content,
        reply_to_id: clean_reply,
        timestamp: now as i64,
    };
    let recipients: Vec<String> = room
        .members
        .into_iter()
        .map(|m| m.peer_id)
        .filter(|p| p != &local_id)
        .collect();
    spawn_group_fanout(node.conn_manager.clone(), recipients, frame, "GroupText");
    Ok(msg)
}

#[tauri::command]
pub async fn add_group_member(
    room_id: String,
    peer_id: String,
    state: State<'_, AppState>,
) -> Result<GroupRoomSummary, String> {
    if !blobs::is_valid_transfer_id(&room_id) {
        return Err("Invalid room id".into());
    }
    let peer_id = canonical_peer(&peer_id)?;
    let room = state
        .storage
        .get_group_room(&room_id)
        .map_err(err_string)?
        .ok_or("Unknown group room")?;
    let node = state.node().await?;
    let local_id = node.endpoint.id().to_string();
    let now = Storage::now_ms();
    let display_name = state
        .storage
        .get_contact(&peer_id)
        .ok()
        .flatten()
        .map(|c| c.display_name);
    state
        .storage
        .add_group_member(&room_id, &peer_id, display_name.as_deref(), now)
        .map_err(err_string)?;
    let updated = state
        .storage
        .get_group_room(&room_id)
        .map_err(err_string)?
        .ok_or("Unknown group room")?;
    node.conn_manager.event_bus().send(Event::GroupRoomUpdated {
        room: updated.clone(),
    });
    let all_members: Vec<String> = updated.members.iter().map(|m| m.peer_id.clone()).collect();
    let invite = DmMessage::GroupInvite {
        room_id,
        room_name: room.name,
        members: all_members.clone(),
        timestamp: now as i64,
    };
    let recipients: Vec<String> = all_members
        .into_iter()
        .filter(|p| p != &local_id)
        .collect();
    spawn_group_fanout(
        node.conn_manager.clone(),
        recipients,
        invite,
        "GroupInvite update",
    );
    Ok(updated)
}

#[tauri::command]
pub async fn leave_group_room(
    room_id: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    if !blobs::is_valid_transfer_id(&room_id) {
        return Err("Invalid room id".into());
    }
    let members = state
        .storage
        .list_group_members(&room_id)
        .map_err(err_string)?;
    state
        .storage
        .delete_group_room(&room_id)
        .map_err(err_string)?;
    if let Some(node) = state.node_now().await {
        let local_id = node.endpoint.id().to_string();
        let leave = DmMessage::GroupLeave {
            room_id,
            timestamp: Storage::now_ms() as i64,
        };
        let recipients: Vec<String> = members
            .into_iter()
            .map(|m| m.peer_id)
            .filter(|p| p != &local_id)
            .collect();
        spawn_group_fanout(node.conn_manager.clone(), recipients, leave, "GroupLeave");
    }
    Ok(())
}

// ── Settings ────────────────────────────────────────────────────────

pub const RUN_IN_BACKGROUND: &str = "runInBackground";
pub const LAUNCH_AT_LOGIN: &str = "launchAtLogin";
pub const NOTIFICATIONS_ENABLED: &str = "notificationsEnabled";
pub const SOUND_EFFECTS_ENABLED: &str = "soundEffectsEnabled";
pub const THEME: &str = "theme";

/// Boolean settings and their defaults when never set.
const BOOL_SETTINGS: &[(&str, bool)] = &[
    (RUN_IN_BACKGROUND, cfg!(desktop)),
    (LAUNCH_AT_LOGIN, false),
    (NOTIFICATIONS_ENABLED, true),
    (SOUND_EFFECTS_ENABLED, true),
];

/// A boolean setting from the stored `app_settings` object, or its default.
pub fn bool_setting(settings: &serde_json::Value, key: &str) -> bool {
    settings.get(key).and_then(serde_json::Value::as_bool).unwrap_or_else(|| {
        BOOL_SETTINGS
            .iter()
            .find(|&&(k, _)| k == key)
            .is_some_and(|&(_, default)| default)
    })
}

/// The persisted `app_settings` object (`Null` if unreadable).
pub fn stored_settings(app: &tauri::AppHandle) -> serde_json::Value {
    app.store("settings.json")
        .ok()
        .and_then(|store| store.get("app_settings"))
        .unwrap_or_default()
}

#[tauri::command]
pub async fn get_settings(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let store = app.store("settings.json").map_err(err_string)?;
    let mut settings = store.get("app_settings").unwrap_or(serde_json::json!({}));
    if let serde_json::Value::Object(ref mut obj) = settings {
        for &(key, default) in BOOL_SETTINGS {
            if !obj.get(key).is_some_and(serde_json::Value::is_boolean) {
                obj.insert(key.to_string(), default.into());
            }
        }
        if !obj
            .get(THEME)
            .and_then(serde_json::Value::as_str)
            .is_some_and(|t| matches!(t, "system" | "light" | "dark"))
        {
            obj.insert(THEME.to_string(), serde_json::Value::String("system".into()));
        }
        #[cfg(desktop)]
        {
            use tauri_plugin_autostart::ManagerExt;
            match app.autolaunch().is_enabled() {
                Ok(enabled) => {
                    obj.insert(LAUNCH_AT_LOGIN.to_string(), enabled.into());
                }
                Err(e) => tracing::debug!("autostart state unavailable: {e}"),
            }
        }
        obj.insert("persistentIdentity".to_string(), serde_json::Value::Bool(true));
        let identity_status = state.identity_state.read().await.legacy_status.clone();
        obj.insert(
            "identityStatus".to_string(),
            serde_json::to_value(identity_status).map_err(err_string)?,
        );
    }
    Ok(settings)
}

/// Settings keys the webview is allowed to persist. Everything else is either
/// backend-owned (identityStatus, persistentIdentity) or unknown.
const ALLOWED_SETTINGS_KEYS: &[&str] = &[
    "preferredMic",
    "preferredCamera",
    "preferredSpeaker",
    "videoQuality",
    "dataSaver",
    RUN_IN_BACKGROUND,
    LAUNCH_AT_LOGIN,
    NOTIFICATIONS_ENABLED,
    SOUND_EFFECTS_ENABLED,
    THEME,
];
const MAX_SETTINGS_VALUE_LEN: usize = 1024;

#[tauri::command]
pub async fn update_settings(
    settings: serde_json::Value,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let store = app.store("settings.json").map_err(err_string)?;
    let mut current = store.get("app_settings").unwrap_or(serde_json::json!({}));
    if let (serde_json::Value::Object(ref mut current_obj), serde_json::Value::Object(ref patch)) =
        (&mut current, &settings)
    {
        for (k, v) in patch {
            if !ALLOWED_SETTINGS_KEYS.contains(&k.as_str()) {
                tracing::warn!("update_settings: ignoring unknown key {k}");
                continue;
            }
            let is_bool_key = BOOL_SETTINGS.iter().any(|&(key, _)| key == k);
            let scalar = v.is_null() || v.is_boolean() || v.is_number() || v.is_string();
            if !scalar
                || (is_bool_key && !v.is_boolean())
                || (k == THEME && !v.as_str().is_some_and(|t| matches!(t, "system" | "light" | "dark")))
                || v.as_str().is_some_and(|s| s.len() > MAX_SETTINGS_VALUE_LEN)
            {
                return Err(format!("Invalid value for settings key {k}"));
            }
            current_obj.insert(k.clone(), v.clone());
        }
    }
    #[cfg(desktop)]
    if let Some(enable) = settings.get(LAUNCH_AT_LOGIN).and_then(serde_json::Value::as_bool) {
        use tauri_plugin_autostart::ManagerExt;
        let autolaunch = app.autolaunch();
        let result = if enable { autolaunch.enable() } else { autolaunch.disable() };
        if let Err(e) = result {
            tracing::warn!("launch at login {enable} failed: {e}");
            return Err(format!("Launch at login failed: {e}"));
        }
    }
    state
        .run_in_background
        .store(bool_setting(&current, RUN_IN_BACKGROUND), std::sync::atomic::Ordering::Release);
    state.notifications_enabled.store(
        bool_setting(&current, NOTIFICATIONS_ENABLED),
        std::sync::atomic::Ordering::Release,
    );
    store.set("app_settings", current);
    store.save().map_err(err_string)?;
    Ok(())
}

#[tauri::command]
pub async fn get_pinned_name(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let store = app.store("settings.json").map_err(err_string)?;
    let pinned = store
        .get("name_pinned")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !pinned {
        return Ok(None);
    }
    Ok(store
        .get("display_name")
        .and_then(|v| v.as_str().map(String::from)))
}

#[tauri::command]
pub async fn set_pinned_name(app: tauri::AppHandle, name: Option<String>, pinned: bool) -> Result<(), String> {
    if name.as_deref().is_some_and(|n| n.len() > MAX_DISPLAY_NAME_LEN) {
        return Err("Display name too long".into());
    }
    let store = app.store("settings.json").map_err(err_string)?;
    store.set("name_pinned", serde_json::json!(pinned));
    if let Some(n) = name {
        store.set("display_name", serde_json::json!(n));
    }
    store.save().map_err(err_string)
}

#[tauri::command]
pub async fn get_peer_connection_path(
    peer_id: String,
    state: State<'_, AppState>,
) -> Result<crate::connection::PeerConnectionPath, String> {
    let peer_id = canonical_peer(&peer_id)?;
    match state.node_now().await {
        Some(node) => Ok(node.conn_manager.peer_connection_path(&peer_id).await),
        None => Ok(crate::connection::PeerConnectionPath {
            peer_id,
            transport: "none".to_string(),
            rtt_ms: None,
            scope: None,
        }),
    }
}

#[tauri::command]
pub async fn get_call_connection_paths(
    state: State<'_, AppState>,
) -> Result<Vec<crate::connection::PeerConnectionPath>, String> {
    match state.node_now().await {
        Some(node) => Ok(node.conn_manager.call_peer_connection_paths().await),
        None => Ok(Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::ContactSource;

    fn contact(node_id: &str, name: &str) -> Contact {
        Contact {
            node_id: node_id.to_string(),
            display_name: name.to_string(),
            added_at: 0,
            last_seen: 0,
            source: ContactSource::Manual,
            blocked: false,
            relay_url: None,
            relay_updated_at: None,
        }
    }

    #[test]
    fn canonical_peer_normalizes_and_rejects_garbage() {
        let hex = SecretKey::generate().public().to_string();
        assert_eq!(canonical_peer(&hex.to_uppercase()).unwrap(), hex);
        assert_eq!(canonical_peer(&format!("  {hex} ")).unwrap(), hex);
        assert!(canonical_peer("garbage").is_err());
        assert!(canonical_peer(&"a".repeat(300)).is_err());
    }

    #[test]
    fn legacy_contacts_migrate_once_canonicalized_and_deduped() {
        let storage = Storage::open_in_memory().unwrap();
        let hex = SecretKey::generate().public().to_string();
        let legacy = vec![
            contact(&hex.to_uppercase(), "first"),
            contact(&hex, "duplicate"),
            contact("garbage", "invalid"),
        ];
        assert_eq!(migrate_legacy_contacts(&storage, legacy.clone()), 1);
        let stored = storage.list_contacts().unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].node_id, hex);
        assert_eq!(stored[0].display_name, "first");
        // Second boot: no re-import.
        assert_eq!(migrate_legacy_contacts(&storage, legacy), 0);
    }

    #[test]
    fn bool_settings_fall_back_to_defaults() {
        let empty = serde_json::json!({});
        assert_eq!(bool_setting(&empty, RUN_IN_BACKGROUND), cfg!(desktop));
        assert!(!bool_setting(&empty, LAUNCH_AT_LOGIN));
        assert!(bool_setting(&empty, NOTIFICATIONS_ENABLED));
        assert!(bool_setting(&serde_json::Value::Null, NOTIFICATIONS_ENABLED));
        let set = serde_json::json!({ "notificationsEnabled": false, "runInBackground": "yes" });
        assert!(!bool_setting(&set, NOTIFICATIONS_ENABLED));
        assert_eq!(bool_setting(&set, RUN_IN_BACKGROUND), cfg!(desktop));
    }
}
