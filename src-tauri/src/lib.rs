mod audio_mixer;
mod blobs;
mod call_auth;
mod codec;
mod commands;
mod connection;
mod events;
mod identity;
mod logfile;
mod media_pipeline;
mod media_stats;
mod media_ws;
mod messages;
mod node;
#[cfg(desktop)]
mod notifications;
mod presence;
mod protocol;
mod quality;
mod relay;
mod relay_config;
mod runtime;
mod state;
mod storage;
#[cfg(desktop)]
mod tray;
mod video_transport;

#[cfg(test)]
mod demo_seed;
#[cfg(test)]
mod media_bot;
#[cfg(test)]
mod scenarios;
#[cfg(test)]
mod test_support;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use codec::{AudioCodecState, VideoCodecState};
use messages::{AudioPacket, Contact, Event, VideoPacket};
use runtime::{NodeRuntime, RuntimeDeps};
use state::{AppState, IdentityRuntimeState};
use tauri::{Emitter, Manager};
use tauri_plugin_store::StoreExt;
use tokio::sync::{broadcast, mpsc, RwLock};

/// Tauri event name for each backend event forwarded to the frontend.
fn ui_event_name(event: &Event) -> &'static str {
    match event {
        Event::PeerConnected { .. } => "peer-connected",
        Event::PeerDisconnected { .. } => "peer-disconnected",
        Event::ChatReceived { .. } => "chat-received",
        Event::ControlReceived { .. } => "control-received",
        Event::PeerConnectionStatusChanged { .. } => "peer-connection-status-changed",
        Event::QualityProfileChanged { .. } => "quality-profile-changed",
        Event::RelayStatusChanged { .. } => "relay-status-changed",
        Event::TicketRefreshed { .. } => "ticket-refreshed",
        Event::DmReceived { .. } => "dm-received",
        Event::DmConnected { .. } => "dm-connected",
        Event::DmDisconnected { .. } => "dm-disconnected",
        Event::CallInviteReceived { .. } => "call-invite-received",
        Event::CallDeclineReceived { .. } => "call-decline-received",
        Event::CallCancelReceived { .. } => "call-cancel-received",
        Event::DmAckReceived { .. } => "dm-ack-received",
        Event::DmFileSaved { .. } => "dm-file-saved",
        Event::DmFileTransferFailed { .. } => "dm-file-transfer-failed",
        Event::DmFileProgress { .. } => "dm-file-progress",
        Event::DmFileOffered { .. } => "dm-file-offered",
        Event::DmFileCompleted { .. } => "dm-file-completed",
        Event::DmStatusChanged { .. } => "dm-status-changed",
        Event::PresenceChanged { .. } => "presence-changed",
        Event::ContactRelayUpdated { .. } => "contact-relay-updated",
        Event::SendQualityChanged { .. } => "send-quality-changed",
        Event::GroupRoomUpdated { .. } => "group-room-updated",
        Event::GroupMessageReceived { .. } => "group-message-received",
    }
}

/// Reads a legacy `contacts.json` (pre-SQLite) if present.
fn load_legacy_contacts(app: &tauri::AppHandle) -> Vec<Contact> {
    match app.store("contacts.json") {
        Ok(store) => store
            .get("contacts")
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default(),
        Err(e) => {
            tracing::warn!("legacy contacts store unavailable: {e}");
            Vec::new()
        }
    }
}

#[cfg(desktop)]
fn show_startup_error(app: &tauri::AppHandle, title: &str, message: String) {
    use tauri_plugin_dialog::DialogExt;
    app.dialog()
        .message(message)
        .title(title)
        .kind(tauri_plugin_dialog::MessageDialogKind::Error)
        .blocking_show();
}

#[cfg(not(desktop))]
fn show_startup_error(_app: &tauri::AppHandle, title: &str, message: String) {
    tracing::error!("{title}: {message}");
}

fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle().clone();
    let app_data_dir = app
        .path()
        .app_data_dir()
        .unwrap_or_else(|_| PathBuf::from("."));
    let log_dir = app.path().app_log_dir().unwrap_or_else(|_| app_data_dir.join("logs"));
    if let Err(e) = logfile::open(&log_dir) {
        tracing::warn!("diagnostic log unavailable in {}: {e}", log_dir.display());
    }
    tracing::info!("Nafaq {} starting ({})", app.package_info().version, std::env::consts::OS);

    let storage = match storage::Storage::open(&app_data_dir.join("nafaq.db")) {
        Ok(storage) => storage,
        Err(e) => {
            // Without the database nothing works; fail visibly, not with a
            // backtrace.
            show_startup_error(
                &handle,
                "nafaq failed to start",
                format!("nafaq couldn't open its database:\n\n{e}"),
            );
            return Err(e.into());
        }
    };
    if let Err(e) = storage.recover_interrupted() {
        tracing::warn!("failed to requeue interrupted messages: {e}");
    }
    let migrated = commands::migrate_legacy_contacts(&storage, load_legacy_contacts(&handle));
    if migrated > 0 {
        tracing::info!("Migrated {migrated} legacy contacts into SQLite");
    }

    // Identity: never fails setup. A missing/mismatched key boots the app in
    // recovery mode (no network node) so the UI can restore or reset it.
    let identity_state = match identity::load_or_create_identity(&handle, &storage) {
        identity::IdentityLoadOutcome::Ready(loaded) => {
            IdentityRuntimeState::ready(loaded.secret_key, loaded.storage_backend, loaded.status)
        }
        identity::IdentityLoadOutcome::NeedsRecovery {
            reason,
            expected_node_id,
        } => {
            tracing::error!("Identity needs recovery: {reason}");
            IdentityRuntimeState::needs_recovery(reason, expected_node_id)
        }
    };

    let (ui_events, _) = broadcast::channel::<Event>(events::UI_EVENT_CAPACITY);
    let (audio_media_tx, _) = broadcast::channel::<AudioPacket>(256);
    // 64 frames ≈ 5 s headroom at 12 fps, so a brief decode stall doesn't
    // drop keyframes.
    let (video_media_tx, _) = broadcast::channel::<VideoPacket>(64);
    let audio_codec = Arc::new(AudioCodecState::new());
    let video_codec = Arc::new(VideoCodecState::new());

    let video_runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("nafaq-video")
        .enable_all()
        .build()?;
    let video_handle = video_runtime.handle().clone();

    let (client_audio_tx, client_audio_rx) = mpsc::channel(64);
    let (client_video_tx, client_video_rx) = mpsc::channel(8);
    let media_ws = tauri::async_runtime::block_on(media_ws::MediaWsServer::start(
        media_ws::ClientMediaSinks {
            audio: client_audio_tx,
            video: client_video_tx,
        },
    ))?;

    let shared_runtime: state::SharedRuntime = Arc::new(RwLock::new(None));
    let runtime_deps = RuntimeDeps {
        storage: storage.clone(),
        ui_events: ui_events.clone(),
        audio_media_tx: audio_media_tx.clone(),
        video_media_tx: video_media_tx.clone(),
        audio_codec: audio_codec.clone(),
        video_codec: video_codec.clone(),
        media_ws: Some(media_ws.clone()),
        blobs_dir: Some(app_data_dir.join("blobs")),
    };

    // App-lifetime media plumbing (independent of node restarts).
    let media_ctx = media_pipeline::MediaContext {
        media_ws: media_ws.clone(),
        audio_codec: audio_codec.clone(),
        video_codec: video_codec.clone(),
        video_handle: video_handle.clone(),
        runtime: shared_runtime.clone(),
    };
    tauri::async_runtime::spawn({
        let media_ctx = media_ctx.clone();
        let audio_media_tx = audio_media_tx.clone();
        let video_media_tx = video_media_tx.clone();
        async move {
            media_pipeline::spawn_audio_forwarder(media_ctx.clone(), audio_media_tx);
            media_pipeline::spawn_video_forwarder(media_ctx.clone(), video_media_tx);
            media_pipeline::spawn_client_audio_router(media_ctx.clone(), client_audio_rx);
            media_pipeline::spawn_client_video_router(media_ctx, client_video_rx);
        }
    });

    // Frontend forwarder: the UI broadcast only feeds the webview; backend
    // logic runs off the lossless internal channel (events.rs).
    let mut ui_rx = ui_events.subscribe();
    let forward_handle = handle.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match ui_rx.recv().await {
                Ok(event) => {
                    #[cfg(desktop)]
                    match &event {
                        Event::RelayStatusChanged { status, relay_url, .. } => {
                            tray::update_status(&forward_handle, status, relay_url)
                        }
                        _ => {
                            let notif_handle = forward_handle.clone();
                            let notif_event = event.clone();
                            tauri::async_runtime::spawn_blocking(move || {
                                notifications::on_event(&notif_handle, &notif_event);
                            });
                        }
                    }
                    let _ = forward_handle.emit(ui_event_name(&event), &event);
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!("Event forwarder lagged by {n} messages");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    let startup_key = identity_state.secret_key.clone();
    let node_starting = Arc::new(AtomicBool::new(startup_key.is_some()));
    let identity_lock = Arc::new(tokio::sync::Mutex::new(()));
    let identity_epoch = Arc::new(AtomicU64::new(0));
    let settings = commands::stored_settings(&handle);
    let run_in_background = commands::bool_setting(&settings, commands::RUN_IN_BACKGROUND);
    let notifications_enabled = commands::bool_setting(&settings, commands::NOTIFICATIONS_ENABLED);
    let identity_state = Arc::new(RwLock::new(identity_state));
    app.manage(AppState {
        storage,
        audio_codec,
        video_codec,
        video_runtime: StdMutex::new(Some(video_runtime)),
        media_ws,
        identity_state,
        runtime: shared_runtime.clone(),
        runtime_deps: runtime_deps.clone(),
        app_data_dir,
        identity_lock: identity_lock.clone(),
        identity_epoch: identity_epoch.clone(),
        node_starting: node_starting.clone(),
        active_downloads: Arc::new(StdMutex::new(HashMap::new())),
        run_in_background: AtomicBool::new(run_in_background),
        notifications_enabled: AtomicBool::new(notifications_enabled),
        #[cfg(desktop)]
        quitting: AtomicBool::new(false),
    });

    #[cfg(desktop)]
    if let Err(e) = tray::init(&handle) {
        tracing::warn!("system tray unavailable: {e}");
    }

    // Start networking in the background: the window shows immediately, and
    // commands report "not running" until the node is up.
    if let Some(key) = startup_key {
        let startup_epoch = identity_epoch.load(Ordering::Acquire);
        tauri::async_runtime::spawn(async move {
            match NodeRuntime::start(&runtime_deps, key).await {
                Ok(node) => {
                    let _guard = identity_lock.lock().await;
                    if identity_epoch.load(Ordering::Acquire) != startup_epoch {
                        drop(_guard);
                        tracing::info!("Startup NodeRuntime superseded by identity change; shutting down stale runtime");
                        node.shutdown().await;
                        return;
                    }
                    *shared_runtime.write().await = Some(node);
                    node_starting.store(false, Ordering::Release);
                }
                Err(e) => {
                    let _guard = identity_lock.lock().await;
                    if identity_epoch.load(Ordering::Acquire) != startup_epoch {
                        return;
                    }
                    node_starting.store(false, Ordering::Release);
                    drop(_guard);
                    tracing::error!("Failed to initialize networking after retries: {e}");
                    let message = format!(
                        "nafaq couldn't start its networking:\n\n{e}\n\nCheck for port conflicts, VPN/firewall rules, or sandbox network restrictions, then relaunch."
                    );
                    let dialog_handle = handle.clone();
                    let _ = tauri::async_runtime::spawn_blocking(move || {
                        show_startup_error(&dialog_handle, "nafaq networking failed", message)
                    })
                    .await;
                }
            }
        });
    }
    Ok(())
}

/// Graceful shutdown: close the node (router + endpoint send
/// CONNECTION_CLOSE, so peers notice at once) and stop the video runtime.
fn shutdown(app: &tauri::AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    state.abort_active_downloads();
    let runtime = state.runtime.clone();
    tauri::async_runtime::block_on(async move {
        let node = runtime.write().await.take();
        if let Some(node) = node {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(3), node.shutdown()).await;
        }
    });
    state.media_ws.shutdown();
    let video_runtime = state
        .video_runtime
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(video_runtime) = video_runtime {
        video_runtime.shutdown_background();
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive("nafaq=info".parse().unwrap())
                .add_directive("nafaq_lib=info".parse().unwrap()),
        )
        .with_ansi(false)
        .with_writer(|| logfile::TeeWriter)
        .init();

    let mut builder = tauri::Builder::default();

    builder = builder.plugin(tauri_plugin_os::init());
    builder = builder.plugin(tauri_plugin_opener::init());
    builder = builder.plugin(tauri_plugin_store::Builder::new().build());
    builder = builder.plugin(tauri_plugin_dialog::init());

    #[cfg(desktop)]
    {
        builder = builder
            .plugin(tauri_plugin_updater::Builder::new().build())
            .plugin(tauri_plugin_process::init())
            .plugin(tauri_plugin_notification::init())
            .plugin(tauri_plugin_autostart::init(
                tauri_plugin_autostart::MacosLauncher::LaunchAgent,
                None,
            ))
            .on_window_event(|window, event| {
                // Close-to-tray: only while the tray exists to bring it back.
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    let app = window.app_handle();
                    let Some(state) = app.try_state::<AppState>() else {
                        return;
                    };
                    if window.label() == "main"
                        && state.run_in_background.load(Ordering::Acquire)
                        && !state.quitting.load(Ordering::Acquire)
                        && app.try_state::<tray::Tray>().is_some()
                    {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                }
            });
    }

    let app = builder
        .setup(setup)
        .invoke_handler(tauri::generate_handler![
            commands::get_identity_status,
            commands::export_identity_backup,
            commands::import_identity_backup,
            commands::reset_identity,
            commands::get_node_info,
            commands::retry_relay,
            commands::get_media_ws_info,
            commands::frontend_log,
            commands::read_diagnostic_log,
            commands::dev_autojoin_ticket,
            commands::dev_autohost_publish,
            commands::dev_tour_enabled,
            commands::dev_tour_resize,
            commands::dev_tour_ready,
            commands::set_app_foreground,
            commands::create_call,
            commands::join_call,
            commands::end_call,
            commands::leave_call_session,
            commands::cancel_call,
            commands::send_call_decline,
            commands::send_chat,
            commands::send_chat_all,
            commands::send_control,
            commands::init_codecs,
            commands::destroy_codecs,
            commands::reinit_video_encoder,
            commands::reinit_video_encoder_with_config,
            commands::get_quality_profile,
            commands::get_pinned_name,
            commands::set_pinned_name,
            commands::get_settings,
            commands::update_settings,
            commands::get_contacts,
            commands::add_contact,
            commands::set_contact_relay,
            commands::rename_contact,
            commands::set_contact_blocked,
            commands::remove_contact,
            commands::get_presence_snapshot,
            commands::get_peer_connection_path,
            commands::get_call_connection_paths,
            commands::connect_dm,
            commands::send_dm,
            commands::send_dm_text,
            commands::retry_dm_message,
            commands::get_conversations,
            commands::get_dm_messages,
            commands::delete_dm_message,
            commands::search_dm_messages,
            commands::mark_dm_read,
            commands::delete_conversation,
            commands::pick_and_send_file,
            commands::send_staged_file,
            commands::accept_file_offer,
            commands::cancel_file_download,
            commands::reject_file_offer,
            commands::cancel_file_offer,
            commands::retry_file_offer,
            commands::send_voice_note,
            commands::read_voice_note,
            commands::list_call_history,
            commands::record_call_event,
            commands::create_group_room,
            commands::list_group_rooms,
            commands::list_group_messages,
            commands::send_group_message,
            commands::add_group_member,
            commands::leave_group_room,
            commands::get_relay_config,
            commands::probe_relay,
            commands::save_relay_preset,
            commands::delete_relay_preset,
            commands::switch_relay,
            commands::export_relay_setup_uri,
            commands::parse_relay_setup_uri,
            commands::parse_contact_address,
            commands::get_share_address,
        ])
        .build(tauri::generate_context!())
        .expect("error building nafaq");

    app.run(|handle, event| match event {
        tauri::RunEvent::Exit => shutdown(handle),
        // Tray "Quit", Cmd+Q, or the last window closing: never hide again.
        #[cfg(desktop)]
        tauri::RunEvent::ExitRequested { .. } => {
            if let Some(state) = handle.try_state::<AppState>() {
                state.quitting.store(true, Ordering::Release);
            }
        }
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen {
            has_visible_windows: false,
            ..
        } => tray::show_main_window(handle),
        // iOS lifecycle arrives as window events (tauri's app-level
        // `Resumed` only fires for `ControlFlow::Poll`).
        #[cfg(target_os = "ios")]
        tauri::RunEvent::WindowEvent {
            label,
            event: tauri::WindowEvent::Resumed,
            ..
        } if label == "main" => on_ios_resumed(handle.clone()),
        _ => {}
    });
}

/// Back in the foreground on iOS: rebind the reclaimed media socket, re-check
/// the relay now instead of waiting out its backoff, and resume presence.
#[cfg(target_os = "ios")]
fn on_ios_resumed(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let Some(state) = app.try_state::<AppState>() else {
            return;
        };
        if let Err(e) = state.media_ws.rebind().await {
            tracing::error!("media ws rebind after resume failed: {e}");
        }
        if let Some(node) = state.node_now().await {
            node.relay_retry_notify.notify_one();
            node.presence.set_foreground(true).await;
        }
    });
}
