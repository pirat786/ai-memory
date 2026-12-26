use crate::inbox::InboxEntry;
use chrono::{Duration as ChronoDuration, Utc};
use rusqlite::{
    params, Connection, ErrorCode, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum DbError {
    #[error("SQLite error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    InvalidInput(String),
}

impl DbError {
    pub fn is_access_failure(&self) -> bool {
        match self {
            Self::Io(err) => err.kind() == std::io::ErrorKind::PermissionDenied,
            Self::Sql(rusqlite::Error::SqliteFailure(err, _)) => matches!(
                err.code,
                ErrorCode::CannotOpen | ErrorCode::ReadOnly | ErrorCode::PermissionDenied
            ),
            _ => false,
        }
    }
}

pub type Result<T> = std::result::Result<T, DbError>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub git_remote: Option<String>,
    pub summary: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Memory {
    pub id: String,
    pub project_id: String,
    pub kind: String,
    pub content: String,
    pub tags: String,
    pub source_agent: String,
    pub created_at: String,
    pub updated_at: String,
    pub deleted_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncSnapshot {
    pub version: u32,
    pub exported_at: String,
    pub device_name: String,
    pub projects: Vec<Project>,
    pub memories: Vec<Memory>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MergeStats {
    pub projects_merged: usize,
    pub memories_added: usize,
    pub memories_updated: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CompactReport {
    pub size_before: u64,
    pub size_after: u64,
    pub tombstones_scrubbed: usize,
    pub tombstones_purged: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CategoryStat {
    pub key: String,
    pub count: usize,
    pub chars: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MemoryAnalytics {
    pub active_count: usize,
    pub deleted_count: usize,
    pub total_chars: usize,
    pub db_size_bytes: u64,
    pub context_limit_chars: usize,
    pub used_chars: usize,
    pub saved_chars: usize,
    pub global_context_chars: usize,
    pub project_context_chars: usize,
    pub context_omitted: usize,
    pub by_kind: Vec<CategoryStat>,
    pub by_agent: Vec<CategoryStat>,
    pub top_projects: Vec<CategoryStat>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ContextPreviewEntry {
    pub id: String,
    pub project_id: String,
    pub kind: String,
    pub chars: usize,
    pub truncated: bool,
    pub omitted: bool,
    pub snippet: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ContextPreview {
    /// Byte ranges of whole rendered memories. User Markdown may itself contain section headings.
    #[serde(skip)]
    pub records: Vec<(bool, std::ops::Range<usize>)>,
    /// `(memory_id, updated_at)` of included entries for session `--delta` tracking.
    #[serde(skip)]
    pub delivered_ids: Vec<(String, String)>,
    pub rendered: String,
    pub used_chars: usize,
    pub saved_chars: usize,
    pub limit_chars: usize,
    pub global_used_chars: usize,
    pub project_used_chars: usize,
    pub omitted_count: usize,
    pub truncated_count: usize,
    #[serde(default)]
    pub query_hits: usize,
    pub entries: Vec<ContextPreviewEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateGroup {
    pub reason: String,
    pub memories: Vec<Memory>,
}

mod config;
pub use config::*;
mod analytics;
mod links;
mod maintenance;
mod search;
mod snapshot;
pub use links::{extract_code_refs, LinkSyncReport, MemoryLink};
pub use maintenance::{ConsolidationPacket, Health};
pub use search::{content_tokens, jaccard_similarity, SearchOptions, SearchResult};

pub struct Database {
    conn: Connection,
}

impl Database {
    pub fn open_default() -> Result<Self> {
        let dir = data_dir();
        std::fs::create_dir_all(&dir)?;
        Self::open(&dir.join("memory.db"))
    }

    pub fn open_read_only_default() -> Result<Self> {
        Self::open_read_only(&data_dir().join("memory.db"))
    }

    pub fn open_read_only(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(Duration::from_secs(5))?;
        Ok(Self { conn })
    }

    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let mut db = Self { conn };
        if db
            .conn
            .pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))?
            == 1
        {
            db.backup("migration")?;
        }
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&mut self) -> Result<()> {
        let version = |conn: &Connection| {
            conn.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
        };
        if version(&self.conn)? >= 3 {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = version(&tx)?;
        if current < 1 {
            Self::create_initial_schema(&tx)?;
        }
        if current < 2 {
            tx.execute_batch("CREATE TABLE IF NOT EXISTS inbox_receipts (id TEXT PRIMARY KEY);")?;
            tx.pragma_update(None, "user_version", 2)?;
        }
        if current < 3 {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS memory_links (
                    memory_id TEXT NOT NULL,
                    project_id TEXT NOT NULL,
                    target_kind TEXT NOT NULL,
                    target_key TEXT NOT NULL,
                    resolved_file TEXT NOT NULL DEFAULT '',
                    resolved_line INTEGER NOT NULL DEFAULT 0,
                    status TEXT NOT NULL DEFAULT 'ok',
                    verified_at TEXT NOT NULL,
                    PRIMARY KEY (memory_id, target_kind, target_key)
                );
                CREATE INDEX IF NOT EXISTS idx_memory_links_project ON memory_links(project_id, status);
                CREATE INDEX IF NOT EXISTS idx_memory_links_target ON memory_links(project_id, target_key);",
            )?;
            tx.pragma_update(None, "user_version", 3)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn create_initial_schema(tx: &Transaction<'_>) -> Result<()> {
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS projects (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                git_remote TEXT,
                summary TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS memories (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                kind TEXT NOT NULL DEFAULT 'note',
                content TEXT NOT NULL,
                tags TEXT NOT NULL DEFAULT '',
                source_agent TEXT NOT NULL DEFAULT 'user',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                deleted_at TEXT
            );

            CREATE INDEX IF NOT EXISTS idx_memories_project
                ON memories(project_id, deleted_at, updated_at DESC);

            CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
                content,
                tags,
                kind,
                content='memories',
                content_rowid='rowid'
            );

            CREATE TRIGGER IF NOT EXISTS memories_ai AFTER INSERT ON memories BEGIN
                INSERT INTO memories_fts(rowid, content, tags, kind)
                VALUES (new.rowid, new.content, new.tags, new.kind);
            END;

            CREATE TRIGGER IF NOT EXISTS memories_ad AFTER DELETE ON memories BEGIN
                INSERT INTO memories_fts(memories_fts, rowid, content, tags, kind)
                VALUES ('delete', old.rowid, old.content, old.tags, old.kind);
            END;

            CREATE TRIGGER IF NOT EXISTS memories_au AFTER UPDATE ON memories BEGIN
                INSERT INTO memories_fts(memories_fts, rowid, content, tags, kind)
                VALUES ('delete', old.rowid, old.content, old.tags, old.kind);
                INSERT INTO memories_fts(rowid, content, tags, kind)
                VALUES (new.rowid, new.content, new.tags, new.kind);
            END;
            "#,
        )?;

        // Ensure built-in global project exists
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "INSERT OR IGNORE INTO projects (id, name, git_remote, summary, created_at, updated_at)
             VALUES ('global', 'Global Preferences', NULL, 'Shared user preferences, style, and cross-project rules.', ?1, ?1)",
            params![now],
        )?;
        Ok(())
    }

    pub fn ensure_project(
        &self,
        id: &str,
        name: &str,
        git_remote: Option<&str>,
    ) -> Result<Project> {
        let now = Utc::now().to_rfc3339();
        if let Some(existing) = self.get_project(id)? {
            if existing.name != name
                || (git_remote.is_some() && existing.git_remote.as_deref() != git_remote)
            {
                self.conn.execute(
                    "UPDATE projects SET name = ?1, git_remote = COALESCE(?2, git_remote), updated_at = ?3 WHERE id = ?4",
                    params![name, git_remote, now, id],
                )?;
                return Ok(self.get_project(id)?.unwrap_or(existing));
            }
            return Ok(existing);
        }

        self.conn.execute(
            "INSERT INTO projects (id, name, git_remote, summary, created_at, updated_at) VALUES (?1, ?2, ?3, '', ?4, ?4)",
            params![id, name, git_remote, now],
        )?;
        Ok(self.get_project(id)?.expect("inserted project"))
    }

    pub fn get_project(&self, id: &str) -> Result<Option<Project>> {
        self.conn
            .query_row(
                "SELECT id, name, git_remote, summary, created_at, updated_at FROM projects WHERE id = ?1",
                params![id],
                |row| {
                    Ok(Project {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        git_remote: row.get(2)?,
                        summary: row.get(3)?,
                        created_at: row.get(4)?,
                        updated_at: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(DbError::from)
    }

    pub fn list_projects(&self) -> Result<Vec<Project>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, git_remote, summary, created_at, updated_at
             FROM projects
             ORDER BY CASE WHEN id = 'global' THEN 0 ELSE 1 END, updated_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(Project {
                id: row.get(0)?,
                name: row.get(1)?,
                git_remote: row.get(2)?,
                summary: row.get(3)?,
                created_at: row.get(4)?,
                updated_at: row.get(5)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(DbError::from)
    }

    pub fn list_projects_with_counts(&self) -> Result<Vec<(Project, usize)>> {
        let mut stmt = self.conn.prepare(
            "SELECT p.id, p.name, p.git_remote, p.summary, p.created_at, p.updated_at,
                    COUNT(m.id) AS mem_count
             FROM projects p
             LEFT JOIN memories m ON m.project_id = p.id AND m.deleted_at IS NULL
             GROUP BY p.id
             ORDER BY CASE WHEN p.id = 'global' THEN 0 ELSE 1 END, p.updated_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            let count: i64 = row.get(6)?;
            Ok((
                Project {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    git_remote: row.get(2)?,
                    summary: row.get(3)?,
                    created_at: row.get(4)?,
                    updated_at: row.get(5)?,
                },
                count.max(0) as usize,
            ))
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(DbError::from)
    }

    pub fn count_memories(&self) -> Result<usize> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE deleted_at IS NULL",
            [],
            |row| row.get(0),
        )?;
        Ok(count.max(0) as usize)
    }

    pub fn max_updated_at(&self) -> Result<Option<String>> {
        let mem_max: Option<String> =
            self.conn
                .query_row("SELECT MAX(updated_at) FROM memories", [], |row| row.get(0))?;
        let proj_max: Option<String> =
            self.conn
                .query_row("SELECT MAX(updated_at) FROM projects", [], |row| row.get(0))?;
        Ok(match (mem_max, proj_max) {
            (Some(a), Some(b)) => Some(if a >= b { a } else { b }),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        })
    }

    pub fn list_memories_filtered(
        &self,
        project_id: Option<&str>,
        kind: Option<&str>,
        agent: Option<&str>,
        sort: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<Memory>> {
        let mut sql = String::from(
            "SELECT id, project_id, kind, content, tags, source_agent, created_at, updated_at, deleted_at
             FROM memories WHERE deleted_at IS NULL",
        );
        let mut owned_params: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(pid) = project_id {
            sql.push_str(" AND project_id = ?");
            owned_params.push(pid.to_string().into());
        }
        if let Some(k) = kind.filter(|s| !s.trim().is_empty() && *s != "all") {
            sql.push_str(" AND kind = ?");
            owned_params.push(normalize_kind(k).into());
        }
        if let Some(a) = agent.filter(|s| !s.trim().is_empty() && *s != "all") {
            sql.push_str(" AND source_agent = ?");
            owned_params.push(a.trim().to_string().into());
        }
        let order_clause = match sort {
            Some("largest") => " ORDER BY LENGTH(content) DESC, updated_at DESC",
            Some("oldest") => " ORDER BY updated_at ASC",
            _ => " ORDER BY updated_at DESC",
        };
        sql.push_str(order_clause);
        sql.push_str(" LIMIT ? OFFSET ?");
        owned_params.push((limit as i64).into());
        owned_params.push((offset as i64).into());

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(owned_params), row_to_memory)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(DbError::from)
    }

    pub fn update_project_summary(&self, id: &str, summary: &str) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let changed = self.conn.execute(
            "UPDATE projects SET summary = ?1, updated_at = ?2 WHERE id = ?3",
            params![summary, now, id],
        )?;
        Ok(changed > 0)
    }

    pub fn add_memory(
        &self,
        project_id: &str,
        kind: &str,
        content: &str,
        tags: &str,
        source_agent: &str,
    ) -> Result<Memory> {
        self.add_entry(&InboxEntry::new(
            project_id.to_owned(),
            kind.to_owned(),
            content.to_owned(),
            tags.to_owned(),
            source_agent.to_owned(),
        ))
    }

    pub fn find_active_duplicate(&self, project_id: &str, content: &str) -> Result<Option<Memory>> {
        Self::find_active_duplicate_conn(&self.conn, project_id, content)
    }

    fn find_active_duplicate_conn(
        conn: &Connection,
        project_id: &str,
        content: &str,
    ) -> Result<Option<Memory>> {
        let target = normalize_ws_lower(content);
        if target.is_empty() {
            return Ok(None);
        }
        let mut stmt = conn.prepare(
            "SELECT id, project_id, kind, content, tags, source_agent, created_at, updated_at, deleted_at
             FROM memories
             WHERE deleted_at IS NULL AND project_id = ?1
             ORDER BY updated_at DESC",
        )?;
        let mut rows = stmt.query_map(params![project_id], row_to_memory)?;
        for row in rows.by_ref() {
            let m = row?;
            if normalize_ws_lower(&m.content) == target {
                return Ok(Some(m));
            }
        }
        Ok(None)
    }

    pub fn add_entry_dedup(&self, entry: &InboxEntry) -> Result<(Memory, bool)> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if let Some(existing) =
            Self::find_active_duplicate_conn(&tx, &entry.project_id, &entry.content)?
        {
            return Ok((existing, false));
        }
        let inserted = Self::insert_entry(&tx, entry)?;
        let memory = tx.query_row(
            "SELECT id, project_id, kind, content, tags, source_agent, created_at, updated_at, deleted_at
             FROM memories WHERE id = ?1",
            [&entry.id],
            row_to_memory,
        )?;
        tx.commit()?;
        Ok((memory, inserted))
    }

    pub fn add_entry_with_supersedes(
        &self,
        entry: &InboxEntry,
        supersedes: &[String],
    ) -> Result<(Memory, bool, Vec<String>)> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut resolved_ids = Vec::new();
        for prefix in supersedes {
            let Some(full_id) = Self::resolve_active_memory_id_conn(&tx, prefix)? else {
                return Err(DbError::InvalidInput(format!(
                    "Superseded memory not found: {prefix}"
                )));
            };
            resolved_ids.push(full_id);
        }

        let (memory, created) = if let Some(existing) =
            Self::find_active_duplicate_conn(&tx, &entry.project_id, &entry.content)?
        {
            (existing, false)
        } else {
            let inserted = Self::insert_entry(&tx, entry)?;
            let mem = tx.query_row(
                "SELECT id, project_id, kind, content, tags, source_agent, created_at, updated_at, deleted_at
                 FROM memories WHERE id = ?1",
                [&entry.id],
                row_to_memory,
            )?;
            (mem, inserted)
        };

        let tag = format!("superseded_by:{}", memory.id.get(..8).unwrap_or(&memory.id));
        let mut superseded_ids = Vec::new();
        for old_id in resolved_ids {
            if old_id == memory.id {
                continue;
            }
            if Self::append_tag_conn(&tx, &old_id, &tag)?.is_some() {
                superseded_ids.push(old_id);
            }
        }
        tx.commit()?;
        Ok((memory, created, superseded_ids))
    }

    pub fn add_entry(&self, entry: &InboxEntry) -> Result<Memory> {
        let (memory, _) = self.add_entry_dedup(entry)?;
        Ok(memory)
    }

    pub(crate) fn import_inbox_entry(&mut self, entry: &InboxEntry) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let accepted = tx.execute(
            "INSERT INTO inbox_receipts (id) VALUES (?1) ON CONFLICT(id) DO NOTHING",
            [&entry.id],
        )?;
        if accepted == 0 {
            return Ok(false);
        }
        if Self::find_active_duplicate_conn(&tx, &entry.project_id, &entry.content)?.is_some() {
            tx.commit()?;
            return Ok(false);
        }

        let name = entry
            .project_id
            .rsplit('/')
            .next()
            .unwrap_or(&entry.project_id);
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "INSERT INTO projects (id, name, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT(id) DO NOTHING",
            params![entry.project_id, name, now],
        )?;
        let inserted = Self::insert_entry(&tx, entry)?;
        tx.commit()?;
        Ok(inserted)
    }

    fn insert_entry(tx: &Transaction<'_>, entry: &InboxEntry) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let inserted = tx.execute(
            "INSERT INTO memories (id, project_id, kind, content, tags, source_agent, created_at, updated_at, deleted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, NULL) ON CONFLICT(id) DO NOTHING",
            params![
                entry.id, entry.project_id, normalize_kind(&entry.kind), entry.content.trim(),
                entry.tags.trim(), entry.source_agent.trim(), now
            ],
        )? > 0;
        if inserted {
            tx.execute(
                "UPDATE projects SET updated_at = ?1 WHERE id = ?2",
                params![now, entry.project_id],
            )?;
        }
        Ok(inserted)
    }

    pub fn get_memory(&self, id: &str) -> Result<Option<Memory>> {
        self.conn
            .query_row(
                "SELECT id, project_id, kind, content, tags, source_agent, created_at, updated_at, deleted_at
                 FROM memories WHERE id = ?1",
                params![id],
                row_to_memory,
            )
            .optional()
            .map_err(DbError::from)
    }

    pub fn update_memory(
        &self,
        id: &str,
        kind: Option<&str>,
        content: Option<&str>,
        tags: Option<&str>,
    ) -> Result<Option<Memory>> {
        let normalized = kind.map(normalize_kind);
        let affected = self.conn.execute(
            "UPDATE memories SET kind=coalesce(?1,kind), content=coalesce(?2,content),
             tags=coalesce(?3,tags), updated_at=?4 WHERE id=?5 AND deleted_at IS NULL",
            params![
                normalized,
                content.map(str::trim),
                tags.map(str::trim),
                Utc::now().to_rfc3339(),
                id
            ],
        )?;
        if affected == 0 {
            return Ok(None);
        }
        self.get_memory(id)
    }

    pub fn soft_delete_memory(&self, id: &str) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let changed = self.conn.execute(
            "UPDATE memories SET deleted_at = ?1, updated_at = ?1 WHERE id = ?2 AND deleted_at IS NULL",
            params![now, id],
        )?;
        Ok(changed > 0)
    }

    fn resolve_active_memory_id(&self, id_or_prefix: &str) -> Result<Option<String>> {
        Self::resolve_active_memory_id_conn(&self.conn, id_or_prefix)
    }

    fn resolve_active_memory_id_conn(conn: &Connection, id_or_prefix: &str) -> Result<Option<String>> {
        let trimmed = id_or_prefix.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let exact: Option<String> = conn
            .query_row(
                "SELECT id FROM memories WHERE id = ?1 AND deleted_at IS NULL",
                params![trimmed],
                |row| row.get(0),
            )
            .optional()?;
        if exact.is_some() {
            return Ok(exact);
        }
        if trimmed.len() < 4 {
            return Err(DbError::InvalidInput(
                "ID prefix must be at least 4 characters.".to_string(),
            ));
        }
        let pattern = format!("{}%", escape_like(trimmed));
        let mut stmt = conn.prepare(
            "SELECT id FROM memories WHERE deleted_at IS NULL AND id LIKE ?1 ESCAPE '\\' LIMIT 5",
        )?;
        let matches: Vec<String> = stmt
            .query_map(params![pattern], |row| row.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        match matches.len() {
            0 => Ok(None),
            1 => Ok(matches.into_iter().next()),
            _ => Err(DbError::InvalidInput(format!(
                "Ambiguous ID prefix '{trimmed}': matches {} memories (e.g. {}). Provide more characters.",
                matches.len(),
                matches.iter().map(|s| s.get(..8).unwrap_or(s)).collect::<Vec<_>>().join(", ")
            ))),
        }
    }

    pub fn get_memory_by_prefix(&self, id_or_prefix: &str) -> Result<Option<Memory>> {
        let Some(full_id) = self.resolve_active_memory_id(id_or_prefix)? else {
            return Ok(None);
        };
        self.get_memory(&full_id)
    }

    fn append_tag_conn(conn: &Connection, id: &str, new_tag: &str) -> Result<Option<Memory>> {
        let mem: Option<Memory> = conn
            .query_row(
                "SELECT id, project_id, kind, content, tags, source_agent, created_at, updated_at, deleted_at
                 FROM memories WHERE id = ?1 AND deleted_at IS NULL",
                params![id],
                row_to_memory,
            )
            .optional()?;
        let Some(mem) = mem else {
            return Ok(None);
        };
        let tag_clean = new_tag.trim();
        if tag_clean.is_empty() {
            return Ok(Some(mem));
        }
        let mut parts: Vec<String> = mem
            .tags
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let already = parts.iter().any(|p| {
            p.split_whitespace().any(|t| t == tag_clean)
        });
        if !already {
            parts.push(tag_clean.to_string());
        }
        let merged_tags = parts.join(", ");
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE memories SET tags = ?1, updated_at = ?2 WHERE id = ?3 AND deleted_at IS NULL",
            params![merged_tags, now, id],
        )?;
        conn.query_row(
            "SELECT id, project_id, kind, content, tags, source_agent, created_at, updated_at, deleted_at
             FROM memories WHERE id = ?1",
            params![id],
            row_to_memory,
        )
        .optional()
        .map_err(DbError::from)
    }

    pub fn append_tag_by_prefix(&self, id_or_prefix: &str, tag: &str) -> Result<Option<Memory>> {
        let Some(full_id) = self.resolve_active_memory_id(id_or_prefix)? else {
            return Ok(None);
        };
        Self::append_tag_conn(&self.conn, &full_id, tag)
    }

    pub fn merge_memories(
        &self,
        target_prefix: &str,
        source_prefixes: &[String],
        content: Option<&str>,
        kind: Option<&str>,
        extra_tags: Option<&str>,
        delete_sources: bool,
    ) -> Result<Memory> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let Some(target_id) = Self::resolve_active_memory_id_conn(&tx, target_prefix)? else {
            return Err(DbError::InvalidInput(format!(
                "Target memory not found: {target_prefix}"
            )));
        };
        let mut source_ids = Vec::new();
        for sp in source_prefixes {
            let Some(sid) = Self::resolve_active_memory_id_conn(&tx, sp)? else {
                return Err(DbError::InvalidInput(format!(
                    "Source memory not found: {sp}"
                )));
            };
            if sid != target_id && !source_ids.contains(&sid) {
                source_ids.push(sid);
            }
        }
        if source_ids.is_empty() {
            return Err(DbError::InvalidInput(
                "Provide at least one distinct source memory ID to merge.".into(),
            ));
        }

        let load = |id: &str| -> Result<Memory> {
            tx.query_row(
                "SELECT id, project_id, kind, content, tags, source_agent, created_at, updated_at, deleted_at
                 FROM memories WHERE id = ?1",
                params![id],
                row_to_memory,
            )
            .map_err(DbError::from)
        };

        let target = load(&target_id)?;
        let mut tag_list: Vec<String> = Vec::new();
        let mut push_tags = |raw: &str| {
            for t in raw.split([',', ' ']).map(str::trim).filter(|s| !s.is_empty()) {
                if !tag_list.iter().any(|x| x == t) {
                    tag_list.push(t.to_string());
                }
            }
        };
        push_tags(&target.tags);
        let mut combined_content = target.content.clone();
        for sid in &source_ids {
            let src = load(sid)?;
            push_tags(&src.tags);
            if content.is_none() && !combined_content.contains(src.content.trim()) {
                combined_content.push_str("\n");
                combined_content.push_str(src.content.trim());
            }
        }
        if let Some(et) = extra_tags {
            push_tags(et);
        }

        let final_content = content.map(str::trim).unwrap_or(combined_content.trim());
        let final_kind = kind.map(normalize_kind).unwrap_or(target.kind);
        let final_tags = tag_list.join(", ");
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "UPDATE memories SET kind = ?1, content = ?2, tags = ?3, updated_at = ?4 WHERE id = ?5",
            params![final_kind, final_content, final_tags, now, target_id],
        )?;

        let sup_tag = format!("superseded_by:{}", target_id.get(..8).unwrap_or(&target_id));
        for sid in &source_ids {
            if delete_sources {
                tx.execute(
                    "UPDATE memories SET deleted_at = ?1, updated_at = ?1 WHERE id = ?2 AND deleted_at IS NULL",
                    params![now, sid],
                )?;
            } else {
                Self::append_tag_conn(&tx, sid, &sup_tag)?;
            }
        }
        let updated = load(&target_id)?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn update_memory_by_prefix(
        &self,
        id_or_prefix: &str,
        kind: Option<&str>,
        content: Option<&str>,
        tags: Option<&str>,
    ) -> Result<Option<Memory>> {
        let Some(full_id) = self.resolve_active_memory_id(id_or_prefix)? else {
            return Ok(None);
        };
        self.update_memory(&full_id, kind, content, tags)
    }

    pub fn soft_delete_memory_by_prefix(&self, id_or_prefix: &str) -> Result<Option<String>> {
        let Some(full_id) = self.resolve_active_memory_id(id_or_prefix)? else {
            return Ok(None);
        };
        self.soft_delete_memory(&full_id)?;
        Ok(Some(full_id))
    }

    pub fn gc_deleted(&self, older_than_days: i64) -> Result<usize> {
        let cutoff = Utc::now()
            .checked_sub_signed(
                ChronoDuration::try_days(older_than_days.max(0))
                    .ok_or_else(|| DbError::InvalidInput("Invalid retention period".into()))?,
            )
            .ok_or_else(|| DbError::InvalidInput("Invalid retention period".into()))?;
        // Offline replicas may still carry live records indefinitely.
        Ok(self.conn.execute(
            "UPDATE memories SET content='',tags='',updated_at=?2
             WHERE deleted_at <= ?1 AND (content!='' OR tags!='')",
            params![cutoff.to_rfc3339(), Utc::now().to_rfc3339()],
        )?)
    }

    /// Scrubs payload from soft-deleted tombstones (preserving sync IDs/timestamps),
    /// rebuilds/optimizes FTS5, checkpoints WAL, and runs VACUUM.
    pub fn compact(
        &mut self,
        db_path: &Path,
        purge_deleted_days: Option<i64>,
    ) -> Result<CompactReport> {
        self.backup("daily")?;
        let size_before = std::fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);
        let tombstones_purged = 0;
        let tombstones_scrubbed = self.gc_deleted(purge_deleted_days.unwrap_or(0))?;
        self.conn.execute_batch(
            "INSERT INTO memories_fts(memories_fts) VALUES('rebuild');
             INSERT INTO memories_fts(memories_fts) VALUES('optimize');
             PRAGMA wal_checkpoint(TRUNCATE);
             VACUUM;",
        )?;
        let size_after = std::fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);
        Ok(CompactReport {
            size_before,
            size_after,
            tombstones_scrubbed,
            tombstones_purged,
        })
    }

    pub fn list_memories(&self, project_id: Option<&str>, limit: usize) -> Result<Vec<Memory>> {
        let limit_i = limit as i64;
        let mut results = Vec::new();
        if let Some(pid) = project_id {
            let mut stmt = self.conn.prepare(
                "SELECT id, project_id, kind, content, tags, source_agent, created_at, updated_at, deleted_at
                 FROM memories
                 WHERE deleted_at IS NULL AND project_id = ?1
                 ORDER BY updated_at DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![pid, limit_i], row_to_memory)?;
            for r in rows {
                results.push(r?);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, project_id, kind, content, tags, source_agent, created_at, updated_at, deleted_at
                 FROM memories
                 WHERE deleted_at IS NULL
                 ORDER BY updated_at DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit_i], row_to_memory)?;
            for r in rows {
                results.push(r?);
            }
        }
        Ok(results)
    }

    pub fn list_all_active_memories(&self) -> Result<Vec<Memory>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, project_id, kind, content, tags, source_agent, created_at, updated_at, deleted_at
             FROM memories
             WHERE deleted_at IS NULL
             ORDER BY updated_at DESC",
        )?;
        let rows = stmt.query_map([], row_to_memory)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(DbError::from)
    }

    pub fn bulk_soft_delete(&mut self, ids: &[String]) -> Result<usize> {
        self.backup("bulk")?;
        let now = Utc::now().to_rfc3339();
        let tx = self.conn.transaction()?;
        let mut count = 0usize;
        for id in ids {
            count += tx.execute(
                "UPDATE memories SET deleted_at = ?1, updated_at = ?1 WHERE id = ?2 AND deleted_at IS NULL",
                params![now, id],
            )?;
        }
        tx.commit()?;
        Ok(count)
    }

    pub fn bulk_update(
        &mut self,
        ids: &[String],
        kind: Option<&str>,
        project_id: Option<&str>,
    ) -> Result<usize> {
        self.backup("bulk")?;
        let now = Utc::now().to_rfc3339();
        let norm_kind = kind.map(normalize_kind);
        if let Some(pid) = project_id {
            if self.get_project(pid)?.is_none() {
                self.ensure_project(pid, pid, None)?;
            }
        }
        let tx = self.conn.transaction()?;
        let mut count = 0usize;
        for id in ids {
            if let Some(ref k) = norm_kind {
                count += tx.execute(
                    "UPDATE memories SET kind = ?1, updated_at = ?2 WHERE id = ?3 AND deleted_at IS NULL",
                    params![k, now, id],
                )?;
            }
            if let Some(pid) = project_id {
                let n = tx.execute(
                    "UPDATE memories SET project_id = ?1, updated_at = ?2 WHERE id = ?3 AND deleted_at IS NULL",
                    params![pid, now, id],
                )?;
                if norm_kind.is_none() {
                    count += n;
                }
            }
        }
        tx.commit()?;
        Ok(count)
    }
}

fn normalize_ws_lower(raw: &str) -> String {
    raw.split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn escape_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn row_to_memory(row: &rusqlite::Row<'_>) -> rusqlite::Result<Memory> {
    Ok(Memory {
        id: row.get(0)?,
        project_id: row.get(1)?,
        kind: row.get(2)?,
        content: row.get(3)?,
        tags: row.get(4)?,
        source_agent: row.get(5)?,
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
        deleted_at: row.get(8)?,
    })
}

pub fn normalize_kind(kind: &str) -> String {
    match kind.trim().to_lowercase().as_str() {
        "decision" | "dec" => "decision".to_string(),
        "arch" | "architecture" => "arch".to_string(),
        "bug" | "fix" | "gotcha" => "bug".to_string(),
        "pref" | "preference" | "rule" => "pref".to_string(),
        _ => "note".to_string(),
    }
}

#[cfg(test)]
mod reliability;

#[cfg(test)]
mod tests;
