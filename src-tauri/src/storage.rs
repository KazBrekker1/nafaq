use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::messages::{Contact, ContactSource};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactTrust {
    Trusted,
    Blocked,
}

impl ContactTrust {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trusted => "trusted",
            Self::Blocked => "blocked",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "blocked" => Self::Blocked,
            _ => Self::Trusted,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StoredDmMessage {
    pub id: String,
    pub peer_id: String,
    pub direction: String, // "in" | "out"
    pub kind: String,      // "text" | "file" | "voice"
    pub content: String,
    pub file_name: Option<String>,
    pub file_size: Option<u64>,
    pub file_hash: Option<String>,
    pub local_path: Option<String>,
    pub status: String, // "queued" | "sending" | "sent" | "delivered" | "failed" | "offered" | "receiving" | "completed" | "rejected" | "cancelled"
    pub fail_reason: Option<String>,
    pub timestamp: u64,
    pub is_read: bool,
    pub is_request: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSummary {
    pub peer_id: String,
    pub last_message: Option<StoredDmMessage>,
    pub unread_count: u64,
    pub is_request: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CallHistoryEntry {
    pub id: String,
    pub peer_id: String,
    pub direction: String, // "in" | "out"
    pub status: String,    // "answered" | "missed" | "declined" | "cancelled"
    pub video: bool,
    pub duration_secs: u64,
    pub timestamp: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GroupMember {
    pub room_id: String,
    pub peer_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub joined_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GroupMessage {
    pub id: String,
    pub room_id: String,
    pub sender_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_name: Option<String>,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_id: Option<String>,
    pub timestamp: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GroupRoomSummary {
    pub id: String,
    pub name: String,
    pub created_by: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub members: Vec<GroupMember>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message: Option<GroupMessage>,
}

#[derive(Clone)]
pub struct Storage {
    conn: Arc<Mutex<Connection>>,
}

impl std::fmt::Debug for Storage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Storage").finish()
    }
}

impl Storage {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create db dir {}", parent.display()))?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("failed to open SQLite database {}", path.display()))?;
        Self::init_connection(conn)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init_connection(conn)
    }

    fn init_connection(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;

        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS app_meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS contacts (
                node_id TEXT PRIMARY KEY,
                display_name TEXT NOT NULL,
                trust_state TEXT NOT NULL DEFAULT 'trusted',
                last_ticket TEXT,
                added_at INTEGER NOT NULL,
                last_seen INTEGER NOT NULL,
                source TEXT NOT NULL DEFAULT 'manual'
            );

            CREATE TABLE IF NOT EXISTS dm_messages (
                id TEXT NOT NULL,
                peer_id TEXT NOT NULL,
                direction TEXT NOT NULL,
                kind TEXT NOT NULL,
                content TEXT NOT NULL DEFAULT '',
                file_name TEXT,
                file_size INTEGER,
                file_hash TEXT,
                local_path TEXT,
                status TEXT NOT NULL,
                fail_reason TEXT,
                timestamp INTEGER NOT NULL,
                is_read INTEGER NOT NULL DEFAULT 0,
                is_request INTEGER NOT NULL DEFAULT 0,
                reply_to_id TEXT,
                reply_preview TEXT,
                voice_duration_ms INTEGER,
                PRIMARY KEY (peer_id, id)
            );

            CREATE INDEX IF NOT EXISTS idx_dm_messages_peer_ts
                ON dm_messages(peer_id, timestamp);
            CREATE INDEX IF NOT EXISTS idx_dm_messages_status
                ON dm_messages(status, direction);

            CREATE TABLE IF NOT EXISTS call_history (
                id TEXT PRIMARY KEY,
                peer_id TEXT NOT NULL,
                direction TEXT NOT NULL,
                status TEXT NOT NULL,
                video INTEGER NOT NULL DEFAULT 0,
                duration_secs INTEGER NOT NULL DEFAULT 0,
                timestamp INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_call_history_ts
                ON call_history(timestamp DESC);
            CREATE INDEX IF NOT EXISTS idx_call_history_peer_ts
                ON call_history(peer_id, timestamp DESC);

            CREATE TABLE IF NOT EXISTS group_rooms (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                created_by TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS group_members (
                room_id TEXT NOT NULL,
                peer_id TEXT NOT NULL,
                display_name TEXT,
                joined_at INTEGER NOT NULL,
                PRIMARY KEY (room_id, peer_id)
            );

            CREATE TABLE IF NOT EXISTS group_messages (
                id TEXT NOT NULL,
                room_id TEXT NOT NULL,
                sender_id TEXT NOT NULL,
                sender_name TEXT,
                content TEXT NOT NULL,
                reply_to_id TEXT,
                timestamp INTEGER NOT NULL,
                PRIMARY KEY (room_id, id)
            );
            CREATE INDEX IF NOT EXISTS idx_group_messages_room_ts
                ON group_messages(room_id, timestamp);
            ",
        )?;
        Self::migrate_contact_relay_columns(&conn)?;
        Self::migrate_dm_messages_schema(&conn)?;
        Self::migrate_group_messages_schema(&conn)?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn migrate_contact_relay_columns(conn: &Connection) -> Result<()> {
        let columns: Vec<String> = conn
            .prepare("PRAGMA table_info(contacts)")?
            .query_map([], |row| row.get(1))?
            .collect::<std::result::Result<_, _>>()?;
        for (name, ty) in [("relay_url", "TEXT"), ("relay_updated_at", "INTEGER")] {
            if !columns.iter().any(|c| c == name) {
                conn.execute_batch(&format!("ALTER TABLE contacts ADD COLUMN {name} {ty}"))?;
            }
        }
        Ok(())
    }

    /// Migrates legacy `dm_messages` (single-column `id TEXT PRIMARY KEY`) to
    /// composite `PRIMARY KEY (peer_id, id)` and adds reply/voice columns
    /// idempotently.
    fn migrate_dm_messages_schema(conn: &Connection) -> Result<()> {
        let info: Vec<(String, i64)> = conn
            .prepare("PRAGMA table_info(dm_messages)")?
            .query_map([], |row| Ok((row.get::<_, String>(1)?, row.get::<_, i64>(5)?)))?
            .collect::<std::result::Result<_, _>>()?;
        let pk_count = info.iter().filter(|(_, pk)| *pk > 0).count();
        let has_col = |name: &str| info.iter().any(|(c, _)| c == name);

        if pk_count == 1 {
            let reply_to_expr = if has_col("reply_to_id") { "reply_to_id" } else { "NULL" };
            let reply_preview_expr = if has_col("reply_preview") { "reply_preview" } else { "NULL" };
            let voice_dur_expr = if has_col("voice_duration_ms") { "voice_duration_ms" } else { "NULL" };
            conn.execute_batch(&format!(
                "BEGIN IMMEDIATE;
                 CREATE TABLE dm_messages_v2 (
                     id TEXT NOT NULL,
                     peer_id TEXT NOT NULL,
                     direction TEXT NOT NULL,
                     kind TEXT NOT NULL,
                     content TEXT NOT NULL DEFAULT '',
                     file_name TEXT,
                     file_size INTEGER,
                     file_hash TEXT,
                     local_path TEXT,
                     status TEXT NOT NULL,
                     fail_reason TEXT,
                     timestamp INTEGER NOT NULL,
                     is_read INTEGER NOT NULL DEFAULT 0,
                     is_request INTEGER NOT NULL DEFAULT 0,
                     reply_to_id TEXT,
                     reply_preview TEXT,
                     voice_duration_ms INTEGER,
                     PRIMARY KEY (peer_id, id)
                 );
                 INSERT OR IGNORE INTO dm_messages_v2(
                     id, peer_id, direction, kind, content,
                     file_name, file_size, file_hash, local_path,
                     status, fail_reason, timestamp, is_read, is_request,
                     reply_to_id, reply_preview, voice_duration_ms
                 )
                 SELECT id, peer_id, direction, kind, content,
                        file_name, file_size, file_hash, local_path,
                        status, fail_reason, timestamp, is_read, is_request,
                        {reply_to_expr}, {reply_preview_expr}, {voice_dur_expr}
                 FROM dm_messages;
                 DROP TABLE dm_messages;
                 ALTER TABLE dm_messages_v2 RENAME TO dm_messages;
                 CREATE INDEX IF NOT EXISTS idx_dm_messages_peer_ts
                     ON dm_messages(peer_id, timestamp);
                 CREATE INDEX IF NOT EXISTS idx_dm_messages_status
                     ON dm_messages(status, direction);
                 COMMIT;"
            ))?;
            return Ok(());
        }

        for (name, ty) in [
            ("reply_to_id", "TEXT"),
            ("reply_preview", "TEXT"),
            ("voice_duration_ms", "INTEGER"),
        ] {
            if !has_col(name) {
                conn.execute_batch(&format!("ALTER TABLE dm_messages ADD COLUMN {name} {ty}"))?;
            }
        }
        Ok(())
    }

    /// Migrates legacy `group_messages` (single-column `id TEXT PRIMARY KEY`) to
    /// composite `PRIMARY KEY (room_id, id)` idempotently.
    fn migrate_group_messages_schema(conn: &Connection) -> Result<()> {
        let info: Vec<(String, i64)> = conn
            .prepare("PRAGMA table_info(group_messages)")?
            .query_map([], |row| Ok((row.get::<_, String>(1)?, row.get::<_, i64>(5)?)))?
            .collect::<std::result::Result<_, _>>()?;
        let pk_count = info.iter().filter(|(_, pk)| *pk > 0).count();
        if pk_count == 1 {
            conn.execute_batch(
                "BEGIN IMMEDIATE;
                 CREATE TABLE group_messages_v2 (
                     id TEXT NOT NULL,
                     room_id TEXT NOT NULL,
                     sender_id TEXT NOT NULL,
                     sender_name TEXT,
                     content TEXT NOT NULL,
                     reply_to_id TEXT,
                     timestamp INTEGER NOT NULL,
                     PRIMARY KEY (room_id, id)
                 );
                 INSERT OR IGNORE INTO group_messages_v2(
                     id, room_id, sender_id, sender_name, content, reply_to_id, timestamp
                 )
                 SELECT id, room_id, sender_id, sender_name, content, reply_to_id, timestamp
                 FROM group_messages;
                 DROP TABLE group_messages;
                 ALTER TABLE group_messages_v2 RENAME TO group_messages;
                 CREATE INDEX IF NOT EXISTS idx_group_messages_room_ts
                     ON group_messages(room_id, timestamp);
                 COMMIT;",
            )?;
        }
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    }

    // ── Metadata ──────────────────────────────────────────────────────

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        let conn = self.lock();
        let val = conn
            .query_row(
                "SELECT value FROM app_meta WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(val)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO app_meta(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    // ── Contacts & Trust ──────────────────────────────────────────────

    pub fn list_contacts(&self) -> Result<Vec<Contact>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT node_id, display_name, added_at, last_seen, source, trust_state,
                    relay_url, relay_updated_at
             FROM contacts
             ORDER BY last_seen DESC, added_at DESC",
        )?;
        let contacts = stmt
            .query_map([], Self::row_to_contact)?
            .collect::<std::result::Result<_, _>>()?;
        Ok(contacts)
    }

    pub fn get_contact(&self, node_id: &str) -> Result<Option<Contact>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT node_id, display_name, added_at, last_seen, source, trust_state,
                        relay_url, relay_updated_at
                 FROM contacts WHERE node_id = ?1",
                params![node_id],
                Self::row_to_contact,
            )
            .optional()?)
    }

    fn row_to_contact(row: &rusqlite::Row<'_>) -> rusqlite::Result<Contact> {
        let source_str: String = row.get(4)?;
        let trust_str: String = row.get(5)?;
        Ok(Contact {
            node_id: row.get(0)?,
            display_name: row.get(1)?,
            added_at: row.get::<_, i64>(2)? as u64,
            last_seen: row.get::<_, i64>(3)? as u64,
            source: if source_str == "call" {
                ContactSource::Call
            } else {
                ContactSource::Manual
            },
            blocked: ContactTrust::from_str(&trust_str) == ContactTrust::Blocked,
            relay_url: row.get(6)?,
            relay_updated_at: row.get::<_, Option<i64>>(7)?.map(|v| v.max(0) as u64),
        })
    }

    pub fn upsert_contact(&self, contact: &Contact) -> Result<()> {
        let conn = self.lock();
        let source = match contact.source {
            ContactSource::Call => "call",
            ContactSource::Manual => "manual",
        };
        let trust = if contact.blocked {
            ContactTrust::Blocked.as_str()
        } else {
            ContactTrust::Trusted.as_str()
        };
        // A `None` relay keeps the stored one: renames and re-adds without a
        // relay must not forget where the contact lives.
        conn.execute(
            "INSERT INTO contacts(node_id, display_name, trust_state, added_at, last_seen, source,
                                  relay_url, relay_updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(node_id) DO UPDATE SET
               display_name = excluded.display_name,
               trust_state = excluded.trust_state,
               last_seen = MAX(contacts.last_seen, excluded.last_seen),
               relay_url = COALESCE(excluded.relay_url, contacts.relay_url),
               relay_updated_at = CASE WHEN excluded.relay_url IS NULL
                                       THEN contacts.relay_updated_at
                                       ELSE excluded.relay_updated_at END",
            params![
                contact.node_id,
                contact.display_name,
                trust,
                contact.added_at as i64,
                contact.last_seen as i64,
                source,
                contact.relay_url,
                contact.relay_updated_at.map(|t| t as i64),
            ],
        )?;
        // Promote any existing message requests from this peer when trusted.
        if !contact.blocked {
            conn.execute(
                "UPDATE dm_messages SET is_request = 0 WHERE peer_id = ?1",
                params![contact.node_id],
            )?;
        }
        Ok(())
    }

    pub fn rename_contact(&self, node_id: &str, display_name: &str) -> Result<bool> {
        let conn = self.lock();
        let updated = conn.execute(
            "UPDATE contacts SET display_name = ?1 WHERE node_id = ?2",
            params![display_name, node_id],
        )?;
        Ok(updated > 0)
    }

    pub fn set_contact_blocked(&self, node_id: &str, blocked: bool) -> Result<()> {
        let conn = self.lock();
        let trust = if blocked {
            ContactTrust::Blocked.as_str()
        } else {
            ContactTrust::Trusted.as_str()
        };
        let updated = conn.execute(
            "UPDATE contacts SET trust_state = ?1 WHERE node_id = ?2",
            params![trust, node_id],
        )?;
        if updated == 0 && blocked {
            let now = Self::now_ms() as i64;
            let short = &node_id[..node_id.len().min(12)];
            conn.execute(
                "INSERT INTO contacts(node_id, display_name, trust_state, added_at, last_seen, source)
                 VALUES (?1, ?2, 'blocked', ?3, ?3, 'manual')",
                params![node_id, short, now],
            )?;
        }
        Ok(())
    }

    pub fn remove_contact(&self, node_id: &str) -> Result<bool> {
        let conn = self.lock();
        let deleted = conn.execute("DELETE FROM contacts WHERE node_id = ?1", params![node_id])?;
        Ok(deleted > 0)
    }

    /// Sets (or with `None`, clears back to the default relay) where a
    /// contact is reachable. Returns whether the contact exists.
    pub fn update_contact_relay(&self, node_id: &str, relay_url: Option<&str>, updated_at: u64) -> Result<bool> {
        let conn = self.lock();
        let updated = conn.execute(
            "UPDATE contacts SET relay_url = ?1, relay_updated_at = ?2 WHERE node_id = ?3",
            params![relay_url, updated_at as i64, node_id],
        )?;
        Ok(updated > 0)
    }

    pub fn contact_relay_url(&self, node_id: &str) -> Result<Option<String>> {
        let conn = self.lock();
        let url: Option<Option<String>> = conn
            .query_row(
                "SELECT relay_url FROM contacts WHERE node_id = ?1",
                params![node_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(url.flatten())
    }

    pub fn get_contact_trust(&self, node_id: &str) -> Result<Option<ContactTrust>> {
        let conn = self.lock();
        let trust: Option<String> = conn
            .query_row(
                "SELECT trust_state FROM contacts WHERE node_id = ?1",
                params![node_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(trust.map(|t| ContactTrust::from_str(&t)))
    }

    // ── DM Persistence & Outbox ───────────────────────────────────────

    const DM_SELECT_COLS: &'static str =
        "id, peer_id, direction, kind, content,
         file_name, file_size, file_hash, local_path,
         status, fail_reason, timestamp, is_read, is_request,
         reply_to_id, reply_preview, voice_duration_ms";

    pub fn insert_dm_message(&self, msg: &StoredDmMessage) -> Result<bool> {
        let conn = self.lock();
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO dm_messages(
                id, peer_id, direction, kind, content,
                file_name, file_size, file_hash, local_path,
                status, fail_reason, timestamp, is_read, is_request,
                reply_to_id, reply_preview, voice_duration_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![
                msg.id,
                msg.peer_id,
                msg.direction,
                msg.kind,
                msg.content,
                msg.file_name,
                msg.file_size.map(|s| s as i64),
                msg.file_hash,
                msg.local_path,
                msg.status,
                msg.fail_reason,
                msg.timestamp as i64,
                if msg.is_read { 1 } else { 0 },
                if msg.is_request { 1 } else { 0 },
                msg.reply_to_id,
                msg.reply_preview,
                msg.voice_duration_ms.map(|d| d as i64),
            ],
        )?;
        Ok(inserted > 0)
    }

    /// Moves message `(peer_id, id)` to `status` only if it is currently in
    /// one of `from`. Scoped to `peer_id` so one peer cannot affect another's
    /// message with the same ID.
    pub fn transition_dm_status_for_peer(
        &self,
        peer_id: &str,
        id: &str,
        from: &[&str],
        status: &str,
        fail_reason: Option<&str>,
    ) -> Result<bool> {
        let conn = self.lock();
        let current: Option<String> = conn
            .query_row(
                "SELECT status FROM dm_messages WHERE peer_id = ?1 AND id = ?2",
                params![peer_id, id],
                |row| row.get(0),
            )
            .optional()?;
        match current {
            Some(current) if from.contains(&current.as_str()) && current != status => {
                conn.execute(
                    "UPDATE dm_messages SET status = ?1, fail_reason = ?2
                     WHERE peer_id = ?3 AND id = ?4",
                    params![status, fail_reason, peer_id, id],
                )?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// At startup: outgoing messages left `sending` by a crash/quit go back to
    /// the outbox, and transfers interrupted mid-download are marked offered/failed.
    pub fn recover_interrupted(&self) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE dm_messages SET status = 'queued'
             WHERE direction = 'out' AND kind IN ('text', 'file', 'voice') AND status = 'sending'",
            [],
        )?;
        conn.execute(
            "UPDATE dm_messages SET status = 'offered', fail_reason = 'interrupted'
             WHERE direction = 'in' AND kind = 'file' AND status = 'receiving'",
            [],
        )?;
        conn.execute(
            "UPDATE dm_messages SET status = 'failed', fail_reason = 'interrupted'
             WHERE direction = 'in' AND kind = 'voice' AND status = 'receiving'",
            [],
        )?;
        Ok(())
    }

    pub fn update_dm_file_saved_for_peer(
        &self,
        peer_id: &str,
        id: &str,
        local_path: &str,
    ) -> Result<bool> {
        let conn = self.lock();
        let updated = conn.execute(
            "UPDATE dm_messages
             SET local_path = ?1, status = 'completed', fail_reason = NULL
             WHERE peer_id = ?2 AND id = ?3 AND status = 'receiving'",
            params![local_path, peer_id, id],
        )?;
        Ok(updated > 0)
    }

    pub fn get_dm_message_for_peer(
        &self,
        peer_id: &str,
        id: &str,
    ) -> Result<Option<StoredDmMessage>> {
        let conn = self.lock();
        let sql = format!(
            "SELECT {} FROM dm_messages WHERE peer_id = ?1 AND id = ?2",
            Self::DM_SELECT_COLS
        );
        let msg = conn
            .query_row(&sql, params![peer_id, id], Self::row_to_dm_message)
            .optional()?;
        Ok(msg)
    }

    pub fn get_dm_message(&self, id: &str) -> Result<Option<StoredDmMessage>> {
        let conn = self.lock();
        let sql = format!(
            "SELECT {} FROM dm_messages WHERE id = ?1 LIMIT 1",
            Self::DM_SELECT_COLS
        );
        let msg = conn
            .query_row(&sql, params![id], Self::row_to_dm_message)
            .optional()?;
        Ok(msg)
    }

    pub fn list_dm_messages(
        &self,
        peer_id: &str,
        limit: usize,
        before_timestamp: Option<i64>,
        before_id: Option<&str>,
    ) -> Result<Vec<StoredDmMessage>> {
        let conn = self.lock();
        let mut messages = Vec::new();
        match (before_timestamp, before_id) {
            (Some(ts), Some(bid)) => {
                let sql = format!(
                    "SELECT {cols} FROM (
                         SELECT * FROM dm_messages
                         WHERE peer_id = ?1 AND (timestamp < ?2 OR (timestamp = ?2 AND id < ?3))
                         ORDER BY timestamp DESC, id DESC
                         LIMIT ?4
                     ) ORDER BY timestamp ASC, id ASC",
                    cols = Self::DM_SELECT_COLS
                );
                let mut stmt = conn.prepare(&sql)?;
                for row in stmt.query_map(params![peer_id, ts, bid, limit as i64], Self::row_to_dm_message)? {
                    messages.push(row?);
                }
            }
            (Some(ts), None) => {
                let sql = format!(
                    "SELECT {cols} FROM (
                         SELECT * FROM dm_messages
                         WHERE peer_id = ?1 AND timestamp < ?2
                         ORDER BY timestamp DESC, id DESC
                         LIMIT ?3
                     ) ORDER BY timestamp ASC, id ASC",
                    cols = Self::DM_SELECT_COLS
                );
                let mut stmt = conn.prepare(&sql)?;
                for row in stmt.query_map(params![peer_id, ts, limit as i64], Self::row_to_dm_message)? {
                    messages.push(row?);
                }
            }
            (None, _) => {
                let sql = format!(
                    "SELECT {cols} FROM (
                         SELECT * FROM dm_messages
                         WHERE peer_id = ?1
                         ORDER BY timestamp DESC, id DESC
                         LIMIT ?2
                     ) ORDER BY timestamp ASC, id ASC",
                    cols = Self::DM_SELECT_COLS
                );
                let mut stmt = conn.prepare(&sql)?;
                for row in stmt.query_map(params![peer_id, limit as i64], Self::row_to_dm_message)? {
                    messages.push(row?);
                }
            }
        }
        Ok(messages)
    }

    pub fn delete_dm_message(
        &self,
        peer_id: &str,
        message_id: &str,
    ) -> Result<Option<StoredDmMessage>> {
        let conn = self.lock();
        let sql = format!(
            "SELECT {} FROM dm_messages WHERE peer_id = ?1 AND id = ?2",
            Self::DM_SELECT_COLS
        );
        let existing = conn
            .query_row(&sql, params![peer_id, message_id], Self::row_to_dm_message)
            .optional()?;
        if existing.is_some() {
            conn.execute(
                "DELETE FROM dm_messages WHERE peer_id = ?1 AND id = ?2",
                params![peer_id, message_id],
            )?;
        }
        Ok(existing)
    }

    pub fn search_dm_messages(
        &self,
        query: &str,
        peer_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<StoredDmMessage>> {
        let escaped = query
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let pattern = format!("%{escaped}%");
        let conn = self.lock();
        let mut messages = Vec::new();
        if let Some(pid) = peer_id {
            let sql = format!(
                "SELECT {cols} FROM dm_messages
                 WHERE peer_id = ?1
                   AND (LOWER(content) LIKE LOWER(?2) ESCAPE '\\'
                        OR LOWER(COALESCE(file_name, '')) LIKE LOWER(?2) ESCAPE '\\')
                 ORDER BY timestamp DESC, id DESC
                 LIMIT ?3",
                cols = Self::DM_SELECT_COLS
            );
            let mut stmt = conn.prepare(&sql)?;
            for row in stmt.query_map(params![pid, pattern, limit as i64], Self::row_to_dm_message)? {
                messages.push(row?);
            }
        } else {
            let sql = format!(
                "SELECT {cols} FROM dm_messages
                 WHERE LOWER(content) LIKE LOWER(?1) ESCAPE '\\'
                    OR LOWER(COALESCE(file_name, '')) LIKE LOWER(?1) ESCAPE '\\'
                 ORDER BY timestamp DESC, id DESC
                 LIMIT ?2",
                cols = Self::DM_SELECT_COLS
            );
            let mut stmt = conn.prepare(&sql)?;
            for row in stmt.query_map(params![pattern, limit as i64], Self::row_to_dm_message)? {
                messages.push(row?);
            }
        }
        Ok(messages)
    }

    pub fn has_outgoing_blob_for_peer(&self, peer_id: &str) -> Result<bool> {
        let conn = self.lock();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM dm_messages
             WHERE peer_id = ?1
               AND direction = 'out'
               AND kind IN ('file', 'voice')
               AND file_hash IS NOT NULL
               AND status IN ('queued', 'sending', 'sent', 'offered', 'receiving')",
            params![peer_id],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    pub fn list_peer_media_refs(&self, peer_id: &str) -> Result<Vec<(Option<String>, Option<String>, String)>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT file_hash, local_path, kind FROM dm_messages
             WHERE peer_id = ?1 AND (file_hash IS NOT NULL OR kind = 'voice')",
        )?;
        let rows = stmt
            .query_map(params![peer_id], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn is_blob_hash_referenced(&self, hash: &str) -> Result<bool> {
        let conn = self.lock();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM dm_messages WHERE file_hash = ?1",
            params![hash],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    pub fn list_conversations(&self) -> Result<Vec<ConversationSummary>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT peer_id FROM dm_messages",
        )?;
        let peer_ids: Vec<String> = stmt
            .query_map([], |row| row.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let last_sql = format!(
            "SELECT {} FROM dm_messages
             WHERE peer_id = ?1
             ORDER BY timestamp DESC, id DESC
             LIMIT 1",
            Self::DM_SELECT_COLS
        );
        let mut summaries = Vec::with_capacity(peer_ids.len());
        for peer_id in peer_ids {
            let last_message = conn
                .query_row(&last_sql, params![&peer_id], Self::row_to_dm_message)
                .optional()?;

            let unread_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM dm_messages
                 WHERE peer_id = ?1 AND direction = 'in' AND is_read = 0",
                params![&peer_id],
                |row| row.get(0),
            )?;

            let is_request: i64 = conn.query_row(
                "SELECT COALESCE(MAX(is_request), 0) FROM dm_messages WHERE peer_id = ?1",
                params![&peer_id],
                |row| row.get(0),
            )?;

            summaries.push(ConversationSummary {
                peer_id,
                last_message,
                unread_count: unread_count.max(0) as u64,
                is_request: is_request != 0,
            });
        }

        summaries.sort_by(|a, b| {
            let ta = a.last_message.as_ref().map(|m| m.timestamp).unwrap_or(0);
            let tb = b.last_message.as_ref().map(|m| m.timestamp).unwrap_or(0);
            tb.cmp(&ta)
        });
        Ok(summaries)
    }

    pub fn mark_conversation_read(&self, peer_id: &str) -> Result<usize> {
        let conn = self.lock();
        let updated = conn.execute(
            "UPDATE dm_messages SET is_read = 1
             WHERE peer_id = ?1 AND direction = 'in' AND is_read = 0",
            params![peer_id],
        )?;
        Ok(updated)
    }

    pub fn list_pending_outbox(&self, peer_id: Option<&str>) -> Result<Vec<StoredDmMessage>> {
        let conn = self.lock();
        let mut messages = Vec::new();
        if let Some(pid) = peer_id {
            let sql = format!(
                "SELECT {} FROM dm_messages
                 WHERE peer_id = ?1 AND direction = 'out' AND kind IN ('text', 'file', 'voice')
                   AND status IN ('queued', 'failed')
                 ORDER BY timestamp ASC, id ASC",
                Self::DM_SELECT_COLS
            );
            let mut stmt = conn.prepare(&sql)?;
            for row in stmt.query_map(params![pid], Self::row_to_dm_message)? {
                messages.push(row?);
            }
        } else {
            let sql = format!(
                "SELECT {} FROM dm_messages
                 WHERE direction = 'out' AND kind IN ('text', 'file', 'voice')
                   AND status IN ('queued', 'failed')
                 ORDER BY timestamp ASC, id ASC",
                Self::DM_SELECT_COLS
            );
            let mut stmt = conn.prepare(&sql)?;
            for row in stmt.query_map([], Self::row_to_dm_message)? {
                messages.push(row?);
            }
        }
        Ok(messages)
    }

    pub fn delete_conversation(&self, peer_id: &str) -> Result<usize> {
        let conn = self.lock();
        let deleted = conn.execute(
            "DELETE FROM dm_messages WHERE peer_id = ?1",
            params![peer_id],
        )?;
        Ok(deleted)
    }

    fn row_to_dm_message(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredDmMessage> {
        Ok(StoredDmMessage {
            id: row.get(0)?,
            peer_id: row.get(1)?,
            direction: row.get(2)?,
            kind: row.get(3)?,
            content: row.get(4)?,
            file_name: row.get(5)?,
            file_size: row.get::<_, Option<i64>>(6)?.map(|v| v.max(0) as u64),
            file_hash: row.get(7)?,
            local_path: row.get(8)?,
            status: row.get(9)?,
            fail_reason: row.get(10)?,
            timestamp: row.get::<_, i64>(11)?.max(0) as u64,
            is_read: row.get::<_, i64>(12)? != 0,
            is_request: row.get::<_, i64>(13)? != 0,
            reply_to_id: row.get(14)?,
            reply_preview: row.get(15)?,
            voice_duration_ms: row.get::<_, Option<i64>>(16)?.map(|v| v.max(0) as u64),
        })
    }

    // ── Call History ──────────────────────────────────────────────────

    pub fn insert_call_history(&self, entry: &CallHistoryEntry) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT OR REPLACE INTO call_history(
                id, peer_id, direction, status, video, duration_secs, timestamp
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                entry.id,
                entry.peer_id,
                entry.direction,
                entry.status,
                if entry.video { 1 } else { 0 },
                entry.duration_secs as i64,
                entry.timestamp as i64,
            ],
        )?;
        Ok(())
    }

    pub fn list_call_history(
        &self,
        peer_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<CallHistoryEntry>> {
        let conn = self.lock();
        let mut out = Vec::new();
        if let Some(pid) = peer_id {
            let mut stmt = conn.prepare(
                "SELECT id, peer_id, direction, status, video, duration_secs, timestamp
                 FROM call_history
                 WHERE peer_id = ?1
                 ORDER BY timestamp DESC
                 LIMIT ?2",
            )?;
            for row in stmt.query_map(params![pid, limit as i64], Self::row_to_call_history)? {
                out.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, peer_id, direction, status, video, duration_secs, timestamp
                 FROM call_history
                 ORDER BY timestamp DESC
                 LIMIT ?1",
            )?;
            for row in stmt.query_map(params![limit as i64], Self::row_to_call_history)? {
                out.push(row?);
            }
        }
        Ok(out)
    }

    fn row_to_call_history(row: &rusqlite::Row<'_>) -> rusqlite::Result<CallHistoryEntry> {
        Ok(CallHistoryEntry {
            id: row.get(0)?,
            peer_id: row.get(1)?,
            direction: row.get(2)?,
            status: row.get(3)?,
            video: row.get::<_, i64>(4)? != 0,
            duration_secs: row.get::<_, i64>(5)?.max(0) as u64,
            timestamp: row.get::<_, i64>(6)?.max(0) as u64,
        })
    }

    // ── Group DMs ─────────────────────────────────────────────────────

    pub fn upsert_group_room(
        &self,
        id: &str,
        name: &str,
        created_by: &str,
        created_at: u64,
        updated_at: u64,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO group_rooms(id, name, created_by, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET
               name = excluded.name,
               updated_at = MAX(group_rooms.updated_at, excluded.updated_at)",
            params![id, name, created_by, created_at as i64, updated_at as i64],
        )?;
        Ok(())
    }

    pub fn add_group_member(
        &self,
        room_id: &str,
        peer_id: &str,
        display_name: Option<&str>,
        joined_at: u64,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO group_members(room_id, peer_id, display_name, joined_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(room_id, peer_id) DO UPDATE SET
               display_name = COALESCE(excluded.display_name, group_members.display_name)",
            params![room_id, peer_id, display_name, joined_at as i64],
        )?;
        Ok(())
    }

    pub fn remove_group_member(&self, room_id: &str, peer_id: &str) -> Result<bool> {
        let conn = self.lock();
        let deleted = conn.execute(
            "DELETE FROM group_members WHERE room_id = ?1 AND peer_id = ?2",
            params![room_id, peer_id],
        )?;
        Ok(deleted > 0)
    }

    pub fn list_group_members(&self, room_id: &str) -> Result<Vec<GroupMember>> {
        let conn = self.lock();
        Self::list_group_members_conn(&conn, room_id)
    }

    fn list_group_members_conn(conn: &Connection, room_id: &str) -> Result<Vec<GroupMember>> {
        let mut stmt = conn.prepare(
            "SELECT room_id, peer_id, display_name, joined_at
             FROM group_members
             WHERE room_id = ?1
             ORDER BY joined_at ASC, peer_id ASC",
        )?;
        let rows = stmt
            .query_map(params![room_id], |row| {
                Ok(GroupMember {
                    room_id: row.get(0)?,
                    peer_id: row.get(1)?,
                    display_name: row.get(2)?,
                    joined_at: row.get::<_, i64>(3)?.max(0) as u64,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn hydrate_group_room(
        conn: &Connection,
        id: String,
        name: String,
        created_by: String,
        created_at: u64,
        updated_at: u64,
    ) -> Result<GroupRoomSummary> {
        let members = Self::list_group_members_conn(conn, &id)?;
        let last_message = conn
            .query_row(
                "SELECT id, room_id, sender_id, sender_name, content, reply_to_id, timestamp
                 FROM group_messages
                 WHERE room_id = ?1
                 ORDER BY timestamp DESC, id DESC
                 LIMIT 1",
                params![&id],
                Self::row_to_group_message,
            )
            .optional()?;
        Ok(GroupRoomSummary {
            id,
            name,
            created_by,
            created_at,
            updated_at,
            members,
            last_message,
        })
    }

    pub fn get_group_room(&self, room_id: &str) -> Result<Option<GroupRoomSummary>> {
        let conn = self.lock();
        let room: Option<(String, String, String, u64, u64)> = conn
            .query_row(
                "SELECT id, name, created_by, created_at, updated_at
                 FROM group_rooms WHERE id = ?1",
                params![room_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get::<_, i64>(3)?.max(0) as u64,
                        row.get::<_, i64>(4)?.max(0) as u64,
                    ))
                },
            )
            .optional()?;
        let Some((id, name, created_by, created_at, updated_at)) = room else {
            return Ok(None);
        };
        Ok(Some(Self::hydrate_group_room(
            &conn,
            id,
            name,
            created_by,
            created_at,
            updated_at,
        )?))
    }

    pub fn list_group_rooms(&self) -> Result<Vec<GroupRoomSummary>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, name, created_by, created_at, updated_at
             FROM group_rooms
             ORDER BY updated_at DESC, created_at DESC",
        )?;
        let raw: Vec<(String, String, String, u64, u64)> = stmt
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get::<_, i64>(3)?.max(0) as u64,
                    row.get::<_, i64>(4)?.max(0) as u64,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut out = Vec::with_capacity(raw.len());
        for (id, name, created_by, created_at, updated_at) in raw {
            out.push(Self::hydrate_group_room(
                &conn,
                id,
                name,
                created_by,
                created_at,
                updated_at,
            )?);
        }
        Ok(out)
    }

    pub fn insert_group_message(&self, msg: &GroupMessage) -> Result<bool> {
        let conn = self.lock();
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO group_messages(
                id, room_id, sender_id, sender_name, content, reply_to_id, timestamp
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                msg.id,
                msg.room_id,
                msg.sender_id,
                msg.sender_name,
                msg.content,
                msg.reply_to_id,
                msg.timestamp as i64,
            ],
        )?;
        if inserted > 0 {
            conn.execute(
                "UPDATE group_rooms SET updated_at = MAX(updated_at, ?1) WHERE id = ?2",
                params![msg.timestamp as i64, msg.room_id],
            )?;
        }
        Ok(inserted > 0)
    }

    pub fn list_group_messages(
        &self,
        room_id: &str,
        limit: usize,
        before_timestamp: Option<i64>,
    ) -> Result<Vec<GroupMessage>> {
        let conn = self.lock();
        let mut out = Vec::new();
        if let Some(ts) = before_timestamp {
            let mut stmt = conn.prepare(
                "SELECT id, room_id, sender_id, sender_name, content, reply_to_id, timestamp
                 FROM (
                     SELECT * FROM group_messages
                     WHERE room_id = ?1 AND timestamp < ?2
                     ORDER BY timestamp DESC, id DESC
                     LIMIT ?3
                 ) ORDER BY timestamp ASC, id ASC",
            )?;
            for row in stmt.query_map(params![room_id, ts, limit as i64], Self::row_to_group_message)? {
                out.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, room_id, sender_id, sender_name, content, reply_to_id, timestamp
                 FROM (
                     SELECT * FROM group_messages
                     WHERE room_id = ?1
                     ORDER BY timestamp DESC, id DESC
                     LIMIT ?2
                 ) ORDER BY timestamp ASC, id ASC",
            )?;
            for row in stmt.query_map(params![room_id, limit as i64], Self::row_to_group_message)? {
                out.push(row?);
            }
        }
        Ok(out)
    }

    pub fn delete_group_room(&self, room_id: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute("DELETE FROM group_messages WHERE room_id = ?1", params![room_id])?;
        conn.execute("DELETE FROM group_members WHERE room_id = ?1", params![room_id])?;
        conn.execute("DELETE FROM group_rooms WHERE id = ?1", params![room_id])?;
        Ok(())
    }

    fn row_to_group_message(row: &rusqlite::Row<'_>) -> rusqlite::Result<GroupMessage> {
        Ok(GroupMessage {
            id: row.get(0)?,
            room_id: row.get(1)?,
            sender_id: row.get(2)?,
            sender_name: row.get(3)?,
            content: row.get(4)?,
            reply_to_id: row.get(5)?,
            timestamp: row.get::<_, i64>(6)?.max(0) as u64,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contacts_crud_trust_and_rename() {
        let db = Storage::open_in_memory().unwrap();
        let peer = "a".repeat(64);
        let contact = Contact {
            node_id: peer.clone(),
            display_name: "Alice".into(),
            added_at: 100,
            last_seen: 100,
            source: ContactSource::Manual,
            blocked: false,
            relay_url: None,
            relay_updated_at: None,
        };
        db.upsert_contact(&contact).unwrap();
        assert_eq!(db.get_contact_trust(&peer).unwrap(), Some(ContactTrust::Trusted));

        assert!(db.rename_contact(&peer, "Alice M.").unwrap());
        let list = db.list_contacts().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].display_name, "Alice M.");

        db.set_contact_blocked(&peer, true).unwrap();
        assert_eq!(db.get_contact_trust(&peer).unwrap(), Some(ContactTrust::Blocked));

        assert!(db.remove_contact(&peer).unwrap());
        assert_eq!(db.get_contact_trust(&peer).unwrap(), None);
    }

    #[test]
    fn dm_persistence_outbox_and_request_promotion() {
        let db = Storage::open_in_memory().unwrap();
        let peer = "b".repeat(64);

        let req = StoredDmMessage {
            id: "msg-1".into(),
            peer_id: peer.clone(),
            direction: "in".into(),
            kind: "text".into(),
            content: "hello".into(),
            file_name: None,
            file_size: None,
            file_hash: None,
            local_path: None,
            status: "delivered".into(),
            fail_reason: None,
            timestamp: 1000,
            is_read: false,
            is_request: true,
            reply_to_id: None,
            reply_preview: None,
            voice_duration_ms: None,
        };
        assert!(db.insert_dm_message(&req).unwrap());
        // Duplicate ID is ignored idempotently.
        assert!(!db.insert_dm_message(&req).unwrap());

        let convs = db.list_conversations().unwrap();
        assert_eq!(convs.len(), 1);
        assert!(convs[0].is_request);
        assert_eq!(convs[0].unread_count, 1);

        // Adding the peer as a trusted contact promotes message requests.
        db.upsert_contact(&Contact {
            node_id: peer.clone(),
            display_name: "Bob".into(),
            added_at: 2000,
            last_seen: 2000,
            source: ContactSource::Manual,
            blocked: false,
            relay_url: None,
            relay_updated_at: None,
        })
        .unwrap();
        let convs = db.list_conversations().unwrap();
        assert!(!convs[0].is_request);

        db.mark_conversation_read(&peer).unwrap();
        assert_eq!(db.list_conversations().unwrap()[0].unread_count, 0);

        // Durable outbox test.
        let out = StoredDmMessage {
            id: "msg-2".into(),
            peer_id: peer.clone(),
            direction: "out".into(),
            kind: "text".into(),
            content: "offline msg".into(),
            file_name: None,
            file_size: None,
            file_hash: None,
            local_path: None,
            status: "queued".into(),
            fail_reason: None,
            timestamp: 2000,
            is_read: true,
            is_request: false,
            reply_to_id: None,
            reply_preview: None,
            voice_duration_ms: None,
        };
        db.insert_dm_message(&out).unwrap();
        let pending = db.list_pending_outbox(Some(&peer)).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "msg-2");

        assert!(db
            .transition_dm_status_for_peer(&peer, "msg-2", &["queued"], "delivered", None)
            .unwrap());
        assert!(db.list_pending_outbox(Some(&peer)).unwrap().is_empty());
    }

    #[test]
    fn status_transitions_are_conditional_and_interrupted_sends_requeue() {
        let db = Storage::open_in_memory().unwrap();
        let peer = "c".repeat(64);
        let other_peer = "f".repeat(64);
        let msg = StoredDmMessage {
            id: "m".into(),
            peer_id: peer.clone(),
            direction: "out".into(),
            kind: "text".into(),
            content: "hi".into(),
            file_name: None,
            file_size: None,
            file_hash: None,
            local_path: None,
            status: "sending".into(),
            fail_reason: None,
            timestamp: 1,
            is_read: true,
            is_request: false,
            reply_to_id: None,
            reply_preview: None,
            voice_duration_ms: None,
        };
        db.insert_dm_message(&msg).unwrap();
        // Another peer cannot transition this peer's message.
        assert!(!db
            .transition_dm_status_for_peer(&other_peer, "m", &["sending"], "delivered", None)
            .unwrap());
        assert!(db
            .transition_dm_status_for_peer(&peer, "m", &["sending"], "delivered", None)
            .unwrap());
        // A late "sent" must not regress "delivered".
        assert!(!db
            .transition_dm_status_for_peer(&peer, "m", &["sending", "queued"], "sent", None)
            .unwrap());
        assert_eq!(db.get_dm_message_for_peer(&peer, "m").unwrap().unwrap().status, "delivered");
        assert!(!db
            .transition_dm_status_for_peer(&peer, "missing", &["sending"], "sent", None)
            .unwrap());

        db.insert_dm_message(&StoredDmMessage {
            id: "n".into(),
            ..msg.clone()
        })
        .unwrap();
        db.recover_interrupted().unwrap();
        assert_eq!(db.get_dm_message_for_peer(&peer, "n").unwrap().unwrap().status, "queued");
        assert_eq!(db.list_pending_outbox(Some(&peer)).unwrap().len(), 1);
    }

    #[test]
    fn contact_relay_migration_is_idempotent_and_relay_survives_upserts() {
        let conn = Connection::open_in_memory().unwrap();
        // A pre-relay contacts table with a row in it.
        conn.execute_batch(
            "CREATE TABLE contacts (
                node_id TEXT PRIMARY KEY, display_name TEXT NOT NULL,
                trust_state TEXT NOT NULL DEFAULT 'trusted', last_ticket TEXT,
                added_at INTEGER NOT NULL, last_seen INTEGER NOT NULL,
                source TEXT NOT NULL DEFAULT 'manual');
             INSERT INTO contacts(node_id, display_name, added_at, last_seen)
                VALUES ('old', 'Old', 1, 1);",
        )
        .unwrap();
        Storage::migrate_contact_relay_columns(&conn).unwrap();
        Storage::migrate_contact_relay_columns(&conn).unwrap();
        let db = Storage::init_connection(conn).unwrap();
        assert_eq!(db.list_contacts().unwrap()[0].relay_url, None);
        assert_eq!(db.contact_relay_url("old").unwrap(), None);

        let peer = "d".repeat(64);
        let mut contact = Contact {
            node_id: peer.clone(),
            display_name: "Dana".into(),
            added_at: 1,
            last_seen: 1,
            source: ContactSource::Manual,
            blocked: false,
            relay_url: Some("https://relay.example.com".into()),
            relay_updated_at: Some(5),
        };
        db.upsert_contact(&contact).unwrap();
        assert_eq!(db.contact_relay_url(&peer).unwrap().as_deref(), Some("https://relay.example.com"));

        // Re-adding without a relay, renaming and blocking keep it.
        contact.relay_url = None;
        contact.relay_updated_at = None;
        contact.display_name = "Dana B.".into();
        db.upsert_contact(&contact).unwrap();
        db.rename_contact(&peer, "D").unwrap();
        db.set_contact_blocked(&peer, true).unwrap();
        let stored = db.list_contacts().unwrap().into_iter().find(|c| c.node_id == peer).unwrap();
        assert_eq!(stored.relay_url.as_deref(), Some("https://relay.example.com"));
        assert_eq!(stored.relay_updated_at, Some(5));

        assert!(db.update_contact_relay(&peer, Some("https://other.example.com"), 9).unwrap());
        assert_eq!(db.contact_relay_url(&peer).unwrap().as_deref(), Some("https://other.example.com"));
        assert!(db.update_contact_relay(&peer, None, 10).unwrap());
        assert_eq!(db.contact_relay_url(&peer).unwrap(), None);
        assert!(!db.update_contact_relay("missing", Some("https://x.example.com"), 1).unwrap());
    }

    #[test]
    fn dm_composite_pk_migration_and_cross_peer_same_id() {
        let conn = Connection::open_in_memory().unwrap();
        // Legacy v0.15 schema with single-column PRIMARY KEY on id.
        conn.execute_batch(
            "CREATE TABLE dm_messages (
                id TEXT PRIMARY KEY,
                peer_id TEXT NOT NULL,
                direction TEXT NOT NULL,
                kind TEXT NOT NULL,
                content TEXT NOT NULL DEFAULT '',
                file_name TEXT,
                file_size INTEGER,
                file_hash TEXT,
                local_path TEXT,
                status TEXT NOT NULL,
                fail_reason TEXT,
                timestamp INTEGER NOT NULL,
                is_read INTEGER NOT NULL DEFAULT 0,
                is_request INTEGER NOT NULL DEFAULT 0
            );
            INSERT INTO dm_messages(id, peer_id, direction, kind, content, status, timestamp)
            VALUES ('shared-id', 'peer-a', 'in', 'text', 'from A', 'delivered', 100);",
        )
        .unwrap();
        let db = Storage::init_connection(conn).unwrap();
        // Peer B can now insert the exact same message ID without shadowing Peer A.
        let msg_b = StoredDmMessage {
            id: "shared-id".into(),
            peer_id: "peer-b".into(),
            direction: "in".into(),
            kind: "text".into(),
            content: "from B".into(),
            file_name: None,
            file_size: None,
            file_hash: None,
            local_path: None,
            status: "delivered".into(),
            fail_reason: None,
            timestamp: 200,
            is_read: false,
            is_request: false,
            reply_to_id: Some("orig".into()),
            reply_preview: Some("preview".into()),
            voice_duration_ms: None,
        };
        assert!(db.insert_dm_message(&msg_b).unwrap());
        assert!(!db.insert_dm_message(&msg_b).unwrap());
        assert_eq!(
            db.get_dm_message_for_peer("peer-a", "shared-id").unwrap().unwrap().content,
            "from A"
        );
        assert_eq!(
            db.get_dm_message_for_peer("peer-b", "shared-id").unwrap().unwrap().content,
            "from B"
        );
    }

    #[test]
    fn dm_pagination_delete_and_search() {
        let db = Storage::open_in_memory().unwrap();
        let peer = "e".repeat(64);
        for i in 1..=5u64 {
            db.insert_dm_message(&StoredDmMessage {
                id: format!("m-{i}"),
                peer_id: peer.clone(),
                direction: "in".into(),
                kind: "text".into(),
                content: if i == 3 { "Hello 100% Rust_World".into() } else { format!("msg {i}") },
                file_name: None,
                file_size: None,
                file_hash: None,
                local_path: None,
                status: "delivered".into(),
                fail_reason: None,
                timestamp: i * 100,
                is_read: false,
                is_request: false,
                reply_to_id: None,
                reply_preview: None,
                voice_duration_ms: None,
            })
            .unwrap();
        }
        let page1 = db.list_dm_messages(&peer, 2, None, None).unwrap();
        assert_eq!(page1.len(), 2);
        assert_eq!(page1[0].id, "m-4");
        assert_eq!(page1[1].id, "m-5");

        let page2 = db
            .list_dm_messages(&peer, 2, Some(page1[0].timestamp as i64), Some(&page1[0].id))
            .unwrap();
        assert_eq!(page2.len(), 2);
        assert_eq!(page2[0].id, "m-2");
        assert_eq!(page2[1].id, "m-3");

        let found = db.search_dm_messages("100% rust_w", Some(&peer), 10).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "m-3");

        let deleted = db.delete_dm_message(&peer, "m-3").unwrap();
        assert!(deleted.is_some());
        assert!(db.search_dm_messages("100% rust_w", Some(&peer), 10).unwrap().is_empty());
    }

    #[test]
    fn call_history_and_group_rooms_crud() {
        let db = Storage::open_in_memory().unwrap();
        let entry = CallHistoryEntry {
            id: "c-1".into(),
            peer_id: "peer-1".into(),
            direction: "in".into(),
            status: "missed".into(),
            video: true,
            duration_secs: 0,
            timestamp: 5000,
        };
        db.insert_call_history(&entry).unwrap();
        let hist = db.list_call_history(Some("peer-1"), 10).unwrap();
        assert_eq!(hist, vec![entry]);

        db.upsert_group_room("r-1", "Team", "me", 100, 100).unwrap();
        db.add_group_member("r-1", "me", Some("Me"), 100).unwrap();
        db.add_group_member("r-1", "peer-1", Some("Alice"), 101).unwrap();
        let msg = GroupMessage {
            id: "gm-1".into(),
            room_id: "r-1".into(),
            sender_id: "me".into(),
            sender_name: Some("Me".into()),
            content: "Hello team!".into(),
            reply_to_id: None,
            timestamp: 200,
        };
        assert!(db.insert_group_message(&msg).unwrap());
        let rooms = db.list_group_rooms().unwrap();
        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms[0].members.len(), 2);
        assert_eq!(rooms[0].last_message.as_ref().unwrap().content, "Hello team!");
        assert_eq!(db.list_group_messages("r-1", 10, None).unwrap().len(), 1);
        assert!(db.remove_group_member("r-1", "peer-1").unwrap());
        assert_eq!(db.list_group_members("r-1").unwrap().len(), 1);
        db.delete_group_room("r-1").unwrap();
        assert!(db.list_group_rooms().unwrap().is_empty());
    }

    #[test]
    fn group_messages_composite_pk_migration_and_cross_room_same_id() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE group_rooms (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                created_by TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
             );
             CREATE TABLE group_messages (
                id TEXT PRIMARY KEY,
                room_id TEXT NOT NULL,
                sender_id TEXT NOT NULL,
                sender_name TEXT,
                content TEXT NOT NULL,
                reply_to_id TEXT,
                timestamp INTEGER NOT NULL
             );
             INSERT INTO group_rooms(id, name, created_by, created_at, updated_at)
             VALUES ('room-a', 'A', 'me', 1, 1), ('room-b', 'B', 'me', 1, 1);
             INSERT INTO group_messages(id, room_id, sender_id, content, timestamp)
             VALUES ('same-id', 'room-a', 'peer-1', 'hello A', 100);",
        )
        .unwrap();
        let db = Storage::init_connection(conn).unwrap();
        // Idempotent second run.
        Storage::migrate_group_messages_schema(&db.lock()).unwrap();

        let msg_b = GroupMessage {
            id: "same-id".into(),
            room_id: "room-b".into(),
            sender_id: "peer-2".into(),
            sender_name: None,
            content: "hello B".into(),
            reply_to_id: None,
            timestamp: 200,
        };
        assert!(db.insert_group_message(&msg_b).unwrap());
        assert!(!db.insert_group_message(&msg_b).unwrap());
        assert_eq!(db.list_group_messages("room-a", 10, None).unwrap()[0].content, "hello A");
        assert_eq!(db.list_group_messages("room-b", 10, None).unwrap()[0].content, "hello B");
    }

    #[test]
    fn file_saved_requires_receiving_and_outgoing_blob_includes_sent() {
        let db = Storage::open_in_memory().unwrap();
        let peer = "a".repeat(64);
        let row = StoredDmMessage {
            id: "f-1".into(),
            peer_id: peer.clone(),
            direction: "in".into(),
            kind: "file".into(),
            content: String::new(),
            file_name: Some("a.bin".into()),
            file_size: Some(10),
            file_hash: Some("ab".repeat(32)),
            local_path: None,
            status: "receiving".into(),
            fail_reason: None,
            timestamp: 10,
            is_read: false,
            is_request: false,
            reply_to_id: None,
            reply_preview: None,
            voice_duration_ms: None,
        };
        db.insert_dm_message(&row).unwrap();
        // Transition to failed first (simulating cancel): save must not succeed.
        assert!(db
            .transition_dm_status_for_peer(&peer, "f-1", &["receiving"], "failed", Some("cancelled"))
            .unwrap());
        assert!(!db
            .update_dm_file_saved_for_peer(&peer, "f-1", "/tmp/a.bin")
            .unwrap());

        // Move back to receiving -> save succeeds once, then returns false on replay.
        assert!(db
            .transition_dm_status_for_peer(&peer, "f-1", &["failed"], "receiving", None)
            .unwrap());
        assert!(db
            .update_dm_file_saved_for_peer(&peer, "f-1", "/tmp/a.bin")
            .unwrap());
        assert!(!db
            .update_dm_file_saved_for_peer(&peer, "f-1", "/tmp/a.bin")
            .unwrap());

        // Outgoing voice note in `sent` status authorizes blob pull.
        let out_voice = StoredDmMessage {
            id: "v-1".into(),
            peer_id: peer.clone(),
            direction: "out".into(),
            kind: "voice".into(),
            content: String::new(),
            file_name: Some("audio/webm".into()),
            file_size: Some(123),
            file_hash: Some("cd".repeat(32)),
            local_path: None,
            status: "sent".into(),
            fail_reason: None,
            timestamp: 20,
            is_read: true,
            is_request: false,
            reply_to_id: None,
            reply_preview: None,
            voice_duration_ms: Some(1000),
        };
        db.insert_dm_message(&out_voice).unwrap();
        assert!(db.has_outgoing_blob_for_peer(&peer).unwrap());
    }
}
