//! Local resident daemon (`127.0.0.1:0` loopback TCP, stdlib only).
//! Keeps semantic model, o200k_base tokenizer, graph vectors, and query cache in RAM,
//! watches active repositories for incremental updates, and transparently falls back
//! to direct CLI execution when unavailable.

use crate::tokens;
use aimem_core::{
    db::data_dir,
    graph,
    project::{changed_since, detect_project, git_head_rev},
    semantic,
    telemetry::{self, CacheKind},
};
use chrono::Utc;
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{BufRead, BufReader, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, RwLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_WATCHED: usize = 16;
const MAX_CACHE_ENTRIES: usize = 256;
const CONNECT_TIMEOUT: Duration = Duration::from_millis(100);
const IO_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Subcommand, Debug)]
pub enum Action {
    /// Start the background aimem daemon for the current AIMEM_DATA_DIR
    Start {
        /// Automatically stop after N idle minutes (0 = never)
        #[arg(long, default_value_t = 0)]
        idle_minutes: u64,
    },
    /// Stop the running daemon
    Stop,
    /// Show daemon health, warmup state, RAM caches, and watcher counters
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Run daemon in the foreground (used internally by `daemon start`)
    Serve {
        #[arg(long, default_value_t = 0)]
        idle_minutes: u64,
    },
}

#[derive(Debug, Clone, Default)]
pub(crate) struct CapturedOutput {
    pub stdout: String,
    pub stderr: String,
    pub result_count: Option<usize>,
    pub project_id: Option<String>,
    pub tokens_exact: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DaemonInfo {
    pid: u32,
    port: u16,
    token: String,
    version: String,
    started_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DaemonRequest {
    token: String,
    version: String,
    op: DaemonOp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum DaemonOp {
    Ping,
    Status,
    Shutdown,
    Context {
        mode: String,
        full: bool,
        smart: bool,
        delta: bool,
        session: Option<String>,
        reset_session: bool,
        query: String,
        strict: bool,
        no_git_hints: bool,
        kind: Option<String>,
        tag: Option<String>,
        code: bool,
        repo: Option<String>,
        project: Option<String>,
        cwd: Option<PathBuf>,
        limit: Option<usize>,
        max_chars: Option<usize>,
        token_budget: Option<usize>,
        tokens: bool,
        json: bool,
    },
    Search {
        query: String,
        mode: Option<String>,
        project_only: bool,
        project: Option<String>,
        cwd: Option<PathBuf>,
        kind: Option<String>,
        tag: Option<String>,
        include_inactive: bool,
        brief: bool,
        full: bool,
        limit: usize,
        json: bool,
    },
    Task {
        query: String,
        budget: usize,
        base: Option<String>,
        tokens: bool,
        json: bool,
        cwd: Option<PathBuf>,
    },
    CodeTree {
        cwd: Option<PathBuf>,
        json: bool,
    },
    CodeBrief {
        cwd: Option<PathBuf>,
        target: String,
        limit: usize,
        json: bool,
    },
    NotifyChange {
        cwd: PathBuf,
        files: Vec<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub(crate) struct DaemonResponse {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
    pub error: Option<String>,
    pub cache_hit: bool,
    pub result_count: Option<usize>,
    pub project_id: Option<String>,
    pub tokens_exact: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StatusPayload {
    pub running: bool,
    pub pid: u32,
    pub port: u16,
    pub version: String,
    pub uptime_secs: u64,
    pub tokenizer_ready: bool,
    pub model_ready: bool,
    pub model_mode: String,
    pub watched_projects: usize,
    pub cached_projects: usize,
    pub cached_vectors: usize,
    pub query_cache_entries: usize,
    pub query_cache_hits: u64,
    pub query_cache_misses: u64,
    pub bg_reindexes: u64,
}

#[derive(Clone)]
struct CacheEntry {
    stamp: String,
    stdout: String,
    stderr: String,
    result_count: Option<usize>,
    project_id: Option<String>,
    tokens_exact: bool,
    last_used: u64,
}

#[derive(Default)]
struct QueryCache {
    seq: u64,
    entries: HashMap<String, CacheEntry>,
}

impl QueryCache {
    fn get(&mut self, key: &str, stamp: &str) -> Option<CacheEntry> {
        let entry = self.entries.get_mut(key)?;
        if entry.stamp != stamp {
            return None;
        }
        self.seq += 1;
        entry.last_used = self.seq;
        Some(entry.clone())
    }

    fn insert(&mut self, key: String, mut entry: CacheEntry) {
        self.seq += 1;
        entry.last_used = self.seq;
        if self.entries.len() >= MAX_CACHE_ENTRIES && !self.entries.contains_key(&key) {
            if let Some(evict) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&evict);
            }
        }
        self.entries.insert(key, entry);
    }

    fn invalidate_project(&mut self, pid: &str) {
        self.entries
            .retain(|_, entry| entry.project_id.as_deref() != Some(pid));
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

struct WatchedProject {
    root: PathBuf,
    head: Option<String>,
    dirty_stamps: HashMap<String, String>,
    last_verified: Instant,
    dirty_digest: String,
}

struct ServerState {
    port: u16,
    token: String,
    started_at: Instant,
    last_activity_secs: AtomicU64,
    shutdown: AtomicBool,
    tokenizer_ready: AtomicBool,
    model_ready: AtomicBool,
    query_hits: AtomicU64,
    query_misses: AtomicU64,
    bg_reindexes: AtomicU64,
    cache: Mutex<QueryCache>,
    watched: RwLock<HashMap<String, WatchedProject>>,
}

struct DaemonFileGuard(PathBuf);

impl Drop for DaemonFileGuard {
    fn drop(&mut self) {
        if let Ok(raw) = fs::read_to_string(&self.0) {
            if let Ok(info) = serde_json::from_str::<DaemonInfo>(&raw) {
                if info.pid == std::process::id() {
                    let _ = fs::remove_file(&self.0);
                }
            }
        }
    }
}

pub(crate) fn daemon_info_path() -> PathBuf {
    data_dir().join("daemon.json")
}

fn is_disabled() -> bool {
    std::env::var("AIMEM_NO_DAEMON")
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

fn gen_token() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let stack_marker = &nanos as *const u128 as usize;
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let hash = Sha256::new()
        .chain_update(nanos.to_le_bytes())
        .chain_update(std::process::id().to_le_bytes())
        .chain_update(seq.to_le_bytes())
        .chain_update(stack_marker.to_le_bytes())
        .finalize();
    format!("{:x}", hash)
}

fn file_stamp(path: &Path) -> String {
    match fs::metadata(path) {
        Ok(m) => {
            let ns = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            format!("{}:{ns}", m.len())
        }
        Err(_) => "-".into(),
    }
}

fn graph_path(id: &str) -> PathBuf {
    let hash = format!("{:x}", Sha256::digest(id.as_bytes()));
    data_dir().join("graphs").join(format!("{hash}.sqlite"))
}

fn memory_stamp() -> String {
    let dir = data_dir();
    let wal_path = dir.join("memory.db-wal");
    let wal_stamp = match fs::metadata(&wal_path) {
        Ok(m) if m.len() == 0 => "-".to_string(),
        _ => file_stamp(&wal_path),
    };
    format!("{}|{wal_stamp}", file_stamp(&dir.join("memory.db")))
}

fn git_dirty_stamps(root: &Path) -> (Option<String>, HashMap<String, String>, String) {
    let head = git_head_rev(root);
    let files = changed_since(root, None, false).unwrap_or_default();
    let mut map = HashMap::with_capacity(files.len());
    let mut hasher = Sha256::new();
    if let Some(ref h) = head {
        hasher.update(h.as_bytes());
    }
    for rel in files {
        let st = file_stamp(&root.join(&rel));
        hasher.update(rel.as_bytes());
        hasher.update(b"=");
        hasher.update(st.as_bytes());
        hasher.update(b"\n");
        map.insert(rel, st);
    }
    (head, map, format!("{:x}", hasher.finalize()))
}

fn sorted_dirty_files(map: &HashMap<String, String>) -> Vec<String> {
    let mut files: Vec<String> = map.keys().cloned().collect();
    files.sort_unstable();
    files
}

fn register_watched(state: &ServerState, pid: &str, root: &Path) -> (String, bool, Vec<String>) {
    // Returns `(dirty_digest, verified_recently, dirty_files)`.
    if let Ok(map) = state.watched.read() {
        if let Some(w) = map.get(pid) {
            if w.last_verified.elapsed() < Duration::from_millis(2500) {
                return (
                    w.dirty_digest.clone(),
                    true,
                    sorted_dirty_files(&w.dirty_stamps),
                );
            }
        }
    }
    let (head, dirty_stamps, dirty_digest) = git_dirty_stamps(root);
    let dirty_files = sorted_dirty_files(&dirty_stamps);
    let mut verified_recently = false;
    if let Ok(mut map) = state.watched.write() {
        if let Some(existing) = map.get_mut(pid) {
            let same_state = existing.head == head && existing.dirty_stamps == dirty_stamps;
            if same_state && existing.last_verified.elapsed() < Duration::from_secs(10) {
                verified_recently = true;
            }
            existing.head = head;
            existing.dirty_stamps = dirty_stamps;
            existing.dirty_digest = dirty_digest.clone();
            existing.last_verified = Instant::now();
        } else {
            if map.len() >= MAX_WATCHED {
                if let Some(evict) = map.keys().next().cloned() {
                    map.remove(&evict);
                }
            }
            map.insert(
                pid.to_string(),
                WatchedProject {
                    root: root.to_path_buf(),
                    head,
                    dirty_stamps,
                    last_verified: Instant::now(),
                    dirty_digest: dirty_digest.clone(),
                },
            );
        }
    }
    (dirty_digest, verified_recently, dirty_files)
}

fn run_watcher_tick(state: &ServerState) {
    let snapshot: Vec<(String, PathBuf, Option<String>, HashMap<String, String>)> = {
        let Ok(map) = state.watched.read() else {
            return;
        };
        map.iter()
            .map(|(id, w)| (id.clone(), w.root.clone(), w.head.clone(), w.dirty_stamps.clone()))
            .collect()
    };
    for (pid, root, prev_head, prev_dirty) in snapshot {
        if state.shutdown.load(Ordering::Relaxed) {
            return;
        }
        let (head, cur_dirty, digest) = git_dirty_stamps(&root);
        if head == prev_head && cur_dirty == prev_dirty {
            if let Ok(mut map) = state.watched.write() {
                if let Some(entry) = map.get_mut(&pid) {
                    entry.last_verified = Instant::now();
                }
            }
            continue;
        }
        let mut changed = HashSet::new();
        for (path, st) in &cur_dirty {
            if prev_dirty.get(path) != Some(st) {
                changed.insert(path.clone());
            }
        }
        for path in prev_dirty.keys() {
            if !cur_dirty.contains_key(path) {
                changed.insert(path.clone());
            }
        }
        let updated_ok = if head != prev_head || changed.len() > 20 {
            graph::index(&root, &pid, false).is_ok()
        } else if !changed.is_empty() {
            let list: Vec<String> = changed.into_iter().collect();
            graph::index_files(&root, &pid, &list).is_ok()
        } else {
            false
        };
        if updated_ok {
            state.bg_reindexes.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut cache) = state.cache.lock() {
                cache.invalidate_project(&pid);
            }
        }
        if let Ok(mut map) = state.watched.write() {
            if let Some(entry) = map.get_mut(&pid) {
                entry.head = head;
                entry.dirty_stamps = cur_dirty;
                entry.dirty_digest = digest;
                entry.last_verified = Instant::now();
            }
        }
    }
}

fn cache_key(op: &DaemonOp) -> Option<String> {
    match op {
        DaemonOp::Context {
            delta: true, ..
        }
        | DaemonOp::Context {
            reset_session: true,
            ..
        } => None,
        DaemonOp::Ping
        | DaemonOp::Status
        | DaemonOp::Shutdown
        | DaemonOp::NotifyChange { .. } => None,
        _ => serde_json::to_string(op).ok(),
    }
}

fn request_stamp(op: &DaemonOp, state: &ServerState) -> (String, bool, Option<Vec<String>>) {
    let mem = memory_stamp();
    match op {
        DaemonOp::Task { cwd, base, .. } => {
            let proj = detect_project(cwd.as_deref());
            let (dirty, fresh_hint, dirty_files) = register_watched(state, &proj.id, &proj.root_path);
            let gs = file_stamp(&graph_path(&proj.id));
            let prefetched = if base.is_none() {
                Some(dirty_files)
            } else {
                None
            };
            (format!("{mem}|{gs}|{dirty}"), fresh_hint, prefetched)
        }
        DaemonOp::CodeTree { cwd, .. } | DaemonOp::CodeBrief { cwd, .. } => {
            let proj = detect_project(cwd.as_deref());
            let (dirty, fresh_hint, _) = register_watched(state, &proj.id, &proj.root_path);
            let gs = file_stamp(&graph_path(&proj.id));
            (format!("{mem}|{gs}|{dirty}"), fresh_hint, None)
        }
        DaemonOp::Context { cwd, code, .. } => {
            let proj = detect_project(cwd.as_deref());
            let gs = if *code {
                file_stamp(&graph_path(&proj.id))
            } else {
                String::new()
            };
            (format!("{mem}|{gs}|{}", proj.id), false, None)
        }
        DaemonOp::Search { cwd, .. } => {
            let proj = detect_project(cwd.as_deref());
            (format!("{mem}|{}", proj.id), false, None)
        }
        _ => (mem, false, None),
    }
}

fn execute_op(op: DaemonOp, state: &ServerState) -> DaemonResponse {
    state
        .last_activity_secs
        .store(state.started_at.elapsed().as_secs(), Ordering::Relaxed);

    if matches!(op, DaemonOp::Ping) {
        return DaemonResponse {
            ok: true,
            stdout: "pong".into(),
            ..Default::default()
        };
    }
    if matches!(op, DaemonOp::Shutdown) {
        state.shutdown.store(true, Ordering::Relaxed);
        return DaemonResponse {
            ok: true,
            stdout: "stopping".into(),
            ..Default::default()
        };
    }
    if matches!(op, DaemonOp::Status) {
        let (cached_projects, cached_vectors) = graph::memory_cache_stats();
        let watched_projects = state.watched.read().map(|m| m.len()).unwrap_or(0);
        let query_cache_entries = state.cache.lock().map(|c| c.len()).unwrap_or(0);
        let payload = StatusPayload {
            running: true,
            pid: std::process::id(),
            port: state.port,
            version: env!("CARGO_PKG_VERSION").into(),
            uptime_secs: state.started_at.elapsed().as_secs(),
            tokenizer_ready: state.tokenizer_ready.load(Ordering::Relaxed),
            model_ready: state.model_ready.load(Ordering::Relaxed),
            model_mode: semantic::model_mode().into(),
            watched_projects,
            cached_projects,
            cached_vectors,
            query_cache_entries,
            query_cache_hits: state.query_hits.load(Ordering::Relaxed),
            query_cache_misses: state.query_misses.load(Ordering::Relaxed),
            bg_reindexes: state.bg_reindexes.load(Ordering::Relaxed),
        };
        return DaemonResponse {
            ok: true,
            stdout: serde_json::to_string(&payload).unwrap_or_default(),
            ..Default::default()
        };
    }
    if let DaemonOp::NotifyChange { cwd, files } = op {
        let proj = detect_project(Some(&cwd));
        let res = graph::index_files(&proj.root_path, &proj.id, &files);
        if res.is_ok() {
            state.bg_reindexes.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut cache) = state.cache.lock() {
                cache.invalidate_project(&proj.id);
            }
        }
        return match res {
            Ok(n) => DaemonResponse {
                ok: true,
                stdout: format!("{n}"),
                project_id: Some(proj.id),
                ..Default::default()
            },
            Err(e) => DaemonResponse {
                ok: false,
                error: Some(e.to_string()),
                ..Default::default()
            },
        };
    }

    let key = cache_key(&op);
    let (stamp, skip_verify, prefetched_changes) = request_stamp(&op, state);
    if let Some(ref k) = key {
        if let Ok(mut cache) = state.cache.lock() {
            if let Some(hit) = cache.get(k, &stamp) {
                state.query_hits.fetch_add(1, Ordering::Relaxed);
                return DaemonResponse {
                    ok: true,
                    stdout: hit.stdout,
                    stderr: hit.stderr,
                    error: None,
                    cache_hit: true,
                    result_count: hit.result_count,
                    project_id: hit.project_id,
                    tokens_exact: hit.tokens_exact,
                };
            }
        }
    }
    state.query_misses.fetch_add(1, Ordering::Relaxed);

    let result: Result<CapturedOutput, String> = match op {
        DaemonOp::Context {
            mode,
            full,
            smart,
            delta,
            session,
            reset_session,
            query,
            strict,
            no_git_hints,
            kind,
            tag,
            code,
            repo,
            project,
            cwd,
            limit,
            max_chars,
            token_budget,
            tokens,
            json,
        } => crate::render_context(
            &mode,
            full,
            smart,
            delta,
            session,
            reset_session,
            query,
            strict,
            no_git_hints,
            kind,
            tag,
            code,
            repo,
            project,
            cwd,
            limit,
            max_chars,
            token_budget,
            tokens,
            json,
        ),
        DaemonOp::Search {
            query,
            mode,
            project_only,
            project,
            cwd,
            kind,
            tag,
            include_inactive,
            brief,
            full,
            limit,
            json,
        } => crate::render_search(
            query,
            mode.as_deref(),
            project_only,
            project,
            cwd,
            kind,
            tag,
            include_inactive,
            brief,
            full,
            limit,
            json,
        ),
        DaemonOp::Task {
            query,
            budget,
            base,
            tokens,
            json,
            cwd,
        } => crate::assistant::render_task(
            &query,
            budget,
            base.as_deref(),
            tokens,
            json,
            cwd.as_deref(),
            skip_verify,
            prefetched_changes,
        ),
        DaemonOp::CodeTree { cwd, json } => {
            crate::code::render_tree(cwd.as_deref(), json, skip_verify).map_err(|e| e.to_string())
        }
        DaemonOp::CodeBrief {
            cwd,
            target,
            limit,
            json,
        } => crate::code::render_brief(cwd.as_deref(), &target, limit, json, skip_verify)
            .map_err(|e| e.to_string()),
        _ => unreachable!(),
    };

    match result {
        Ok(cap) => {
            if let Some(k) = key {
                if let Ok(mut cache) = state.cache.lock() {
                    cache.insert(
                        k,
                        CacheEntry {
                            stamp,
                            stdout: cap.stdout.clone(),
                            stderr: cap.stderr.clone(),
                            result_count: cap.result_count,
                            project_id: cap.project_id.clone(),
                            tokens_exact: cap.tokens_exact,
                            last_used: 0,
                        },
                    );
                }
            }
            DaemonResponse {
                ok: true,
                stdout: cap.stdout,
                stderr: cap.stderr,
                error: None,
                cache_hit: false,
                result_count: cap.result_count,
                project_id: cap.project_id,
                tokens_exact: cap.tokens_exact,
            }
        }
        Err(err) => DaemonResponse {
            ok: false,
            error: Some(err),
            ..Default::default()
        },
    }
}

fn handle_client(mut stream: TcpStream, state: &ServerState) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
        return;
    }
    let req: DaemonRequest = match serde_json::from_str(&line) {
        Ok(r) => r,
        Err(e) => {
            let resp = DaemonResponse {
                ok: false,
                error: Some(format!("Invalid request: {e}")),
                ..Default::default()
            };
            let _ = writeln!(stream, "{}", serde_json::to_string(&resp).unwrap_or_default());
            return;
        }
    };
    let resp = if req.token != state.token || req.version != env!("CARGO_PKG_VERSION") {
        DaemonResponse {
            ok: false,
            error: Some("Unauthorized or version mismatch".into()),
            ..Default::default()
        }
    } else {
        execute_op(req.op, state)
    };
    let _ = writeln!(stream, "{}", serde_json::to_string(&resp).unwrap_or_default());
    let _ = stream.flush();
}

pub fn serve(idle_minutes: u64) -> Result<(), String> {
    graph::enable_memory_cache(true);
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("Failed to bind daemon socket: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| e.to_string())?
        .port();
    listener
        .set_nonblocking(true)
        .map_err(|e| e.to_string())?;

    let token = gen_token();
    let info = DaemonInfo {
        pid: std::process::id(),
        port,
        token: token.clone(),
        version: env!("CARGO_PKG_VERSION").into(),
        started_at: Utc::now().to_rfc3339(),
    };
    let info_path = daemon_info_path();
    let info_bytes = serde_json::to_vec(&info).map_err(|e| e.to_string())?;
    aimem_core::inbox::write_atomic(&info_path, &info_bytes).map_err(|e| e.to_string())?;
    let _guard = DaemonFileGuard(info_path);

    let state = Arc::new(ServerState {
        port,
        token,
        started_at: Instant::now(),
        last_activity_secs: AtomicU64::new(0),
        shutdown: AtomicBool::new(false),
        tokenizer_ready: AtomicBool::new(false),
        model_ready: AtomicBool::new(false),
        query_hits: AtomicU64::new(0),
        query_misses: AtomicU64::new(0),
        bg_reindexes: AtomicU64::new(0),
        cache: Mutex::new(QueryCache::default()),
        watched: RwLock::new(HashMap::new()),
    });

    // Warm up tokenizer and semantic model once in the background so ping answers immediately.
    let warm_state = Arc::clone(&state);
    std::thread::spawn(move || {
        let _ = tiktoken_rs::o200k_base_singleton();
        tokens::mark_loaded();
        warm_state.tokenizer_ready.store(true, Ordering::Relaxed);
        let ready = semantic::warmup();
        warm_state.model_ready.store(ready, Ordering::Relaxed);
    });

    // Background watcher thread for incremental code indexing & cache invalidation.
    let watch_state = Arc::clone(&state);
    let watcher = std::thread::spawn(move || {
        while !watch_state.shutdown.load(Ordering::Relaxed) {
            for _ in 0..10 {
                if watch_state.shutdown.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            run_watcher_tick(&watch_state);
        }
    });

    let idle_limit = (idle_minutes > 0).then_some(idle_minutes * 60);
    while !state.shutdown.load(Ordering::Relaxed) {
        if let Some(limit_secs) = idle_limit {
            let idle = state
                .started_at
                .elapsed()
                .as_secs()
                .saturating_sub(state.last_activity_secs.load(Ordering::Relaxed));
            if idle >= limit_secs {
                state.shutdown.store(true, Ordering::Relaxed);
                break;
            }
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let st = Arc::clone(&state);
                std::thread::spawn(move || handle_client(stream, &st));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    let _ = watcher.join();
    Ok(())
}

fn load_info() -> Option<DaemonInfo> {
    let raw = fs::read_to_string(daemon_info_path()).ok()?;
    let info: DaemonInfo = serde_json::from_str(&raw).ok()?;
    if info.version != env!("CARGO_PKG_VERSION") {
        return None;
    }
    Some(info)
}

fn send_raw(info: &DaemonInfo, op: &DaemonOp) -> Option<Result<DaemonResponse, String>> {
    let addr = SocketAddr::from(([127, 0, 0, 1], info.port));
    let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).ok()?;
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let req = DaemonRequest {
        token: info.token.clone(),
        version: env!("CARGO_PKG_VERSION").into(),
        op: op.clone(),
    };
    let line = serde_json::to_string(&req).ok()?;
    if writeln!(stream, "{line}").is_err() || stream.flush().is_err() {
        return None;
    }
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    if reader.read_line(&mut resp_line).is_err() || resp_line.trim().is_empty() {
        return None;
    }
    let resp: DaemonResponse = serde_json::from_str(&resp_line).ok()?;
    Some(Ok(resp))
}

/// Attempt to satisfy an operation via the running daemon and return its stdout directly.
pub(crate) fn try_call_raw(op: &DaemonOp) -> Option<Result<String, String>> {
    if is_disabled() {
        return None;
    }
    let info = load_info()?;
    let resp = match send_raw(&info, op)? {
        Ok(r) => r,
        Err(_) => return None,
    };
    if !resp.ok {
        return Some(Err(resp.error.unwrap_or_else(|| "Daemon error".into())));
    }
    telemetry::record_cache(CacheKind::DaemonQuery, resp.cache_hit);
    Some(Ok(resp.stdout))
}

/// Attempt to satisfy a CLI operation via the running daemon.
/// Returns `None` when disabled or unavailable so the caller falls back cleanly.
pub(crate) fn try_call(op: DaemonOp) -> Option<Result<(), String>> {
    if is_disabled() {
        return None;
    }
    let info = load_info()?;
    let resp = match send_raw(&info, &op)? {
        Ok(r) => r,
        Err(_) => return None,
    };
    if !resp.ok {
        return Some(Err(resp.error.unwrap_or_else(|| "Daemon error".into())));
    }
    telemetry::record_cache(CacheKind::DaemonQuery, resp.cache_hit);
    if let Some(ref pid) = resp.project_id {
        crate::stats::set_project(pid);
    }
    if let Some(count) = resp.result_count {
        crate::stats::record_results(count);
    }
    if !resp.stderr.is_empty() {
        eprint!("{}", resp.stderr);
    }
    if !resp.stdout.is_empty() {
        crate::stats::emit_stdout(&resp.stdout);
    }
    Some(Ok(()))
}

#[cfg(windows)]
fn spawn_detached_daemon(exe: &Path, idle_minutes: u64) -> Result<(), String> {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    #[repr(C)]
    struct StartupInfoW {
        cb: u32,
        lp_reserved: *mut u16,
        lp_desktop: *mut u16,
        lp_title: *mut u16,
        dw_x: u32,
        dw_y: u32,
        dw_x_size: u32,
        dw_y_size: u32,
        dw_x_count_chars: u32,
        dw_y_count_chars: u32,
        dw_fill_attribute: u32,
        dw_flags: u32,
        w_show_window: u16,
        cb_reserved2: u16,
        lp_reserved2: *mut u8,
        h_std_input: *mut c_void,
        h_std_output: *mut c_void,
        h_std_error: *mut c_void,
    }

    #[repr(C)]
    struct ProcessInformation {
        h_process: *mut c_void,
        h_thread: *mut c_void,
        dw_process_id: u32,
        dw_thread_id: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateProcessW(
            lp_application_name: *const u16,
            lp_command_line: *mut u16,
            lp_process_attributes: *const c_void,
            lp_thread_attributes: *const c_void,
            b_inherit_handles: i32,
            dw_creation_flags: u32,
            lp_environment: *mut c_void,
            lp_current_directory: *const u16,
            lp_startup_info: *const StartupInfoW,
            lp_process_information: *mut ProcessInformation,
        ) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut cmd_line: Vec<u16> = format!(
        "\"{}\" daemon serve --idle-minutes {idle_minutes}\0",
        exe.display()
    )
    .encode_utf16()
    .collect();

    let mut si: StartupInfoW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<StartupInfoW>() as u32;
    let mut pi: ProcessInformation = unsafe { std::mem::zeroed() };

    let ok = unsafe {
        CreateProcessW(
            null(),
            cmd_line.as_mut_ptr(),
            null(),
            null(),
            0, // bInheritHandles = FALSE so caller's captured stdout/stderr pipes never hang
            CREATE_NO_WINDOW,
            null_mut(),
            null(),
            &si,
            &mut pi,
        )
    };
    if ok == 0 {
        return Err(format!(
            "Failed to spawn daemon: {}",
            std::io::Error::last_os_error()
        ));
    }
    unsafe {
        let _ = CloseHandle(pi.h_thread);
        let _ = CloseHandle(pi.h_process);
    }
    Ok(())
}

#[cfg(not(windows))]
fn spawn_detached_daemon(exe: &Path, idle_minutes: u64) -> Result<(), String> {
    use std::process::{Command, Stdio};
    Command::new(exe)
        .args(["daemon", "serve", "--idle-minutes", &idle_minutes.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to spawn daemon: {e}"))
}

pub fn run(action: Action) -> Result<(), String> {
    match action {
        Action::Serve { idle_minutes } => serve(idle_minutes),
        Action::Start { idle_minutes } => {
            if let Some(info) = load_info() {
                if send_raw(&info, &DaemonOp::Ping).is_some_and(|r| r.is_ok_and(|x| x.ok)) {
                    println!("Daemon already running (pid={}, port={})", info.pid, info.port);
                    return Ok(());
                }
            }
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            spawn_detached_daemon(&exe, idle_minutes)?;
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if let Some(info) = load_info() {
                    if send_raw(&info, &DaemonOp::Ping).is_some_and(|r| r.is_ok_and(|x| x.ok)) {
                        println!("Daemon started (pid={}, port={})", info.pid, info.port);
                        return Ok(());
                    }
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err("Daemon failed to start within 5s".into())
        }
        Action::Stop => {
            let Some(info) = load_info() else {
                println!("Daemon is not running.");
                return Ok(());
            };
            let _ = send_raw(&info, &DaemonOp::Shutdown);
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if !daemon_info_path().exists() {
                    println!("Daemon stopped.");
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            let _ = fs::remove_file(daemon_info_path());
            println!("Daemon stopped.");
            Ok(())
        }
        Action::Status { json } => {
            let status = load_info().and_then(|info| {
                let resp = send_raw(&info, &DaemonOp::Status)?.ok()?;
                if !resp.ok {
                    return None;
                }
                serde_json::from_str::<StatusPayload>(&resp.stdout).ok()
            });
            if json {
                let val = match status {
                    Some(s) => serde_json::to_value(s).unwrap(),
                    None => serde_json::json!({ "running": false }),
                };
                println!("{val}");
            } else if let Some(s) = status {
                println!(
                    "Daemon running (pid={}, port={}, uptime={}s)\nWarmup: tokenizer={} model={} ({})\nRAM cache: {} projects, {} vectors | Query cache: {} entries ({} hits / {} misses)\nWatcher: {} projects, {} background reindexes",
                    s.pid,
                    s.port,
                    s.uptime_secs,
                    s.tokenizer_ready,
                    s.model_ready,
                    s.model_mode,
                    s.cached_projects,
                    s.cached_vectors,
                    s.query_cache_entries,
                    s.query_cache_hits,
                    s.query_cache_misses,
                    s.watched_projects,
                    s.bg_reindexes
                );
            } else {
                println!("Daemon is not running.");
            }
            Ok(())
        }
    }
}
