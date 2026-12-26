//! Local CLI telemetry stored in a separate SQLite database (`telemetry.db`).
//! Kept outside `memory.db` so Google Drive sync, backups, and read-only memory access stay unaffected.

use chrono::{Duration, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration as StdDuration,
};

const PRUNE_INTERVAL: i64 = 200;
const RETENTION_DAYS: i64 = 90;
const MAX_ROWS: i64 = 50_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(usize)]
pub enum CacheKind {
    TreeCache = 0,
    GraphIndex = 1,
    LexiconCache = 2,
    MirrorFallback = 3,
    DaemonQuery = 4,
}

impl CacheKind {
    pub const ALL: [CacheKind; 5] = [
        CacheKind::TreeCache,
        CacheKind::GraphIndex,
        CacheKind::LexiconCache,
        CacheKind::MirrorFallback,
        CacheKind::DaemonQuery,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            CacheKind::TreeCache => "tree_cache",
            CacheKind::GraphIndex => "graph_index",
            CacheKind::LexiconCache => "lexicon_cache",
            CacheKind::MirrorFallback => "mirror_fallback",
            CacheKind::DaemonQuery => "daemon_query",
        }
    }
}

static CACHE_HITS: [AtomicU64; 5] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];
static CACHE_MISSES: [AtomicU64; 5] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CacheSnapshot {
    pub hits: u64,
    pub misses: u64,
    pub detail: BTreeMap<String, [u64; 2]>,
}

pub fn reset_cache_counters() {
    for kind in CacheKind::ALL {
        CACHE_HITS[kind as usize].store(0, Ordering::Relaxed);
        CACHE_MISSES[kind as usize].store(0, Ordering::Relaxed);
    }
}

pub fn record_cache(kind: CacheKind, hit: bool) {
    let idx = kind as usize;
    if hit {
        CACHE_HITS[idx].fetch_add(1, Ordering::Relaxed);
    } else {
        CACHE_MISSES[idx].fetch_add(1, Ordering::Relaxed);
    }
}

pub fn take_cache_snapshot() -> CacheSnapshot {
    let mut snap = CacheSnapshot::default();
    for kind in CacheKind::ALL {
        let idx = kind as usize;
        let hits = CACHE_HITS[idx].swap(0, Ordering::Relaxed);
        let misses = CACHE_MISSES[idx].swap(0, Ordering::Relaxed);
        if hits > 0 || misses > 0 {
            snap.hits += hits;
            snap.misses += misses;
            snap.detail.insert(kind.as_str().to_string(), [hits, misses]);
        }
    }
    snap
}

pub fn telemetry_db_path() -> PathBuf {
    crate::db::data_dir().join("telemetry.db")
}

pub fn is_disabled() -> bool {
    std::env::var("AIMEM_NO_TELEMETRY")
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandRun {
    pub ts: String,
    pub command: String,
    pub project_id: String,
    pub duration_ms: u64,
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub tokens_exact: bool,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_detail: BTreeMap<String, [u64; 2]>,
    pub result_count: Option<u64>,
    pub exit_code: i32,
    pub model_mode: String,
    pub version: String,
}

#[derive(Debug, Clone, Default)]
pub struct StatsFilter {
    pub since_rfc3339: Option<String>,
    pub project_id: Option<String>,
    pub window_label: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CommandStats {
    pub command: String,
    pub calls: u64,
    pub errors: u64,
    pub avg_ms: f64,
    pub p50_ms: u64,
    pub p95_ms: u64,
    pub avg_input_tokens: f64,
    pub avg_output_tokens: f64,
    pub total_output_tokens: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_hit_rate: Option<f64>,
    pub empty_result_rate: Option<f64>,
    pub avg_results: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CacheKindStats {
    pub kind: String,
    pub hits: u64,
    pub misses: u64,
    pub hit_rate: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsefulnessStats {
    pub helpful_votes: u64,
    pub unhelpful_votes: u64,
    pub helpful_rate: Option<f64>,
    pub queries_measured: u64,
    pub non_empty_query_rate: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StatsReport {
    pub window: String,
    pub project_id: Option<String>,
    pub total_calls: u64,
    pub error_calls: u64,
    pub error_rate: Option<f64>,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub exact_token_calls: u64,
    pub total_cache_hits: u64,
    pub total_cache_misses: u64,
    pub cache_hit_rate: Option<f64>,
    pub commands: Vec<CommandStats>,
    pub cache_by_kind: Vec<CacheKindStats>,
    pub usefulness: UsefulnessStats,
}

fn open_db(path: &Path) -> Result<Connection, rusqlite::Error> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let conn = Connection::open(path)?;
    conn.busy_timeout(StdDuration::from_secs(2))?;
    let user_version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap_or(0);
    if user_version < 1 {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS command_runs (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 ts TEXT NOT NULL,
                 command TEXT NOT NULL,
                 project_id TEXT NOT NULL DEFAULT '',
                 duration_ms INTEGER NOT NULL,
                 input_bytes INTEGER NOT NULL DEFAULT 0,
                 output_bytes INTEGER NOT NULL DEFAULT 0,
                 input_tokens INTEGER NOT NULL DEFAULT 0,
                 output_tokens INTEGER NOT NULL DEFAULT 0,
                 tokens_exact INTEGER NOT NULL DEFAULT 0,
                 cache_hits INTEGER NOT NULL DEFAULT 0,
                 cache_misses INTEGER NOT NULL DEFAULT 0,
                 cache_detail TEXT NOT NULL DEFAULT '{}',
                 result_count INTEGER,
                 exit_code INTEGER NOT NULL DEFAULT 0,
                 model_mode TEXT NOT NULL DEFAULT 'unknown',
                 version TEXT NOT NULL DEFAULT ''
             );
             CREATE INDEX IF NOT EXISTS idx_command_runs_ts ON command_runs(ts);
             CREATE INDEX IF NOT EXISTS idx_command_runs_project_ts ON command_runs(project_id, ts);
             CREATE TABLE IF NOT EXISTS session_seen (
                 session_key TEXT NOT NULL,
                 project_id TEXT NOT NULL,
                 memory_id TEXT NOT NULL,
                 updated_at TEXT NOT NULL,
                 delivered_at TEXT NOT NULL,
                 PRIMARY KEY (session_key, project_id, memory_id)
             );
             CREATE INDEX IF NOT EXISTS idx_session_seen_delivered ON session_seen(delivered_at);
             CREATE TABLE IF NOT EXISTS handoffs (
                 id TEXT PRIMARY KEY,
                 project_id TEXT NOT NULL,
                 title TEXT NOT NULL,
                 summary TEXT NOT NULL,
                 next_steps TEXT NOT NULL DEFAULT '',
                 files_json TEXT NOT NULL DEFAULT '[]',
                 status TEXT NOT NULL DEFAULT 'open',
                 from_agent TEXT NOT NULL DEFAULT '',
                 claimed_by TEXT NOT NULL DEFAULT '',
                 created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_handoffs_project_status ON handoffs(project_id, status, updated_at);
             CREATE TABLE IF NOT EXISTS session_reads (
                 session_key TEXT NOT NULL,
                 project_id TEXT NOT NULL,
                 file_path TEXT NOT NULL,
                 file_stamp TEXT NOT NULL,
                 read_at TEXT NOT NULL,
                 PRIMARY KEY (session_key, project_id, file_path)
             );
             CREATE INDEX IF NOT EXISTS idx_session_reads_at ON session_reads(read_at);
             PRAGMA user_version = 1;",
        )?;
    } else {
        conn.execute_batch("PRAGMA synchronous = NORMAL;")?;
    }
    Ok(conn)
}

fn open_db_ro(path: &Path) -> Option<Connection> {
    if !path.exists() {
        return None;
    }
    let conn = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(StdDuration::from_secs(2));
    Some(conn)
}

fn escape_like_prefix(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 1);
    for c in raw.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

fn reset_session_table_at(
    path: &Path,
    table: &str,
    session_key: &str,
    project_id: Option<&str>,
) -> Result<usize, rusqlite::Error> {
    if !path.exists() {
        return Ok(0);
    }
    let conn = open_db(path)?;
    let deleted = match project_id {
        Some(pid) => conn.execute(
            &format!("DELETE FROM {table} WHERE session_key = ?1 AND project_id = ?2"),
            params![session_key, pid],
        )?,
        None => conn.execute(
            &format!("DELETE FROM {table} WHERE session_key = ?1"),
            params![session_key],
        )?,
    };
    Ok(deleted)
}

pub fn record_run(run: &CommandRun) -> Result<(), rusqlite::Error> {
    if is_disabled() {
        return Ok(());
    }
    record_run_at(&telemetry_db_path(), run)
}

pub fn record_run_at(path: &Path, run: &CommandRun) -> Result<(), rusqlite::Error> {
    let conn = open_db(path)?;
    let detail_json = serde_json::to_string(&run.cache_detail).unwrap_or_else(|_| "{}".into());
    conn.execute(
        "INSERT INTO command_runs (
            ts, command, project_id, duration_ms,
            input_bytes, output_bytes, input_tokens, output_tokens, tokens_exact,
            cache_hits, cache_misses, cache_detail, result_count,
            exit_code, model_mode, version
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            run.ts,
            run.command,
            run.project_id,
            run.duration_ms as i64,
            run.input_bytes as i64,
            run.output_bytes as i64,
            run.input_tokens as i64,
            run.output_tokens as i64,
            i64::from(run.tokens_exact),
            run.cache_hits as i64,
            run.cache_misses as i64,
            detail_json,
            run.result_count.map(|v| v as i64),
            run.exit_code,
            run.model_mode,
            run.version,
        ],
    )?;
    let rowid = conn.last_insert_rowid();
    if rowid > 0 && rowid % PRUNE_INTERVAL == 0 {
        let cutoff = (Utc::now() - Duration::days(RETENTION_DAYS)).to_rfc3339();
        let _ = conn.execute("DELETE FROM command_runs WHERE ts < ?1", params![cutoff]);
        let _ = conn.execute(
            "DELETE FROM command_runs WHERE id <= (
                 SELECT id FROM command_runs ORDER BY id DESC LIMIT 1 OFFSET ?1
             )",
            params![MAX_ROWS],
        );
    }
    Ok(())
}

/// Nearest-rank percentile over a pre-sorted slice.
pub fn percentile_u64(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let clamped = p.clamp(0.0, 1.0);
    let rank = (clamped * sorted.len() as f64).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

fn ratio(num: u64, den: u64) -> Option<f64> {
    (den > 0).then(|| num as f64 / den as f64)
}

#[derive(Default)]
struct CmdAcc {
    calls: u64,
    errors: u64,
    durations: Vec<u64>,
    input_tokens: u64,
    output_tokens: u64,
    cache_hits: u64,
    cache_misses: u64,
    result_calls: u64,
    empty_results: u64,
    result_sum: u64,
}

pub fn query_stats(filter: &StatsFilter) -> Result<StatsReport, rusqlite::Error> {
    query_stats_at(&telemetry_db_path(), filter)
}

pub fn query_stats_at(path: &Path, filter: &StatsFilter) -> Result<StatsReport, rusqlite::Error> {
    let mut report = StatsReport {
        window: if filter.window_label.is_empty() {
            "all".into()
        } else {
            filter.window_label.clone()
        },
        project_id: filter.project_id.clone(),
        ..Default::default()
    };
    if !path.exists() {
        return Ok(report);
    }
    let conn = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(StdDuration::from_secs(2))?;
    let has_table: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='command_runs')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    if !has_table {
        return Ok(report);
    }

    let mut clauses = Vec::new();
    let mut values: Vec<String> = Vec::new();
    if let Some(ref since) = filter.since_rfc3339 {
        clauses.push("ts >= ?");
        values.push(since.clone());
    }
    if let Some(ref pid) = filter.project_id {
        clauses.push("project_id = ?");
        values.push(pid.clone());
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT command, duration_ms, input_tokens, output_tokens, tokens_exact,
                cache_hits, cache_misses, cache_detail, result_count, exit_code
         FROM command_runs{where_sql}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let params_iter = rusqlite::params_from_iter(values.iter());
    let rows = stmt.query_map(params_iter, |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?.max(0) as u64,
            row.get::<_, i64>(2)?.max(0) as u64,
            row.get::<_, i64>(3)?.max(0) as u64,
            row.get::<_, i64>(4)? != 0,
            row.get::<_, i64>(5)?.max(0) as u64,
            row.get::<_, i64>(6)?.max(0) as u64,
            row.get::<_, String>(7)?,
            row.get::<_, Option<i64>>(8)?.map(|v| v.max(0) as u64),
            row.get::<_, i32>(9)?,
        ))
    })?;

    let mut by_cmd: BTreeMap<String, CmdAcc> = BTreeMap::new();
    let mut by_cache: BTreeMap<String, [u64; 2]> = BTreeMap::new();
    let mut queries_measured = 0u64;
    let mut non_empty_queries = 0u64;

    for row in rows {
        let (
            cmd,
            duration_ms,
            input_tokens,
            output_tokens,
            tokens_exact,
            cache_hits,
            cache_misses,
            cache_detail,
            result_count,
            exit_code,
        ) = row?;
        report.total_calls += 1;
        if exit_code != 0 {
            report.error_calls += 1;
        }
        report.total_input_tokens += input_tokens;
        report.total_output_tokens += output_tokens;
        if tokens_exact {
            report.exact_token_calls += 1;
        }
        report.total_cache_hits += cache_hits;
        report.total_cache_misses += cache_misses;

        if let Ok(detail) = serde_json::from_str::<BTreeMap<String, [u64; 2]>>(&cache_detail) {
            for (kind, [hits, misses]) in detail {
                let slot = by_cache.entry(kind).or_default();
                slot[0] += hits;
                slot[1] += misses;
            }
        }

        let acc = by_cmd.entry(cmd).or_default();
        acc.calls += 1;
        if exit_code != 0 {
            acc.errors += 1;
        }
        acc.durations.push(duration_ms);
        acc.input_tokens += input_tokens;
        acc.output_tokens += output_tokens;
        acc.cache_hits += cache_hits;
        acc.cache_misses += cache_misses;
        if let Some(count) = result_count {
            acc.result_calls += 1;
            acc.result_sum += count;
            if count == 0 {
                acc.empty_results += 1;
            }
            queries_measured += 1;
            if count > 0 {
                non_empty_queries += 1;
            }
        }
    }

    let mut commands: Vec<CommandStats> = by_cmd
        .into_iter()
        .map(|(command, mut acc)| {
            acc.durations.sort_unstable();
            let sum_ms: u64 = acc.durations.iter().sum();
            let denom = acc.calls.max(1) as f64;
            CommandStats {
                command,
                calls: acc.calls,
                errors: acc.errors,
                avg_ms: sum_ms as f64 / denom,
                p50_ms: percentile_u64(&acc.durations, 0.50),
                p95_ms: percentile_u64(&acc.durations, 0.95),
                avg_input_tokens: acc.input_tokens as f64 / denom,
                avg_output_tokens: acc.output_tokens as f64 / denom,
                total_output_tokens: acc.output_tokens,
                cache_hits: acc.cache_hits,
                cache_misses: acc.cache_misses,
                cache_hit_rate: ratio(acc.cache_hits, acc.cache_hits + acc.cache_misses),
                empty_result_rate: ratio(acc.empty_results, acc.result_calls),
                avg_results: (acc.result_calls > 0)
                    .then(|| acc.result_sum as f64 / acc.result_calls as f64),
            }
        })
        .collect();
    commands.sort_by(|a, b| b.calls.cmp(&a.calls).then_with(|| a.command.cmp(&b.command)));

    let cache_by_kind = by_cache
        .into_iter()
        .map(|(kind, [hits, misses])| CacheKindStats {
            kind,
            hits,
            misses,
            hit_rate: ratio(hits, hits + misses),
        })
        .collect();

    report.error_rate = ratio(report.error_calls, report.total_calls);
    report.cache_hit_rate = ratio(
        report.total_cache_hits,
        report.total_cache_hits + report.total_cache_misses,
    );
    report.commands = commands;
    report.cache_by_kind = cache_by_kind;
    report.usefulness.queries_measured = queries_measured;
    report.usefulness.non_empty_query_rate = ratio(non_empty_queries, queries_measured);
    Ok(report)
}

pub fn session_seen_map(session_key: &str, project_id: &str) -> std::collections::HashMap<String, String> {
    session_seen_map_at(&telemetry_db_path(), session_key, project_id)
}

pub fn session_seen_map_at(
    path: &Path,
    session_key: &str,
    project_id: &str,
) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let Some(conn) = open_db_ro(path) else {
        return out;
    };
    let cutoff = (Utc::now() - Duration::hours(12)).to_rfc3339();
    let Ok(mut stmt) = conn.prepare(
        "SELECT memory_id, updated_at FROM session_seen
         WHERE session_key = ?1 AND project_id = ?2 AND delivered_at >= ?3",
    ) else {
        return out;
    };
    if let Ok(rows) = stmt.query_map(params![session_key, project_id, cutoff], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    }) {
        for row in rows.flatten() {
            out.insert(row.0, row.1);
        }
    }
    out
}

pub fn record_session_delivered(
    session_key: &str,
    project_id: &str,
    items: &[(String, String)],
) -> Result<(), rusqlite::Error> {
    if items.is_empty() {
        return Ok(());
    }
    record_session_delivered_at(&telemetry_db_path(), session_key, project_id, items)
}

pub fn record_session_delivered_at(
    path: &Path,
    session_key: &str,
    project_id: &str,
    items: &[(String, String)],
) -> Result<(), rusqlite::Error> {
    let mut conn = open_db(path)?;
    let now = Utc::now().to_rfc3339();
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO session_seen (session_key, project_id, memory_id, updated_at, delivered_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(session_key, project_id, memory_id)
             DO UPDATE SET updated_at = excluded.updated_at, delivered_at = excluded.delivered_at",
        )?;
        for (mem_id, updated_at) in items {
            stmt.execute(params![session_key, project_id, mem_id, updated_at, &now])?;
        }
    }
    let cutoff = (Utc::now() - Duration::hours(24)).to_rfc3339();
    let _ = tx.execute("DELETE FROM session_seen WHERE delivered_at < ?1", params![cutoff]);
    tx.commit()?;
    Ok(())
}

pub fn reset_session(session_key: &str, project_id: Option<&str>) -> Result<usize, rusqlite::Error> {
    reset_session_at(&telemetry_db_path(), session_key, project_id)
}

pub fn reset_session_at(
    path: &Path,
    session_key: &str,
    project_id: Option<&str>,
) -> Result<usize, rusqlite::Error> {
    reset_session_table_at(path, "session_seen", session_key, project_id)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Handoff {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub summary: String,
    pub next_steps: String,
    pub files: Vec<String>,
    pub status: String,
    pub from_agent: String,
    pub claimed_by: String,
    pub created_at: String,
    pub updated_at: String,
}

#[allow(clippy::too_many_arguments)]
pub fn save_handoff(
    project_id: &str,
    title: &str,
    summary: &str,
    next_steps: &str,
    files: &[String],
    from_agent: &str,
) -> Result<Handoff, rusqlite::Error> {
    save_handoff_at(
        &telemetry_db_path(),
        project_id,
        title,
        summary,
        next_steps,
        files,
        from_agent,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn save_handoff_at(
    path: &Path,
    project_id: &str,
    title: &str,
    summary: &str,
    next_steps: &str,
    files: &[String],
    from_agent: &str,
) -> Result<Handoff, rusqlite::Error> {
    let conn = open_db(path)?;
    let now = Utc::now().to_rfc3339();
    let id = uuid::Uuid::new_v4().to_string().chars().take(8).collect::<String>();
    let files_json = serde_json::to_string(files).unwrap_or_else(|_| "[]".into());
    conn.execute(
        "INSERT INTO handoffs(id, project_id, title, summary, next_steps, files_json, status, from_agent, claimed_by, created_at, updated_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, 'open', ?7, '', ?8, ?8)",
        params![id, project_id, title, summary, next_steps, files_json, from_agent, now],
    )?;
    Ok(Handoff {
        id,
        project_id: project_id.into(),
        title: title.into(),
        summary: summary.into(),
        next_steps: next_steps.into(),
        files: files.to_vec(),
        status: "open".into(),
        from_agent: from_agent.into(),
        claimed_by: String::new(),
        created_at: now.clone(),
        updated_at: now,
    })
}

pub fn list_handoffs(project_id: &str, include_done: bool) -> Result<Vec<Handoff>, rusqlite::Error> {
    list_handoffs_at(&telemetry_db_path(), project_id, include_done)
}

pub fn list_handoffs_at(
    path: &Path,
    project_id: &str,
    include_done: bool,
) -> Result<Vec<Handoff>, rusqlite::Error> {
    let Some(conn) = open_db_ro(path) else {
        return Ok(Vec::new());
    };
    let sql = if include_done {
        "SELECT id, project_id, title, summary, next_steps, files_json, status, from_agent, claimed_by, created_at, updated_at
         FROM handoffs WHERE project_id = ?1 ORDER BY updated_at DESC LIMIT 50"
    } else {
        "SELECT id, project_id, title, summary, next_steps, files_json, status, from_agent, claimed_by, created_at, updated_at
         FROM handoffs WHERE project_id = ?1 AND status != 'done' ORDER BY updated_at DESC LIMIT 50"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([project_id], |r| {
        let files_json: String = r.get(5)?;
        let files: Vec<String> = serde_json::from_str(&files_json).unwrap_or_default();
        Ok(Handoff {
            id: r.get(0)?,
            project_id: r.get(1)?,
            title: r.get(2)?,
            summary: r.get(3)?,
            next_steps: r.get(4)?,
            files,
            status: r.get(6)?,
            from_agent: r.get(7)?,
            claimed_by: r.get(8)?,
            created_at: r.get(9)?,
            updated_at: r.get(10)?,
        })
    })?;
    rows.collect()
}

pub fn claim_handoff(id_or_prefix: &str, agent: &str) -> Result<bool, rusqlite::Error> {
    claim_handoff_at(&telemetry_db_path(), id_or_prefix, agent)
}

pub fn claim_handoff_at(path: &Path, id_or_prefix: &str, agent: &str) -> Result<bool, rusqlite::Error> {
    if !path.exists() {
        return Ok(false);
    }
    let conn = open_db(path)?;
    let now = Utc::now().to_rfc3339();
    let pattern = escape_like_prefix(id_or_prefix);
    let updated = conn.execute(
        "UPDATE handoffs SET status='claimed', claimed_by=?1, updated_at=?2 WHERE id LIKE ?3 ESCAPE '\\'",
        params![agent, now, pattern],
    )?;
    Ok(updated > 0)
}

pub fn complete_handoff(id_or_prefix: &str) -> Result<bool, rusqlite::Error> {
    complete_handoff_at(&telemetry_db_path(), id_or_prefix)
}

pub fn complete_handoff_at(path: &Path, id_or_prefix: &str) -> Result<bool, rusqlite::Error> {
    if !path.exists() {
        return Ok(false);
    }
    let conn = open_db(path)?;
    let now = Utc::now().to_rfc3339();
    let pattern = escape_like_prefix(id_or_prefix);
    let updated = conn.execute(
        "UPDATE handoffs SET status='done', updated_at=?1 WHERE id LIKE ?2 ESCAPE '\\'",
        params![now, pattern],
    )?;
    Ok(updated > 0)
}

pub fn record_file_read(
    session_key: &str,
    project_id: &str,
    file_path: &str,
    file_stamp: &str,
) -> Result<(), rusqlite::Error> {
    record_file_read_at(&telemetry_db_path(), session_key, project_id, file_path, file_stamp)
}

pub fn record_file_read_at(
    path: &Path,
    session_key: &str,
    project_id: &str,
    file_path: &str,
    file_stamp: &str,
) -> Result<(), rusqlite::Error> {
    let conn = open_db(path)?;
    let now = Utc::now();
    let now_s = now.to_rfc3339();
    let cutoff = (now - Duration::hours(12)).to_rfc3339();
    conn.execute(
        "INSERT INTO session_reads(session_key, project_id, file_path, file_stamp, read_at)
         VALUES(?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(session_key, project_id, file_path)
         DO UPDATE SET file_stamp=excluded.file_stamp, read_at=excluded.read_at",
        params![session_key, project_id, file_path, file_stamp, now_s],
    )?;
    let _ = conn.execute("DELETE FROM session_reads WHERE read_at < ?1", params![cutoff]);
    Ok(())
}

pub fn session_read_files(session_key: &str, project_id: &str) -> std::collections::HashMap<String, String> {
    session_read_files_at(&telemetry_db_path(), session_key, project_id)
}

pub fn session_read_files_at(
    path: &Path,
    session_key: &str,
    project_id: &str,
) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let Some(conn) = open_db_ro(path) else {
        return map;
    };
    let cutoff = (Utc::now() - Duration::hours(12)).to_rfc3339();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT file_path, file_stamp FROM session_reads
         WHERE session_key = ?1 AND project_id = ?2 AND read_at >= ?3",
    ) {
        if let Ok(rows) = stmt.query_map(params![session_key, project_id, cutoff], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        }) {
            for row in rows.flatten() {
                map.insert(row.0, row.1);
            }
        }
    }
    map
}

pub fn reset_session_reads(session_key: &str, project_id: Option<&str>) -> Result<usize, rusqlite::Error> {
    reset_session_reads_at(&telemetry_db_path(), session_key, project_id)
}

pub fn reset_session_reads_at(
    path: &Path,
    session_key: &str,
    project_id: Option<&str>,
) -> Result<usize, rusqlite::Error> {
    reset_session_table_at(path, "session_reads", session_key, project_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("aimem-telemetry-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[allow(clippy::too_many_arguments)]
    fn sample(ts: &str, cmd: &str, pid: &str, ms: u64, hits: u64, misses: u64, res: Option<u64>, exit: i32) -> CommandRun {
        let mut detail = BTreeMap::new();
        if hits > 0 || misses > 0 {
            detail.insert("graph_index".into(), [hits, misses]);
        }
        CommandRun {
            ts: ts.into(),
            command: cmd.into(),
            project_id: pid.into(),
            duration_ms: ms,
            input_bytes: 20,
            output_bytes: 120,
            input_tokens: 5,
            output_tokens: 30,
            tokens_exact: true,
            cache_hits: hits,
            cache_misses: misses,
            cache_detail: detail,
            result_count: res,
            exit_code: exit,
            model_mode: "semantic".into(),
            version: "0.9.0".into(),
        }
    }

    #[test]
    fn missing_db_returns_empty_report_without_creating_file() {
        let dir = temp_dir();
        let path = dir.join("telemetry.db");
        let rep = query_stats_at(&path, &StatsFilter::default()).unwrap();
        assert_eq!(rep.total_calls, 0);
        assert!(!path.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn record_query_filters_and_percentiles() {
        let dir = temp_dir();
        let path = dir.join("telemetry.db");
        record_run_at(&path, &sample("2026-12-25T10:00:00+00:00", "task", "p1", 500, 0, 1, Some(4), 0)).unwrap();
        record_run_at(&path, &sample("2026-12-26T08:00:00+00:00", "task", "p1", 100, 1, 0, Some(3), 0)).unwrap();
        record_run_at(&path, &sample("2026-12-26T09:00:00+00:00", "task", "p1", 200, 1, 0, Some(0), 0)).unwrap();
        record_run_at(&path, &sample("2026-12-26T10:00:00+00:00", "task", "p1", 300, 1, 0, Some(5), 1)).unwrap();
        record_run_at(&path, &sample("2026-12-26T11:00:00+00:00", "search", "p2", 40, 0, 0, Some(2), 0)).unwrap();

        let all = query_stats_at(&path, &StatsFilter::default()).unwrap();
        assert_eq!(all.total_calls, 5);
        assert_eq!(all.error_calls, 1);

        let today = query_stats_at(
            &path,
            &StatsFilter {
                since_rfc3339: Some("2026-12-26T00:00:00+00:00".into()),
                project_id: Some("p1".into()),
                window_label: "today".into(),
            },
        )
        .unwrap();
        assert_eq!(today.total_calls, 3);
        assert_eq!(today.commands.len(), 1);
        let task = &today.commands[0];
        assert_eq!(task.command, "task");
        assert_eq!(task.p50_ms, 200);
        assert_eq!(task.p95_ms, 300);
        assert!(task.p50_ms <= task.p95_ms);
        assert_eq!(task.cache_hits, 3);
        assert_eq!(task.cache_misses, 0);
        assert!((task.cache_hit_rate.unwrap() - 1.0).abs() < 1e-6);
        assert!((task.empty_result_rate.unwrap() - (1.0 / 3.0)).abs() < 1e-6);
        assert!((today.usefulness.non_empty_query_rate.unwrap() - (2.0 / 3.0)).abs() < 1e-6);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn memory_db_snapshot_remains_isolated_from_telemetry() {
        let dir = temp_dir();
        let mem_path = dir.join("memory.db");
        let tel_path = dir.join("telemetry.db");
        let db = crate::db::Database::open(&mem_path).unwrap();
        db.add_memory("global", "pref", "concise output", "", "user")
            .unwrap();
        let before = db.export_snapshot("t").unwrap();
        record_run_at(
            &tel_path,
            &sample("2026-12-26T12:00:00+00:00", "context", "global", 50, 1, 0, Some(1), 0),
        )
        .unwrap();
        let after = db.export_snapshot("t").unwrap();
        assert_eq!(before.projects.len(), after.projects.len());
        assert_eq!(before.memories.len(), after.memories.len());
        assert_eq!(before.memories[0].id, after.memories[0].id);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cache_counters_reset_and_snapshot() {
        reset_cache_counters();
        record_cache(CacheKind::TreeCache, true);
        record_cache(CacheKind::TreeCache, false);
        record_cache(CacheKind::LexiconCache, true);
        let snap = take_cache_snapshot();
        assert_eq!(snap.hits, 2);
        assert_eq!(snap.misses, 1);
        assert_eq!(snap.detail.get("tree_cache"), Some(&[1, 1]));
        assert_eq!(snap.detail.get("lexicon_cache"), Some(&[1, 0]));
        let empty = take_cache_snapshot();
        assert_eq!(empty.hits, 0);
        assert_eq!(empty.misses, 0);
    }

    #[test]
    fn percentile_handles_edge_cases() {
        assert_eq!(percentile_u64(&[], 0.5), 0);
        assert_eq!(percentile_u64(&[42], 0.95), 42);
        assert_eq!(percentile_u64(&[10, 20, 30, 40], 0.5), 20);
        assert_eq!(percentile_u64(&[10, 20, 30, 40], 0.95), 40);
    }

    #[test]
    fn session_delta_tracks_updates_and_resets() {
        let dir = temp_dir();
        let path = dir.join("telemetry.db");
        assert!(session_seen_map_at(&path, "s1", "p1").is_empty());
        record_session_delivered_at(
            &path,
            "s1",
            "p1",
            &[("m1".into(), "t1".into()), ("m2".into(), "t1".into())],
        )
        .unwrap();
        let seen = session_seen_map_at(&path, "s1", "p1");
        assert_eq!(seen.get("m1").map(String::as_str), Some("t1"));
        assert_eq!(seen.len(), 2);
        record_session_delivered_at(&path, "s1", "p1", &[("m1".into(), "t2".into())]).unwrap();
        assert_eq!(
            session_seen_map_at(&path, "s1", "p1").get("m1").map(String::as_str),
            Some("t2")
        );
        assert_eq!(reset_session_at(&path, "s1", Some("p1")).unwrap(), 2);
        assert!(session_seen_map_at(&path, "s1", "p1").is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn handoffs_and_session_reads_roundtrip() {
        let dir = temp_dir();
        let path = dir.join("telemetry.db");
        let h = save_handoff_at(
            &path,
            "proj",
            "Finish auth refresh",
            "Updated token parser",
            "Run integration tests",
            &["src/auth.rs".into()],
            "cursor",
        )
        .unwrap();
        assert_eq!(h.status, "open");
        assert_eq!(list_handoffs_at(&path, "proj", false).unwrap().len(), 1);
        assert!(claim_handoff_at(&path, &h.id, "claude").unwrap());
        let claimed = list_handoffs_at(&path, "proj", false).unwrap();
        assert_eq!(claimed[0].status, "claimed");
        assert_eq!(claimed[0].claimed_by, "claude");
        assert!(complete_handoff_at(&path, &h.id).unwrap());
        assert!(list_handoffs_at(&path, "proj", false).unwrap().is_empty());
        assert_eq!(list_handoffs_at(&path, "proj", true).unwrap().len(), 1);

        record_file_read_at(&path, "sess", "proj", "src/auth.rs", "100:1").unwrap();
        let reads = session_read_files_at(&path, "sess", "proj");
        assert_eq!(reads.get("src/auth.rs").map(String::as_str), Some("100:1"));
        assert_eq!(reset_session_reads_at(&path, "sess", Some("proj")).unwrap(), 1);
        assert!(session_read_files_at(&path, "sess", "proj").is_empty());
        let _ = fs::remove_dir_all(dir);
    }
}
