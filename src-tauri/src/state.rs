use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use iroh::SecretKey;
use tokio::sync::RwLock;

use crate::codec::{AudioCodecState, VideoCodecState};
use crate::identity::IdentityStatus;
use crate::media_ws::MediaWsServer;
use crate::runtime::{NodeHandles, NodeRuntime, RuntimeDeps};
use crate::storage::Storage;

/// The running network node, if any. `None` while identity recovery is
/// pending (or between a stop and a restart).
pub type SharedRuntime = Arc<RwLock<Option<NodeRuntime>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityPhase {
    Ready,
    NeedsRecovery,
}

/// What the app currently knows about its node identity.
#[derive(Clone)]
pub struct IdentityRuntimeState {
    pub phase: IdentityPhase,
    pub node_id: Option<String>,
    pub expected_node_id: Option<String>,
    pub storage_backend: Option<String>,
    pub reason: Option<String>,
    /// Kept for `export_identity_backup`. Never serialized.
    pub secret_key: Option<SecretKey>,
    /// Legacy status surfaced in `get_settings().identityStatus`.
    pub legacy_status: IdentityStatus,
}

impl IdentityRuntimeState {
    pub fn ready(secret_key: SecretKey, backend: &str, legacy_status: IdentityStatus) -> Self {
        let node_id = secret_key.public().to_string();
        Self {
            phase: IdentityPhase::Ready,
            node_id: Some(node_id.clone()),
            expected_node_id: Some(node_id),
            storage_backend: Some(backend.to_string()),
            reason: None,
            secret_key: Some(secret_key),
            legacy_status,
        }
    }

    pub fn needs_recovery(reason: String, expected_node_id: Option<String>) -> Self {
        Self {
            phase: IdentityPhase::NeedsRecovery,
            node_id: None,
            expected_node_id,
            storage_backend: None,
            reason: Some(reason),
            secret_key: None,
            legacy_status: IdentityStatus::ResetRequired,
        }
    }
}

pub struct AppState {
    pub storage: Storage,
    pub audio_codec: Arc<AudioCodecState>,
    pub video_codec: Arc<VideoCodecState>,
    /// Dedicated runtime for CPU-heavy video work. Owned here (taken and shut
    /// down on exit) instead of being leaked.
    pub video_runtime: StdMutex<Option<tokio::runtime::Runtime>>,
    pub media_ws: Arc<MediaWsServer>,
    pub identity_state: Arc<RwLock<IdentityRuntimeState>>,
    pub runtime: SharedRuntime,
    /// What a (re)started node runtime plugs into.
    pub runtime_deps: RuntimeDeps,
    pub app_data_dir: PathBuf,
    /// Serializes identity changes (import/reset) and node restarts.
    pub identity_lock: Arc<tokio::sync::Mutex<()>>,
    /// Monotonic counter incremented on every identity import/reset so an
    /// in-flight startup `NodeRuntime` never overwrites a newer identity.
    pub identity_epoch: Arc<AtomicU64>,
    /// True while a node runtime is being started (boot or restart).
    pub node_starting: Arc<AtomicBool>,
    /// Active incoming file downloads keyed by `(peer_id, file_id)`, for cancellation.
    pub active_downloads: Arc<StdMutex<HashMap<(String, String), tokio::task::AbortHandle>>>,
    /// Mirrors of the `runInBackground` / `notificationsEnabled` settings, so
    /// window-close and notification paths never touch disk.
    pub run_in_background: AtomicBool,
    pub notifications_enabled: AtomicBool,
    /// Set once an explicit quit is under way: closing must not hide to tray.
    #[cfg(desktop)]
    pub quitting: AtomicBool,
}

/// How long an action command waits for a node that is still starting.
const NODE_START_WAIT: Duration = Duration::from_secs(25);

impl AppState {
    /// Handles of the running node right now, without waiting.
    pub async fn node_now(&self) -> Option<NodeHandles> {
        self.runtime.read().await.as_ref().map(|rt| rt.handles.clone())
    }

    pub fn node_is_starting(&self) -> bool {
        self.node_starting.load(Ordering::Acquire)
    }

    /// Aborts and removes all active incoming file downloads.
    pub fn abort_active_downloads(&self) {
        let mut map = self
            .active_downloads
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for (_, handle) in map.drain() {
            handle.abort();
        }
    }

    /// Handles of the running node, cloned out so no lock is held across the
    /// caller's awaits. If the node is still starting (app just launched, or
    /// restarting after an identity change) this waits for it, bounded.
    pub async fn node(&self) -> Result<NodeHandles, String> {
        let deadline = tokio::time::Instant::now() + NODE_START_WAIT;
        loop {
            if let Some(node) = self.node_now().await {
                return Ok(node);
            }
            if !self.node_is_starting() || tokio::time::Instant::now() >= deadline {
                return Err(
                    "Networking is not running (identity recovery required or node failed to start)"
                        .to_string(),
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}
