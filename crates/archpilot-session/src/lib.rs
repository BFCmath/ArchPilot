#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use archpilot_core::{ConversationSelection, stable_id};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};

#[derive(Debug, Clone)]
pub struct SessionRecord {
    pub id: String,
    pub repository_id: String,
    pub repository_root: String,
    pub title: String,
    pub model: Option<String>,
    pub selection: ConversationSelection,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct MessageRecord {
    pub id: i64,
    pub session_id: String,
    pub role: String,
    pub content: String,
    pub status: String,
    pub created_at: DateTime<Utc>,
}

pub struct SessionStore {
    connection: Connection,
    path: PathBuf,
}

impl SessionStore {
    pub fn open_default() -> Result<Self> {
        let state = dirs::state_dir()
            .or_else(dirs::data_local_dir)
            .context("could not determine an XDG state directory")?
            .join("archpilot");
        std::fs::create_dir_all(&state).context("create ArchPilot state directory")?;
        Self::open(state.join("archpilot.db"))
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).context("create session database parent")?;
        }
        let connection = Connection::open(&path).context("open session database")?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA foreign_keys=ON;
             PRAGMA busy_timeout=5000;
             CREATE TABLE IF NOT EXISTS schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS repositories (
                id TEXT PRIMARY KEY,
                root TEXT NOT NULL UNIQUE,
                last_seen_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                repository_id TEXT NOT NULL REFERENCES repositories(id),
                title TEXT NOT NULL,
                model TEXT,
                selection_json TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                role TEXT NOT NULL CHECK(role IN ('user','assistant','system','tool')),
                content TEXT NOT NULL,
                status TEXT NOT NULL CHECK(status IN ('queued','streaming','complete','cancelled','error')),
                created_at TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS messages_session_order ON messages(session_id, id);
             CREATE TABLE IF NOT EXISTS reports (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                kind TEXT NOT NULL,
                snapshot_id TEXT NOT NULL,
                body_json TEXT NOT NULL,
                created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS ui_preferences (
                key TEXT PRIMARY KEY,
                value_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
             );
             INSERT OR IGNORE INTO schema_migrations VALUES (1, datetime('now'));
             INSERT OR IGNORE INTO schema_migrations VALUES (2, datetime('now'));",
        )?;
        Ok(Self { connection, path })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn create_session(
        &self,
        repository_id: &str,
        root: &Path,
        model: Option<&str>,
    ) -> Result<SessionRecord> {
        let now = Utc::now();
        let root = root.to_string_lossy().to_string();
        self.connection.execute(
            "INSERT INTO repositories(id, root, last_seen_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET root=excluded.root, last_seen_at=excluded.last_seen_at",
            params![repository_id, root, now.to_rfc3339()],
        )?;
        let id = stable_id(
            "session",
            &[
                repository_id,
                &now.timestamp_nanos_opt().unwrap_or_default().to_string(),
            ],
        );
        let title = format!("Architecture session {}", now.format("%Y-%m-%d %H:%M"));
        let selection = ConversationSelection::default();
        self.connection.execute(
            "INSERT INTO sessions(id, repository_id, title, model, selection_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![
                id,
                repository_id,
                title,
                model,
                serde_json::to_string(&selection)?,
                now.to_rfc3339(),
            ],
        )?;
        Ok(SessionRecord {
            id,
            repository_id: repository_id.to_owned(),
            repository_root: root,
            title,
            model: model.map(str::to_owned),
            selection,
            created_at: now,
            updated_at: now,
        })
    }

    pub fn session(&self, id: &str) -> Result<Option<SessionRecord>> {
        self.connection
            .query_row(
                "SELECT s.id, s.repository_id, r.root, s.title, s.model, s.selection_json, s.created_at, s.updated_at
                 FROM sessions s JOIN repositories r ON r.id=s.repository_id WHERE s.id=?1",
                [id],
                row_to_session,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn latest_session(&self, repository_id: &str) -> Result<Option<SessionRecord>> {
        self.connection
            .query_row(
                "SELECT s.id, s.repository_id, r.root, s.title, s.model, s.selection_json, s.created_at, s.updated_at
                 FROM sessions s JOIN repositories r ON r.id=s.repository_id
                 WHERE s.repository_id=?1 ORDER BY s.updated_at DESC LIMIT 1",
                [repository_id],
                row_to_session,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn list_sessions(&self, repository_id: &str, limit: usize) -> Result<Vec<SessionRecord>> {
        let mut statement = self.connection.prepare(
            "SELECT s.id, s.repository_id, r.root, s.title, s.model, s.selection_json, s.created_at, s.updated_at
             FROM sessions s JOIN repositories r ON r.id=s.repository_id
             WHERE s.repository_id=?1 ORDER BY s.updated_at DESC LIMIT ?2",
        )?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = statement.query_map(params![repository_id, limit], row_to_session)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn rename_session(&self, id: &str, title: &str) -> Result<()> {
        let title = title.trim();
        anyhow::ensure!(!title.is_empty(), "session title cannot be empty");
        self.connection.execute(
            "UPDATE sessions SET title=?2, updated_at=?3 WHERE id=?1",
            params![id, title, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn delete_session(&self, id: &str) -> Result<()> {
        self.connection
            .execute("DELETE FROM sessions WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn update_session_model(&self, id: &str, model: Option<&str>) -> Result<()> {
        self.connection.execute(
            "UPDATE sessions SET model=?2, updated_at=?3 WHERE id=?1",
            params![id, model, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn preference<T: serde::de::DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let value = self
            .connection
            .query_row(
                "SELECT value_json FROM ui_preferences WHERE key=?1",
                [key],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .transpose()
    }

    pub fn set_preference(&self, key: &str, value: &impl serde::Serialize) -> Result<()> {
        self.connection.execute(
            "INSERT INTO ui_preferences(key, value_json, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json, updated_at=excluded.updated_at",
            params![key, serde_json::to_string(value)?, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn append_message(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        status: &str,
    ) -> Result<i64> {
        let now = Utc::now().to_rfc3339();
        let transaction = self.connection.unchecked_transaction()?;
        transaction.execute(
            "INSERT INTO messages(session_id, role, content, status, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![session_id, role, content, status, now],
        )?;
        let id = transaction.last_insert_rowid();
        transaction.execute(
            "UPDATE sessions SET updated_at=?2 WHERE id=?1",
            params![session_id, now],
        )?;
        transaction.commit()?;
        Ok(id)
    }

    pub fn update_message(&self, id: i64, content: &str, status: &str) -> Result<()> {
        self.connection.execute(
            "UPDATE messages SET content=?2, status=?3 WHERE id=?1",
            params![id, content, status],
        )?;
        Ok(())
    }

    pub fn messages(&self, session_id: &str) -> Result<Vec<MessageRecord>> {
        let mut statement = self.connection.prepare(
            "SELECT id, session_id, role, content, status, created_at FROM messages WHERE session_id=?1 ORDER BY id",
        )?;
        let rows = statement.query_map([session_id], |row| {
            Ok(MessageRecord {
                id: row.get(0)?,
                session_id: row.get(1)?,
                role: row.get(2)?,
                content: row.get(3)?,
                status: row.get(4)?,
                created_at: parse_timestamp(row.get::<_, String>(5)?),
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// Marks responses interrupted by a process crash as errors and returns
    /// durable queued user prompts in FIFO order for replay.
    pub fn recover_pending(&self, session_id: &str) -> Result<Vec<(i64, String)>> {
        let transaction = self.connection.unchecked_transaction()?;
        transaction.execute(
            "UPDATE messages SET status='error' WHERE session_id=?1 AND status='streaming'",
            [session_id],
        )?;
        let queued = {
            let mut statement = transaction.prepare(
                "SELECT id, content FROM messages WHERE session_id=?1 AND status='queued' ORDER BY id",
            )?;
            let rows = statement.query_map([session_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        transaction.commit()?;
        Ok(queued)
    }

    pub fn save_selection(
        &self,
        session_id: &str,
        selection: &ConversationSelection,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE sessions SET selection_json=?2, updated_at=?3 WHERE id=?1",
            params![
                session_id,
                serde_json::to_string(selection)?,
                Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn save_report(
        &self,
        session_id: &str,
        kind: &str,
        snapshot_id: &str,
        body: &impl serde::Serialize,
    ) -> Result<String> {
        let now = Utc::now();
        let body = serde_json::to_string(body)?;
        let id = stable_id("report", &[session_id, kind, snapshot_id, &body]);
        self.connection.execute(
            "INSERT OR REPLACE INTO reports VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, session_id, kind, snapshot_id, body, now.to_rfc3339()],
        )?;
        Ok(id)
    }

    pub fn report(&self, id: &str) -> Result<Option<String>> {
        self.connection
            .query_row("SELECT body_json FROM reports WHERE id=?1", [id], |row| {
                row.get(0)
            })
            .optional()
            .map_err(Into::into)
    }
}

fn row_to_session(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRecord> {
    let selection_json: String = row.get(5)?;
    Ok(SessionRecord {
        id: row.get(0)?,
        repository_id: row.get(1)?,
        repository_root: row.get(2)?,
        title: row.get(3)?,
        model: row.get(4)?,
        selection: serde_json::from_str(&selection_json).unwrap_or_default(),
        created_at: parse_timestamp(row.get(6)?),
        updated_at: parse_timestamp(row.get(7)?),
    })
}

fn parse_timestamp(value: String) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(&value)
        .map_or_else(|_| Utc::now(), |value| value.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_resume_with_history() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = SessionStore::open(temp.path().join("state.db")).expect("store");
        let session = store
            .create_session("repo", Path::new("/repo"), None)
            .expect("session");
        store
            .append_message(&session.id, "user", "explain", "complete")
            .expect("append");
        let latest = store
            .latest_session("repo")
            .expect("latest")
            .expect("record");
        assert_eq!(latest.id, session.id);
        assert_eq!(store.messages(&session.id).expect("messages").len(), 1);
        assert!(!temp.path().join(".archpilot").exists());
    }

    #[test]
    fn crash_recovery_preserves_fifo_prompts() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = SessionStore::open(temp.path().join("state.db")).expect("store");
        let session = store
            .create_session("repo", Path::new("/repo"), None)
            .expect("session");
        store
            .append_message(&session.id, "assistant", "partial", "streaming")
            .expect("stream");
        let first = store
            .append_message(&session.id, "user", "first", "queued")
            .expect("first");
        let second = store
            .append_message(&session.id, "user", "second", "queued")
            .expect("second");
        assert_eq!(
            store.recover_pending(&session.id).expect("recover"),
            vec![(first, "first".to_owned()), (second, "second".to_owned())]
        );
        assert_eq!(
            store.messages(&session.id).expect("messages")[0].status,
            "error"
        );
    }

    #[test]
    fn preferences_and_session_management_migrate_non_destructively() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = SessionStore::open(temp.path().join("state.db")).expect("store");
        let session = store
            .create_session("repo", Path::new("/repo"), None)
            .expect("session");
        store
            .rename_session(&session.id, "Architecture review")
            .expect("rename");
        store
            .update_session_model(&session.id, Some("ollama/qwen3"))
            .expect("model");
        store
            .set_preference("tui", &serde_json::json!({"mouse": true}))
            .expect("preference");
        assert_eq!(
            store
                .session(&session.id)
                .expect("load")
                .expect("exists")
                .title,
            "Architecture review"
        );
        assert_eq!(
            store
                .preference::<serde_json::Value>("tui")
                .expect("read")
                .expect("value")["mouse"],
            true
        );
        store.delete_session(&session.id).expect("delete");
        assert!(store.session(&session.id).expect("load").is_none());
    }
}
