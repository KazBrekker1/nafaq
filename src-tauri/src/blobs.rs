//! File transfer over `iroh-blobs`.
//!
//! The sender imports the file into a local content-addressed store (BLAKE3)
//! and offers its hash over DM (`DmMessage::FileOffer`). If the user accepts,
//! the receiver dials `iroh_blobs::ALPN`, fetches the verified content into
//! its own store and exports it to the Downloads folder. Integrity comes from
//! BLAKE3 verified streaming; nothing ever trusts a path the webview sent.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures_util::StreamExt;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::{Endpoint, EndpointAddr, PublicKey, RelayUrl};
use iroh_blobs::api::remote::GetProgressItem;
use iroh_blobs::api::Store;
use iroh_blobs::{BlobsProtocol, Hash};

use crate::storage::{ContactTrust, Storage};

/// Largest file a user may send or accept.
pub const MAX_FILE_SIZE: u64 = 500 * 1024 * 1024;
/// Largest file the webview may stage as base64 (`send_staged_file`).
pub const MAX_STAGED_FILE_SIZE: u64 = 50 * 1024 * 1024;
/// Largest voice note audio payload (5 MiB).
pub const MAX_VOICE_NOTE_SIZE: u64 = 5 * 1024 * 1024;
const BLOB_DIAL_TIMEOUT: Duration = Duration::from_secs(20);
/// Per-chunk idle timeout: fail cleanly if a peer stops streaming data.
pub const BLOB_CHUNK_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Wraps `iroh_blobs::BlobsProtocol` with contact/trust authorization so
/// blocked peers and unknown peers without an active outgoing offer cannot
/// pull arbitrary hashes from our local blob store.
#[derive(Clone, Debug)]
pub struct AuthorizedBlobsProtocol {
    inner: BlobsProtocol,
    storage: Storage,
}

impl AuthorizedBlobsProtocol {
    pub fn new(inner: BlobsProtocol, storage: Storage) -> Self {
        Self { inner, storage }
    }

    fn is_peer_authorized(&self, peer_id: &str) -> bool {
        match self.storage.get_contact_trust(peer_id) {
            Ok(Some(ContactTrust::Blocked)) => false,
            Ok(Some(ContactTrust::Trusted)) => true,
            Ok(None) => self
                .storage
                .has_outgoing_blob_for_peer(peer_id)
                .unwrap_or(false),
            Err(e) => {
                tracing::warn!("blob auth lookup failed for {peer_id}: {e}");
                false
            }
        }
    }
}

impl ProtocolHandler for AuthorizedBlobsProtocol {
    async fn accept(&self, connection: Connection) -> std::result::Result<(), AcceptError> {
        let peer_id = connection.remote_id().to_string();
        if !self.is_peer_authorized(&peer_id) {
            tracing::info!("Rejecting blob connection from unauthorized peer {peer_id}");
            connection.close(0u32.into(), b"unauthorized");
            return Ok(());
        }
        self.inner.accept(connection).await
    }

    async fn shutdown(&self) {
        self.inner.shutdown().await;
    }
}

#[derive(Clone, Debug)]
pub struct BlobsService {
    store: Store,
}

impl BlobsService {
    /// Persistent store under `dir` (the app data `blobs` folder).
    pub async fn open_fs(dir: &Path) -> Result<Self> {
        tokio::fs::create_dir_all(dir)
            .await
            .with_context(|| format!("failed to create blob dir {}", dir.display()))?;
        let store = iroh_blobs::store::fs::FsStore::load(dir)
            .await
            .map_err(|e| anyhow!("failed to open blob store: {e}"))?;
        Ok(Self {
            store: store.into(),
        })
    }

    /// In-memory store (tests, or a fallback if the disk store won't open).
    pub fn open_mem() -> Self {
        Self {
            store: iroh_blobs::store::mem::MemStore::new().into(),
        }
    }

    /// Protocol handler to register on the router under `iroh_blobs::ALPN`.
    pub fn protocol(&self) -> BlobsProtocol {
        BlobsProtocol::new(&self.store, None)
    }

    /// Authorized protocol handler that rejects blocked peers and non-contacts
    /// without an active outgoing file/voice offer.
    pub fn authorized_protocol(&self, storage: Storage) -> AuthorizedBlobsProtocol {
        AuthorizedBlobsProtocol::new(self.protocol(), storage)
    }

    /// Best-effort GC: deletes any tags pinning `hash` so the blob store can
    /// reclaim its storage.
    pub async fn remove_blob(&self, hash: Hash) {
        let Ok(stream) = self.store.tags().list().await else {
            return;
        };
        let mut stream = std::pin::pin!(stream);
        let mut to_delete = Vec::new();
        while let Some(item) = stream.next().await {
            if let Ok(info) = item {
                if info.hash == hash {
                    to_delete.push(info.name);
                }
            }
        }
        for name in to_delete {
            if let Err(e) = self.store.tags().delete(&name).await {
                tracing::debug!("blob tag delete failed for {hash}: {e}");
            }
        }
    }

    pub async fn shutdown(&self) {
        if let Err(e) = self.store.shutdown().await {
            tracing::debug!("blob store shutdown: {e}");
        }
    }

    /// Imports a local file; returns its hash and size.
    pub async fn import_path(&self, path: &Path) -> Result<(Hash, u64)> {
        let absolute = tokio::fs::canonicalize(path)
            .await
            .with_context(|| format!("cannot open {}", path.display()))?;
        let metadata = tokio::fs::metadata(&absolute).await?;
        if !metadata.is_file() {
            bail!("not a regular file");
        }
        if metadata.len() > MAX_FILE_SIZE {
            bail!("file too large ({} bytes, max {MAX_FILE_SIZE})", metadata.len());
        }
        let tag = self
            .store
            .add_path(&absolute)
            .await
            .map_err(|e| anyhow!("failed to import file: {e}"))?;
        Ok((tag.hash, metadata.len()))
    }

    pub async fn import_bytes(&self, bytes: Vec<u8>) -> Result<(Hash, u64)> {
        let size = bytes.len() as u64;
        let tag = self
            .store
            .add_bytes(bytes)
            .await
            .map_err(|e| anyhow!("failed to import bytes: {e}"))?;
        Ok((tag.hash, size))
    }

    /// Fetches `hash` from `peer` (homed on `relay`) into the local store,
    /// reporting progress (bytes received). Aborts if the peer streams more
    /// than `max_size`.
    pub async fn fetch_from_peer(
        &self,
        endpoint: &Endpoint,
        peer: PublicKey,
        relay: RelayUrl,
        hash: Hash,
        max_size: u64,
        mut on_progress: impl FnMut(u64),
    ) -> Result<u64> {
        let addr = EndpointAddr::new(peer).with_relay_url(relay);
        let conn = tokio::time::timeout(BLOB_DIAL_TIMEOUT, endpoint.connect(addr, iroh_blobs::ALPN))
            .await
            .map_err(|_| anyhow!("timed out connecting to sender"))?
            .map_err(|e| anyhow!("failed to connect to sender: {e}"))?;
        let result = self.fetch_on(conn.clone(), hash, max_size, &mut on_progress).await;
        conn.close(0u32.into(), b"blob fetch done");
        result
    }

    async fn fetch_on(
        &self,
        conn: iroh::endpoint::Connection,
        hash: Hash,
        max_size: u64,
        on_progress: &mut impl FnMut(u64),
    ) -> Result<u64> {
        self.fetch_on_with_timeout(conn, hash, max_size, BLOB_CHUNK_IDLE_TIMEOUT, on_progress)
            .await
    }

    async fn fetch_on_with_timeout(
        &self,
        conn: iroh::endpoint::Connection,
        hash: Hash,
        max_size: u64,
        chunk_idle_timeout: Duration,
        on_progress: &mut impl FnMut(u64),
    ) -> Result<u64> {
        let mut stream = std::pin::pin!(self.store.remote().fetch(conn, hash).stream());
        let mut received = 0;
        loop {
            let next_item = tokio::time::timeout(chunk_idle_timeout, stream.next())
                .await
                .map_err(|_| {
                    anyhow!(
                        "transfer stalled (no data received for {}s)",
                        chunk_idle_timeout.as_secs()
                    )
                })?;
            let Some(item) = next_item else {
                break;
            };
            match item {
                GetProgressItem::Progress(bytes) => {
                    received = bytes;
                    if bytes > max_size {
                        bail!("sender streamed more than the {max_size} byte limit");
                    }
                    on_progress(bytes);
                }
                GetProgressItem::Done(_) => {
                    if !self.store.has(hash).await.unwrap_or(false) {
                        bail!("fetch finished but the blob is incomplete");
                    }
                    return Ok(received);
                }
                GetProgressItem::Error(e) => bail!("transfer failed: {e}"),
            }
        }
        bail!("transfer ended without completing")
    }

    /// Exports a complete blob into `dir` under a collision-free name derived
    /// from the (sanitized) `name`. The final name is reserved atomically
    /// with `create_new` (no check-then-write window in which another file
    /// could appear and be overwritten), the content is written to a hidden
    /// temp file next to it and renamed over the reservation.
    pub async fn export_unique(&self, hash: Hash, dir: &Path, name: &str) -> Result<PathBuf> {
        struct ExportCleanupGuard {
            temp: PathBuf,
            target: PathBuf,
            armed: bool,
        }

        impl ExportCleanupGuard {
            fn disarm(&mut self) {
                self.armed = false;
            }
        }

        impl Drop for ExportCleanupGuard {
            fn drop(&mut self) {
                if self.armed {
                    let _ = std::fs::remove_file(&self.temp);
                    let _ = std::fs::remove_file(&self.target);
                }
            }
        }

        tokio::fs::create_dir_all(dir).await?;
        let dir = tokio::fs::canonicalize(dir).await?;
        let target = {
            let dir = dir.clone();
            let name = sanitize_file_name(name);
            tokio::task::spawn_blocking(move || reserve_unique_path(&dir, &name)).await??
        };
        let temp = dir.join(format!(".nafaq-part-{}", uuid::Uuid::new_v4()));
        let mut guard = ExportCleanupGuard {
            temp: temp.clone(),
            target: target.clone(),
            armed: true,
        };
        self.store
            .export(hash, &temp)
            .await
            .map_err(|e| anyhow!("failed to write file: {e}"))?;
        tokio::fs::rename(&temp, &target).await?;
        guard.disarm();
        Ok(target)
    }
}

/// Reserves a free file name in `dir` (`name`, then `name (1)`, …) by
/// creating it with `create_new`, which fails atomically if it exists.
pub fn reserve_unique_path(dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    let ext = Path::new(name).extension().and_then(|s| s.to_str());
    for i in 0u32..10_000 {
        let candidate_name = match (i, ext) {
            (0, _) => name.to_string(),
            (_, Some(e)) => format!("{stem} ({i}).{e}"),
            (_, None) => format!("{stem} ({i})"),
        };
        let candidate = dir.join(candidate_name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(_) => return Ok(candidate),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        ErrorKind::AlreadyExists,
        "no free file name available",
    ))
}

pub fn parse_hash(hash: &str) -> Result<Hash> {
    // Guard against an upstream panic in `iroh_blobs::Hash::from_str`:
    // `data_encoding::Encoding::decode_mut` panics when the decoded length
    // does not equal 32 (anything other than 64-byte hex or 52-byte base32).
    if !matches!(hash.len(), 52 | 64) || !hash.is_ascii() {
        bail!("invalid file hash");
    }
    hash.parse::<Hash>().map_err(|_| anyhow!("invalid file hash"))
}

/// Transfer ids are echoed to the frontend and used as keys; anything outside
/// a UUID-ish charset is rejected as a protocol violation.
pub fn is_valid_transfer_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Reduce a peer-supplied file name to a safe basename that is valid on every
/// platform we run on. `Path::join` with an absolute path replaces the base
/// entirely, so the raw name must never reach a join — strip directories,
/// control chars and leading dots. Windows additionally forbids `<>:"|?*`,
/// drops trailing dots/spaces, and maps reserved device names (`CON`,
/// `COM1`, … — with any extension) to devices rather than files.
pub fn sanitize_file_name(name: &str) -> String {
    const FALLBACK: &str = "download";
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .take(200)
        .collect();
    let trimmed = cleaned
        .trim_start_matches(['.', ' '])
        .trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return FALLBACK.to_string();
    }
    if is_windows_reserved_name(trimmed) {
        return format!("_{trimmed}");
    }
    trimmed.to_string()
}

/// `CON`, `PRN`, `AUX`, `NUL`, `COM1`-`COM9`, `LPT1`-`LPT9`, case-insensitive,
/// with or without an extension (`nul.txt` is still the NUL device).
pub fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" => true,
        _ => {
            let bytes = upper.as_bytes();
            bytes.len() == 4
                && (upper.starts_with("COM") || upper.starts_with("LPT"))
                && (b'1'..=b'9').contains(&bytes[3])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::protocol::Router;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nafaq-blobs-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sanitize_file_name_strips_directories_and_leading_dots() {
        assert_eq!(sanitize_file_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_file_name("C:\\Windows\\evil.exe"), "evil.exe");
        assert_eq!(sanitize_file_name(".bashrc"), "bashrc");
        assert_eq!(sanitize_file_name("/abs/path.txt"), "path.txt");
    }

    #[test]
    fn sanitize_file_name_handles_windows_rules_and_empty_names() {
        assert_eq!(sanitize_file_name("a<b>c:d\"e|f?g*h.txt"), "a_b_c_d_e_f_g_h.txt");
        assert_eq!(sanitize_file_name("tab\there\u{0}.txt"), "tabhere.txt");
        assert_eq!(sanitize_file_name("report.txt. . "), "report.txt");
        assert_eq!(sanitize_file_name(""), "download");
        assert_eq!(sanitize_file_name("..."), "download");
        assert_eq!(sanitize_file_name("CON"), "_CON");
        assert_eq!(sanitize_file_name("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_file_name("com1.tar.gz"), "_com1.tar.gz");
        assert_eq!(sanitize_file_name("console.txt"), "console.txt");
        assert_eq!(sanitize_file_name("COM10"), "COM10");
    }

    #[test]
    fn reserve_unique_path_never_reuses_an_existing_name() {
        let dir = temp_dir("reserve");
        std::fs::write(dir.join("a.txt"), b"existing").unwrap();
        let first = reserve_unique_path(&dir, "a.txt").unwrap();
        assert_eq!(first, dir.join("a (1).txt"));
        let second = reserve_unique_path(&dir, "a.txt").unwrap();
        assert_eq!(second, dir.join("a (2).txt"));
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"existing");
        let bare = reserve_unique_path(&dir, "noext").unwrap();
        assert_eq!(bare, dir.join("noext"));
        assert_eq!(reserve_unique_path(&dir, "noext").unwrap(), dir.join("noext (1)"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn transfer_ids_are_validated() {
        assert!(is_valid_transfer_id(&uuid::Uuid::new_v4().to_string()));
        assert!(!is_valid_transfer_id(""));
        assert!(!is_valid_transfer_id("../x"));
        assert!(!is_valid_transfer_id(&"a".repeat(65)));
    }

    #[test]
    fn parse_hash_rejects_malformed_inputs_without_panicking() {
        for bad in ["", "not-a-valid-hash", "ab", &"z".repeat(64), &"z".repeat(52), &"a".repeat(100)] {
            assert!(parse_hash(bad).is_err(), "expected error for {bad:?}");
        }
        let valid_hex = "ab".repeat(32);
        let h = parse_hash(&valid_hex).unwrap();
        assert_eq!(h.to_hex(), valid_hex);
    }

    #[tokio::test]
    async fn blob_round_trip_between_two_endpoints() {
        let sender_blobs = BlobsService::open_mem();
        let receiver_blobs = BlobsService::open_mem();

        let sender_ep = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .relay_mode(iroh::RelayMode::Disabled)
            .bind()
            .await
            .unwrap();
        let receiver_ep = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .relay_mode(iroh::RelayMode::Disabled)
            .bind()
            .await
            .unwrap();
        let router = Router::builder(sender_ep.clone())
            .accept(iroh_blobs::ALPN, sender_blobs.protocol())
            .spawn();

        let payload: Vec<u8> = (0..300_000u32).map(|n| (n % 251) as u8).collect();
        let source_dir = temp_dir("src");
        let source = source_dir.join("photo.bin");
        std::fs::write(&source, &payload).unwrap();
        let (hash, size) = sender_blobs.import_path(&source).await.unwrap();
        assert_eq!(size, payload.len() as u64);
        let (staged_hash, _) = sender_blobs.import_bytes(payload.clone()).await.unwrap();
        assert_eq!(staged_hash, hash, "same content, same hash");

        // Dial the sender directly over loopback (no relay in tests).
        let mut addr = sender_ep.addr();
        addr.addrs.retain(|a| matches!(a, iroh::TransportAddr::Ip(_)));
        for sock in sender_ep.bound_sockets() {
            if sock.is_ipv4() {
                addr = addr.with_ip_addr(std::net::SocketAddr::from(([127, 0, 0, 1], sock.port())));
            }
        }
        let conn = receiver_ep.connect(addr, iroh_blobs::ALPN).await.unwrap();
        let mut last = 0;
        let received = receiver_blobs
            .fetch_on(conn, hash, MAX_FILE_SIZE, &mut |bytes| last = bytes)
            .await
            .unwrap();
        assert_eq!(received, payload.len() as u64);
        assert_eq!(last, payload.len() as u64);

        let out_dir = temp_dir("out");
        std::fs::write(out_dir.join("photo.bin"), b"do not overwrite").unwrap();
        let saved = receiver_blobs
            .export_unique(hash, &out_dir, "../photo.bin")
            .await
            .unwrap();
        assert_eq!(saved.file_name().unwrap(), "photo (1).bin");
        assert_eq!(std::fs::read(&saved).unwrap(), payload);
        assert_eq!(std::fs::read(out_dir.join("photo.bin")).unwrap(), b"do not overwrite");
        let leftovers: Vec<_> = std::fs::read_dir(&out_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".nafaq-part"))
            .collect();
        assert!(leftovers.is_empty(), "temp file renamed away");

        // A size cap below the content aborts the fetch.
        let other = BlobsService::open_mem();
        let mut addr = sender_ep.addr();
        addr.addrs.retain(|a| matches!(a, iroh::TransportAddr::Ip(_)));
        for sock in sender_ep.bound_sockets() {
            if sock.is_ipv4() {
                addr = addr.with_ip_addr(std::net::SocketAddr::from(([127, 0, 0, 1], sock.port())));
            }
        }
        let conn = receiver_ep.connect(addr, iroh_blobs::ALPN).await.unwrap();
        assert!(other.fetch_on(conn, hash, 1024, &mut |_| {}).await.is_err());

        router.shutdown().await.unwrap();
        receiver_ep.close().await;
        let _ = std::fs::remove_dir_all(source_dir);
        let _ = std::fs::remove_dir_all(out_dir);
    }

    #[tokio::test]
    async fn authorized_blobs_protocol_enforces_contact_trust_and_active_offers() {
        let storage = Storage::open_in_memory().unwrap();
        let blobs = BlobsService::open_mem();
        let proto = blobs.authorized_protocol(storage.clone());

        let unknown = "a".repeat(64);
        let trusted = "b".repeat(64);
        let blocked = "c".repeat(64);

        assert!(!proto.is_peer_authorized(&unknown));

        storage
            .upsert_contact(&crate::messages::Contact {
                node_id: trusted.clone(),
                display_name: "Trusted".into(),
                added_at: 1,
                last_seen: 1,
                source: crate::messages::ContactSource::Manual,
                blocked: false,
                relay_url: None,
                relay_updated_at: None,
            })
            .unwrap();
        storage.set_contact_blocked(&blocked, true).unwrap();

        assert!(proto.is_peer_authorized(&trusted));
        assert!(!proto.is_peer_authorized(&blocked));

        // Unknown peer with an active outgoing offer is temporarily authorized.
        let (hash, size) = blobs.import_bytes(b"hello".to_vec()).await.unwrap();
        storage
            .insert_dm_message(&crate::storage::StoredDmMessage {
                id: "f-1".into(),
                peer_id: unknown.clone(),
                direction: "out".into(),
                kind: "file".into(),
                content: String::new(),
                file_name: Some("hi.txt".into()),
                file_size: Some(size),
                file_hash: Some(hash.to_hex()),
                local_path: None,
                status: "offered".into(),
                fail_reason: None,
                timestamp: 100,
                is_read: true,
                is_request: false,
                reply_to_id: None,
                reply_preview: None,
                voice_duration_ms: None,
            })
            .unwrap();
        assert!(proto.is_peer_authorized(&unknown));

        // remove_blob removes tags cleanly without error.
        blobs.remove_blob(hash).await;
    }
}
