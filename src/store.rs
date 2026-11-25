//! SQLite store: messages from every provider, one read cursor per client, and key/value state.

use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use tokio::sync::watch;

/// Incoming text longer than this (in bytes) is truncated.
pub const MAX_INBOUND_BYTES: usize = 16 * 1024;
const TRUNCATED_SUFFIX: &str = " [truncated by hyperwave]";

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("could not create the data folder: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// A message from the owner, as clients see it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InboundMessage {
    pub id: i64,
    pub at: String,
    pub provider: String,
    pub text: String,
}

/// A message in either direction, for `history`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HistoryEntry {
    pub id: i64,
    pub at: String,
    pub provider: String,
    /// `in` (from the owner) or `out` (from a client).
    pub direction: String,
    pub text: String,
    /// The client that sent an `out` message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Peek {
    pub unread: u64,
    pub latest_at: Option<String>,
}

#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

struct Inner {
    conn: Mutex<Connection>,
    notify: watch::Sender<i64>,
}

pub fn now_rfc3339() -> String {
    format_time(Utc::now())
}

pub fn format_time(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.busy_timeout(Duration::from_secs(5))?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS messages (
                 id INTEGER PRIMARY KEY,
                 provider TEXT NOT NULL,
                 external_id TEXT NULL,
                 direction TEXT NOT NULL CHECK(direction IN ('in','out')),
                 text TEXT NOT NULL,
                 sent_at TEXT NOT NULL,
                 client TEXT NULL,
                 UNIQUE(provider, external_id)
             );
             CREATE TABLE IF NOT EXISTS cursors (
                 client TEXT PRIMARY KEY,
                 last_read_id INTEGER NOT NULL DEFAULT 0,
                 updated_at TEXT
             );
             CREATE TABLE IF NOT EXISTS state (key TEXT PRIMARY KEY, value TEXT);",
        )?;
        let latest: i64 = conn.query_row("SELECT COALESCE(MAX(id), 0) FROM messages", [], |r| {
            r.get(0)
        })?;
        let (notify, _) = watch::channel(latest);
        Ok(Self {
            inner: Arc::new(Inner {
                conn: Mutex::new(conn),
                notify,
            }),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.inner.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Stores a message from the owner. Returns `None` when `(provider, external_id)` was already
    /// stored, so a replayed batch never creates duplicates.
    pub fn insert_inbound(
        &self,
        provider: &str,
        external_id: &str,
        text: &str,
        sent_at: DateTime<Utc>,
    ) -> Result<Option<i64>> {
        let text = truncate(text, MAX_INBOUND_BYTES);
        let id = {
            let conn = self.conn();
            let changed = conn.execute(
                "INSERT OR IGNORE INTO messages(provider, external_id, direction, text, sent_at)
                 VALUES (?1, ?2, 'in', ?3, ?4)",
                params![provider, external_id, text, format_time(sent_at)],
            )?;
            if changed == 0 {
                return Ok(None);
            }
            conn.last_insert_rowid()
        };
        self.inner.notify.send_replace(id);
        Ok(Some(id))
    }

    /// Records a message a client sent to the owner.
    pub fn insert_outbound(&self, provider: &str, client: &str, text: &str) -> Result<i64> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO messages(provider, direction, text, sent_at, client)
             VALUES (?1, 'out', ?2, ?3, ?4)",
            params![provider, text, now_rfc3339(), client],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Creates the client's cursor at the latest message if it does not exist yet.
    fn ensure_cursor(conn: &Connection, client: &str) -> Result<i64> {
        conn.execute(
            "INSERT OR IGNORE INTO cursors(client, last_read_id, updated_at)
             VALUES (?1, (SELECT COALESCE(MAX(id), 0) FROM messages), ?2)",
            params![client, now_rfc3339()],
        )?;
        Ok(conn.query_row(
            "SELECT last_read_id FROM cursors WHERE client = ?1",
            [client],
            |r| r.get(0),
        )?)
    }

    /// Registers a client so it starts receiving messages from now on.
    pub fn register_client(&self, client: &str) -> Result<()> {
        Self::ensure_cursor(&self.conn(), client).map(|_| ())
    }

    fn select_unread(
        conn: &Connection,
        cursor: i64,
        limit: usize,
        max_chars: Option<usize>,
    ) -> Result<Vec<InboundMessage>> {
        let mut stmt = conn.prepare_cached(
            "SELECT id, sent_at, provider, text FROM messages
             WHERE direction = 'in' AND id > ?1 ORDER BY id LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![cursor, limit as i64], |r| {
            Ok(InboundMessage {
                id: r.get(0)?,
                at: r.get(1)?,
                provider: r.get(2)?,
                text: r.get(3)?,
            })
        })?;
        let mut out = Vec::new();
        let mut used = 0usize;
        for row in rows {
            let msg = row?;
            let len = msg.text.chars().count();
            if let Some(max) = max_chars
                && !out.is_empty()
                && used + len > max
            {
                break;
            }
            used += len;
            out.push(msg);
        }
        Ok(out)
    }

    /// The caller's unread messages, oldest first, without moving the cursor.
    pub fn unread(&self, client: &str, limit: usize) -> Result<Vec<InboundMessage>> {
        let conn = self.conn();
        let cursor = Self::ensure_cursor(&conn, client)?;
        Self::select_unread(&conn, cursor, limit, None)
    }

    /// The caller's unread messages, oldest first, moving the cursor past them. With `max_chars`,
    /// stops before the message that would exceed the budget (always returns at least one).
    pub fn read(
        &self,
        client: &str,
        limit: usize,
        max_chars: Option<usize>,
    ) -> Result<Vec<InboundMessage>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let cursor = Self::ensure_cursor(&tx, client)?;
        let messages = Self::select_unread(&tx, cursor, limit, max_chars)?;
        if let Some(last) = messages.last() {
            tx.execute(
                "UPDATE cursors SET last_read_id = ?2, updated_at = ?3 WHERE client = ?1",
                params![client, last.id, now_rfc3339()],
            )?;
        }
        tx.commit()?;
        Ok(messages)
    }

    pub fn peek(&self, client: &str) -> Result<Peek> {
        let conn = self.conn();
        let cursor = Self::ensure_cursor(&conn, client)?;
        let (unread, latest_at): (i64, Option<String>) = conn.query_row(
            "SELECT COUNT(*), MAX(sent_at) FROM messages WHERE direction = 'in' AND id > ?1",
            [cursor],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(Peek {
            unread: unread as u64,
            latest_at,
        })
    }

    /// Recent messages in both directions, oldest first, without moving any cursor.
    pub fn history(&self, limit: usize, before_id: Option<i64>) -> Result<Vec<HistoryEntry>> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(
            "SELECT id, sent_at, provider, direction, text, client FROM messages
             WHERE id < ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![before_id.unwrap_or(i64::MAX), limit as i64], |r| {
            Ok(HistoryEntry {
                id: r.get(0)?,
                at: r.get(1)?,
                provider: r.get(2)?,
                direction: r.get(3)?,
                text: r.get(4)?,
                client: r.get(5)?,
            })
        })?;
        let mut out = rows.collect::<std::result::Result<Vec<_>, _>>()?;
        out.reverse();
        Ok(out)
    }

    /// The provider the owner last wrote from.
    pub fn last_inbound_provider(&self) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT provider FROM messages WHERE direction = 'in' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn message_count(&self) -> Result<u64> {
        let n: i64 = self
            .conn()
            .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?;
        Ok(n as u64)
    }

    pub fn get_state(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row("SELECT value FROM state WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn set_state(&self, key: &str, value: &str) -> Result<()> {
        self.conn().execute(
            "INSERT INTO state(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn delete_state(&self, key: &str) -> Result<()> {
        self.conn()
            .execute("DELETE FROM state WHERE key = ?1", [key])?;
        Ok(())
    }

    /// Waits until `client` has an unread message (returns `true`) or `timeout` passes (`false`).
    /// Does not move the cursor. Wakes on the store's new-message event, not on a polling interval.
    pub async fn wait_unread(&self, client: &str, timeout: Duration) -> Result<bool> {
        let mut rx = self.inner.notify.subscribe();
        if self.peek(client)?.unread > 0 {
            return Ok(true);
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match tokio::time::timeout_at(deadline, rx.changed()).await {
                Ok(Ok(())) => {
                    if self.peek(client)?.unread > 0 {
                        return Ok(true);
                    }
                }
                Ok(Err(_)) | Err(_) => return Ok(false),
            }
        }
    }
}

fn truncate(text: &str, max_bytes: usize) -> std::borrow::Cow<'_, str> {
    if text.len() <= max_bytes {
        return text.into();
    }
    let mut end = max_bytes - TRUNCATED_SUFFIX.len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", &text[..end], TRUNCATED_SUFFIX).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        Store::open_in_memory().unwrap()
    }

    fn add(s: &Store, ext: &str, text: &str) -> Option<i64> {
        s.insert_inbound("fake", ext, text, Utc::now()).unwrap()
    }

    #[test]
    fn duplicates_are_ignored() {
        let s = store();
        assert!(add(&s, "1", "a").is_some());
        assert!(add(&s, "1", "a").is_none());
        assert_eq!(s.message_count().unwrap(), 1);
    }

    #[test]
    fn each_client_reads_every_message_once() {
        let s = store();
        s.register_client("a").unwrap();
        s.register_client("b").unwrap();
        add(&s, "1", "one");
        add(&s, "2", "two");
        assert_eq!(s.read("a", 20, None).unwrap().len(), 2);
        assert_eq!(s.read("a", 20, None).unwrap().len(), 0);
        assert_eq!(s.peek("b").unwrap().unread, 2);
        assert_eq!(s.read("b", 20, None).unwrap().len(), 2);
    }

    #[test]
    fn new_client_starts_at_latest() {
        let s = store();
        add(&s, "1", "old");
        assert_eq!(s.peek("new").unwrap().unread, 0);
        add(&s, "2", "fresh");
        let msgs = s.read("new", 20, None).unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].text, "fresh");
    }

    #[test]
    fn unread_does_not_consume() {
        let s = store();
        s.register_client("a").unwrap();
        add(&s, "1", "x");
        assert_eq!(s.unread("a", 20).unwrap().len(), 1);
        assert_eq!(s.peek("a").unwrap().unread, 1);
    }

    #[test]
    fn read_respects_char_budget() {
        let s = store();
        s.register_client("a").unwrap();
        add(&s, "1", &"x".repeat(60));
        add(&s, "2", &"y".repeat(60));
        assert_eq!(s.read("a", 20, Some(100)).unwrap().len(), 1);
        assert_eq!(s.read("a", 20, Some(100)).unwrap().len(), 1);
    }

    #[test]
    fn long_text_is_truncated() {
        let s = store();
        s.register_client("a").unwrap();
        add(&s, "1", &"é".repeat(20_000));
        let m = &s.read("a", 1, None).unwrap()[0];
        assert!(m.text.len() <= MAX_INBOUND_BYTES);
        assert!(m.text.ends_with(TRUNCATED_SUFFIX));
    }

    #[test]
    fn history_is_both_ways_oldest_first() {
        let s = store();
        add(&s, "1", "hi");
        s.insert_outbound("fake", "cli", "hello").unwrap();
        let h = s.history(10, None).unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].direction, "in");
        assert_eq!(h[1].client.as_deref(), Some("cli"));
        assert_eq!(s.history(10, Some(h[1].id)).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn wait_resolves_on_store_event() {
        let s = store();
        s.register_client("a").unwrap();
        let s2 = s.clone();
        let waiter =
            tokio::spawn(async move { s2.wait_unread("a", Duration::from_secs(300)).await });
        tokio::task::yield_now().await;
        add(&s, "1", "ping");
        assert!(waiter.await.unwrap().unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn wait_times_out_empty() {
        let s = store();
        s.register_client("a").unwrap();
        let s2 = s.clone();
        let waiter =
            tokio::spawn(async move { s2.wait_unread("a", Duration::from_secs(50)).await });
        tokio::time::advance(Duration::from_secs(51)).await;
        assert!(!waiter.await.unwrap().unwrap());
    }
}
