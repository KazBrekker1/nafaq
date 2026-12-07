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
use iroh::{Endpoint, EndpointAddr, PublicKey, RelayUrl};
use iroh_blobs::api::remote::GetProgressItem;
use iroh_blobs::api::Store;
use iroh_blobs::{BlobsProtocol, Hash};

/// Largest file a user may send or accept.
pub const MAX_FILE_SIZE: u64 = 500 * 1024 * 1024;
/// Largest file the webview may stage as base64 (`send_staged_file`).
pub const MAX_STAGED_FILE_SIZE: u64 = 50 * 1024 * 1024;
const BLOB_DIAL_TIMEOUT: Duration = Duration::from_secs(20);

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
        let mut stream = std::pin::pin!(self.store.remote().fetch(conn, hash).stream());
        let mut received = 0;
        while let Some(item) = stream.next().await {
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
        tokio::fs::create_dir_all(dir).await?;
        let dir = tokio::fs::canonicalize(dir).await?;
        let target = {
            let dir = dir.clone();
            let name = sanitize_file_name(name);
            tokio::task::spawn_blocking(move || reserve_unique_path(&dir, &name)).await??
        };
        let temp = dir.join(format!(".nafaq-part-{}", uuid::Uuid::new_v4()));
        let export = async {
            self.store
                .export(hash, &temp)
                .await
                .map_err(|e| anyhow!("failed to write file: {e}"))?;
            tokio::fs::rename(&temp, &target).await?;
            anyhow::Ok(())
        }
        .await;
        if let Err(e) = export {
            let _ = tokio::fs::remove_file(&temp).await;
            let _ = tokio::fs::remove_file(&target).await;
            return Err(e);
        }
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
        let conn = receiver_ep.connect(addr, iroh_blobs::ALPN).await.unwrap();
        assert!(other.fetch_on(conn, hash, 1024, &mut |_| {}).await.is_err());

        router.shutdown().await.unwrap();
        receiver_ep.close().await;
        let _ = std::fs::remove_dir_all(source_dir);
        let _ = std::fs::remove_dir_all(out_dir);
    }
}
