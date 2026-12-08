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
    pub kind: String,      // "text" | "file"
    pub content: String,
    pub file_name: Option<String>,
    pub file_size: Option<u64>,
    pub file_hash: Option<String>,
    pub local_path: Option<String>,
    pub status: String, // "queued" | "sending" | "sent" | "delivered" | "failed" | "offered" | "receiving" | "completed" | "rejected"
    pub fail_reason: Option<String>,
    pub timestamp: u64,
    pub is_read: bool,
    pub is_request: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSummary {
    pub peer_id: String,
    pub last_message: Option<StoredDmMessage>,
    pub unread_count: u64,
    pub is_request: bool,
}

#[derive(Clone)]
pub struct Storage {
    conn: Arc<Mutex<Connection>>,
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

            CREATE INDEX IF NOT EXISTS idx_dm_messages_peer_ts
                ON dm_messages(peer_id, timestamp);
            CREATE INDEX IF NOT EXISTS idx_dm_messages_status
                ON dm_messages(status, direction);
            ",
        )?;
        Self::migrate_contact_relay_columns(&conn)?;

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

    #[allow(dead_code)]
    pub fn delete_meta(&self, key: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute("DELETE FROM app_meta WHERE key = ?1", params![key])?;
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

    #[cfg(desktop)]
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

    #[allow(dead_code)]
    pub fn save_peer_ticket(&self, node_id: &str, ticket: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE contacts SET last_ticket = ?1, last_seen = ?2 WHERE node_id = ?3",
            params![ticket, Self::now_ms() as i64, node_id],
        )?;
        Ok(())
    }

    // ── DM Persistence & Outbox ───────────────────────────────────────

    pub fn insert_dm_message(&self, msg: &StoredDmMessage) -> Result<bool> {
        let conn = self.lock();
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO dm_messages(
                id, peer_id, direction, kind, content,
                file_name, file_size, file_hash, local_path,
                status, fail_reason, timestamp, is_read, is_request
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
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
            ],
        )?;
        Ok(inserted > 0)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn update_dm_status(
        &self,
        id: &str,
        status: &str,
        fail_reason: Option<&str>,
    ) -> Result<bool> {
        let conn = self.lock();
        let updated = conn.execute(
            "UPDATE dm_messages SET status = ?1, fail_reason = ?2 WHERE id = ?3",
            params![status, fail_reason, id],
        )?;
        Ok(updated > 0)
    }

    /// Moves message `id` to `status` only if it is currently in one of
    /// `from` — e.g. a late "sent" must not overwrite an Ack's "delivered".
    /// Returns whether it changed.
    pub fn transition_dm_status(
        &self,
        id: &str,
        from: &[&str],
        status: &str,
        fail_reason: Option<&str>,
    ) -> Result<bool> {
        let conn = self.lock();
        let current: Option<String> = conn
            .query_row(
                "SELECT status FROM dm_messages WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        match current {
            Some(current) if from.contains(&current.as_str()) && current != status => {
                conn.execute(
                    "UPDATE dm_messages SET status = ?1, fail_reason = ?2 WHERE id = ?3",
                    params![status, fail_reason, id],
                )?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// At startup: outgoing texts left `sending` by a crash/quit go back to
    /// the outbox, and transfers interrupted mid-download are marked failed.
    pub fn recover_interrupted(&self) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE dm_messages SET status = 'queued'
             WHERE direction = 'out' AND kind = 'text' AND status = 'sending'",
            [],
        )?;
        conn.execute(
            "UPDATE dm_messages SET status = 'offered', fail_reason = 'interrupted'
             WHERE direction = 'in' AND kind = 'file' AND status = 'receiving'",
            [],
        )?;
        Ok(())
    }

    pub fn update_dm_file_saved(&self, id: &str, local_path: &str) -> Result<bool> {
        let conn = self.lock();
        let updated = conn.execute(
            "UPDATE dm_messages
             SET local_path = ?1, status = 'completed', fail_reason = NULL
             WHERE id = ?2",
            params![local_path, id],
        )?;
        Ok(updated > 0)
    }

    pub fn get_dm_message(&self, id: &str) -> Result<Option<StoredDmMessage>> {
        let conn = self.lock();
        let msg = conn
            .query_row(
                "SELECT id, peer_id, direction, kind, content,
                        file_name, file_size, file_hash, local_path,
                        status, fail_reason, timestamp, is_read, is_request
                 FROM dm_messages WHERE id = ?1",
                params![id],
                Self::row_to_dm_message,
            )
            .optional()?;
        Ok(msg)
    }

    pub fn list_dm_messages(&self, peer_id: &str, limit: usize) -> Result<Vec<StoredDmMessage>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, peer_id, direction, kind, content,
                    file_name, file_size, file_hash, local_path,
                    status, fail_reason, timestamp, is_read, is_request
             FROM (
                 SELECT * FROM dm_messages
                 WHERE peer_id = ?1
                 ORDER BY timestamp DESC
                 LIMIT ?2
             )
             ORDER BY timestamp ASC",
        )?;
        let rows = stmt.query_map(params![peer_id, limit as i64], Self::row_to_dm_message)?;
        let mut messages = Vec::new();
        for row in rows {
            messages.push(row?);
        }
        Ok(messages)
    }

    pub fn list_conversations(&self) -> Result<Vec<ConversationSummary>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT peer_id FROM dm_messages",
        )?;
        let peer_ids: Vec<String> = stmt
            .query_map([], |row| row.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut summaries = Vec::with_capacity(peer_ids.len());
        for peer_id in peer_ids {
            let last_message = conn
                .query_row(
                    "SELECT id, peer_id, direction, kind, content,
                            file_name, file_size, file_hash, local_path,
                            status, fail_reason, timestamp, is_read, is_request
                     FROM dm_messages
                     WHERE peer_id = ?1
                     ORDER BY timestamp DESC
                     LIMIT 1",
                    params![&peer_id],
                    Self::row_to_dm_message,
                )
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
            let mut stmt = conn.prepare(
                "SELECT id, peer_id, direction, kind, content,
                        file_name, file_size, file_hash, local_path,
                        status, fail_reason, timestamp, is_read, is_request
                 FROM dm_messages
                 WHERE peer_id = ?1 AND direction = 'out' AND kind = 'text'
                   AND status IN ('queued', 'failed')
                 ORDER BY timestamp ASC",
            )?;
            for row in stmt.query_map(params![pid], Self::row_to_dm_message)? {
                messages.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, peer_id, direction, kind, content,
                        file_name, file_size, file_hash, local_path,
                        status, fail_reason, timestamp, is_read, is_request
                 FROM dm_messages
                 WHERE direction = 'out' AND kind = 'text'
                   AND status IN ('queued', 'failed')
                 ORDER BY timestamp ASC",
            )?;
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
        };
        db.insert_dm_message(&out).unwrap();
        let pending = db.list_pending_outbox(Some(&peer)).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "msg-2");

        db.update_dm_status("msg-2", "delivered", None).unwrap();
        assert!(db.list_pending_outbox(Some(&peer)).unwrap().is_empty());
    }

    #[test]
    fn status_transitions_are_conditional_and_interrupted_sends_requeue() {
        let db = Storage::open_in_memory().unwrap();
        let peer = "c".repeat(64);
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
        };
        db.insert_dm_message(&msg).unwrap();
        assert!(db.transition_dm_status("m", &["sending"], "delivered", None).unwrap());
        // A late "sent" must not regress "delivered".
        assert!(!db.transition_dm_status("m", &["sending", "queued"], "sent", None).unwrap());
        assert_eq!(db.get_dm_message("m").unwrap().unwrap().status, "delivered");
        assert!(!db.transition_dm_status("missing", &["sending"], "sent", None).unwrap());

        db.insert_dm_message(&StoredDmMessage {
            id: "n".into(),
            ..msg.clone()
        })
        .unwrap();
        db.recover_interrupted().unwrap();
        assert_eq!(db.get_dm_message("n").unwrap().unwrap().status, "queued");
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
}
