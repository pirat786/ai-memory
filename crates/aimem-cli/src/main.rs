mod add;
mod hook;
mod mcp;

use aimem_core::context::{render_with_options, RenderMode, RenderOptions};
use aimem_core::db::{data_dir, load_config, save_config, Database, Memory, Project, SearchOptions};
use aimem_core::importer::import_all;
use aimem_core::inbox::{
    export_mirror, import_configured, load_mirror, InboxSettings, MemoryMirror, MIRROR_FILENAME,
};
use aimem_core::project::{detect_project, git_context_hints};
use aimem_core::rules::{
    ensure_dir_in_path, home_dir, install_global_rules_selective, install_local_rules,
    install_mcp_configs_selective,
};
use aimem_core::sync::{
    authenticate_google, disconnect_google, parse_oauth_credentials_json, sync_with_drive,
};
use aimem_core::text::short_id;
use clap::{Parser, Subcommand, ValueEnum};
use std::io::Read;
use std::path::{Path, PathBuf};

const DEFAULT_COMPACT_CHARS: usize = 4500;
const DEFAULT_SMART_CHARS: usize = 1800;

#[derive(Parser)]
#[command(
    name = "aimem",
    version,
    about = "Unified cross-agent AI memory (MCP + CLI)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ContextMode {
    Compact,
    Index,
    Full,
    Smart,
}

#[derive(Subcommand)]
enum Commands {
    /// Print global + current project memory context (for AI agents)
    Context {
        /// Output mode: compact (default), index (headlines + pinned/prefs), full, or smart
        #[arg(long, value_enum, default_value_t = ContextMode::Compact)]
        mode: ContextMode,
        /// Include per-entry IDs, authors and repeated records in text output (alias for --mode full)
        #[arg(long, conflicts_with = "json")]
        full: bool,
        /// Rank all project memories for this task
        #[arg(long, default_value = "")]
        query: String,
        /// Only include memories matching --query (plus pinned)
        #[arg(long)]
        strict: bool,
        /// Disable implicit git branch/modified-file ranking hints
        #[arg(long)]
        no_git_hints: bool,
        /// Filter by memory kind (decision, arch, bug, pref, note)
        #[arg(long)]
        kind: Option<String>,
        /// Filter by tag substring
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        project: Option<String>,
        /// Detect project from this directory instead of current working directory
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Entries per section (default 30)
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        max_chars: Option<usize>,
        /// Use smart priority-compressed context (Core/Additional)
        #[arg(long, conflicts_with = "full")]
        smart: bool,
        #[arg(long)]
        json: bool,
    },
    /// Add a new memory entry
    Add(add::AddArgs),
    /// Full-text search across memories (FTS5 with stemming, OR relaxation, typo tolerance, and LIKE fallback)
    Search {
        query: String,
        #[arg(long, value_enum, conflicts_with_all = ["full", "brief"])]
        mode: Option<ContextMode>,
        #[arg(long)]
        project_only: bool,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        include_inactive: bool,
        #[arg(long)]
        brief: bool,
        #[arg(long)]
        full: bool,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Show full details of a memory entry by ID or prefix
    Show {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// List projects or memories
    List {
        #[arg(long)]
        projects: bool,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    /// Edit an existing memory entry (supports ID prefix)
    Edit {
        id: String,
        #[arg(long)]
        content: Option<String>,
        /// Read updated content from stdin
        #[arg(long)]
        stdin: bool,
        /// Read updated content from a UTF-8 file
        #[arg(long)]
        content_file: Option<PathBuf>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        tags: Option<String>,
    },
    /// Mark a bug/issue memory as resolved (appends status:resolved)
    Resolve { id: String },
    /// Archive a memory (appends status:archived)
    Archive { id: String },
    /// Merge one or more source memories into a target memory
    Merge {
        target_id: String,
        #[arg(required = true)]
        source_ids: Vec<String>,
        #[arg(long)]
        content: Option<String>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        tags: Option<String>,
        /// Soft-delete source entries instead of tagging superseded_by:<target_id>
        #[arg(long)]
        delete_sources: bool,
    },
    /// Generate a consolidation packet (duplicates, near-clusters, oversized, stale bugs)
    Consolidate {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Get or set a project's summary
    ProjectSummary {
        #[arg(long)]
        set: Option<String>,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
    /// Native hook adapter for AI agent platforms (reads event JSON from stdin)
    Hook {
        #[arg(value_enum)]
        platform: hook::HookPlatform,
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
    /// Delete a memory entry by ID (supports ID prefix)
    Rm { id: String },
    /// Sign in to Google Drive in your browser and run initial sync
    Auth {
        /// Path to a Google OAuth Desktop JSON file (only needed for custom self-hosted builds)
        #[arg(long)]
        credentials: Option<PathBuf>,
        /// Custom OAuth Client ID (optional; preconfigured in release binaries)
        #[arg(long)]
        client_id: Option<String>,
        /// Custom OAuth Client Secret (optional)
        #[arg(long)]
        client_secret: Option<String>,
        /// Skip automatic initial sync after browser sign-in
        #[arg(long)]
        no_sync: bool,
        /// Sign out and clear saved Google Drive tokens
        #[arg(long)]
        logout: bool,
    },
    /// Sync local database with Google Drive
    Sync,
    /// Manage custom query aliases in config.json (e.g. --set word=target)
    Alias {
        #[arg(long)]
        set: Option<String>,
        #[arg(long)]
        rm: Option<String>,
    },
    /// Run local stdio MCP server for AI memory
    Mcp,
    /// Headless setup: install binary to PATH, init DB, and configure agent rules/hooks/MCP
    Setup {
        #[arg(long)]
        all_rules: bool,
        /// Skip registering the aimem MCP server in detected IDE/agent configs
        #[arg(long)]
        no_mcp: bool,
    },
    /// Install instructions and hooks into agent global/local configs
    InstallRules {
        #[arg(long)]
        local: bool,
        /// Install even for agents whose config directory does not yet exist
        #[arg(long)]
        all: bool,
    },
    /// Import existing memories from ~/.claude and project folders
    Import {
        #[arg(long)]
        projects_dir: Option<PathBuf>,
    },
    /// Scrub deleted payloads, retaining sync markers older than N days
    Gc {
        #[arg(long, default_value_t = 90)]
        days: i64,
    },
    /// Scrub deleted payloads, optimize FTS5, and VACUUM database
    Compact {
        #[arg(long)]
        purge_deleted_days: Option<i64>,
    },
    /// Inspect or import the shared agent inbox
    Inbox {
        #[command(subcommand)]
        action: InboxAction,
    },
    /// Check binary path, DB access, inbox, rules, hooks, and MCP configs
    Doctor {
        /// Automatically install/update global rules, hooks, permissions, MCP configs, and PATH
        #[arg(long)]
        fix: bool,
    },
    /// Show memory quality and possible context links
    Health,
    /// Create a verified SQLite backup
    Backup,
    /// Include a local project's memories in another project's context
    Link {
        source: String,
        target: String,
        #[arg(long)]
        apply: bool,
    },
    /// Undo a local context link
    Unlink { source: String },
    /// Show database path and sync status
    Status {
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum InboxAction {
    /// Configure a private mirror and permit queued writes for this project
    Setup {
        #[arg(long)]
        directory: Option<PathBuf>,
    },
    /// Show configured inbox directory and pending files
    Status,
    /// Import pending inbox requests into SQLite
    Import,
}

pub(crate) struct ContextParams {
    pub query: String,
    pub mode: String,
    pub kind: Option<String>,
    pub tag: Option<String>,
    pub max_chars: Option<usize>,
    pub limit: Option<usize>,
    pub project: Option<String>,
    pub cwd: Option<PathBuf>,
    pub strict: bool,
    pub no_git_hints: bool,
    pub json: bool,
}

pub(crate) struct SearchParams {
    pub query: String,
    pub project_only: bool,
    pub project: Option<String>,
    pub cwd: Option<PathBuf>,
    pub kind: Option<String>,
    pub tag: Option<String>,
    pub include_inactive: bool,
    pub brief: bool,
    pub full: bool,
    pub limit: usize,
    pub json: bool,
}

fn default_cli_bin_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(local_app_data).join("ai-memory").join("bin");
        }
        home_dir()
            .join("AppData")
            .join("Local")
            .join("ai-memory")
            .join("bin")
    }
    #[cfg(not(target_os = "windows"))]
    {
        home_dir().join(".local").join("bin")
    }
}

pub(crate) enum ReadStore {
    Db(Database),
    Mirror(MemoryMirror, PathBuf),
}

impl ReadStore {
    pub(crate) fn get_project(&self, id: &str) -> Result<Option<Project>, String> {
        match self {
            Self::Db(db) => db.get_project(id).map_err(|e| e.to_string()),
            Self::Mirror(m, _) => Ok(m.get_project(id)),
        }
    }

    fn list_projects(&self) -> Result<Vec<Project>, String> {
        match self {
            Self::Db(db) => db.list_projects().map_err(|e| e.to_string()),
            Self::Mirror(m, _) => Ok(m.list_projects()),
        }
    }

    fn list_projects_with_counts(&self) -> Result<Vec<(Project, usize)>, String> {
        match self {
            Self::Db(db) => db.list_projects_with_counts().map_err(|e| e.to_string()),
            Self::Mirror(m, _) => Ok(m.list_projects_with_counts()),
        }
    }

    fn count_memories(&self) -> Result<usize, String> {
        match self {
            Self::Db(db) => db.count_memories().map_err(|e| e.to_string()),
            Self::Mirror(m, _) => Ok(m.count_memories()),
        }
    }

    pub(crate) fn list_memories(
        &self,
        project_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Memory>, String> {
        match self {
            Self::Db(db) => db
                .list_memories(project_id, limit)
                .map_err(|e| e.to_string()),
            Self::Mirror(m, _) => Ok(m.list_memories(project_id, limit)),
        }
    }

    pub(crate) fn conflicting_memory_ids(
        &self,
        project_id: &str,
    ) -> Result<std::collections::HashSet<String>, String> {
        match self {
            Self::Db(db) => db
                .conflicting_memory_ids(project_id)
                .map_err(|e| e.to_string()),
            Self::Mirror(_, _) => Ok(std::collections::HashSet::new()),
        }
    }

    pub(crate) fn search_memories_with_options(
        &self,
        query: &str,
        project_id: Option<&str>,
        limit: usize,
        opts: &SearchOptions,
    ) -> Result<aimem_core::db::SearchResult, String> {
        match self {
            Self::Db(db) => db
                .search_memories_with_options(query, project_id, limit, opts)
                .map_err(|e| e.to_string()),
            Self::Mirror(m, _) => Ok(m.search_memories_with_options(query, project_id, limit, opts)),
        }
    }

    pub(crate) fn source_label(&self) -> String {
        match self {
            Self::Db(_) => data_dir().display().to_string(),
            Self::Mirror(_, dir) => format!("mirror ({})", dir.join(MIRROR_FILENAME).display()),
        }
    }
}

pub(crate) fn resolve_inbox_dir(explicit: Option<PathBuf>) -> aimem_core::db::Result<Option<PathBuf>> {
    let override_dir = explicit.or_else(|| {
        std::env::var_os("AIMEM_INBOX_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    });
    match override_dir {
        Some(path) => Ok(Some(path)),
        None => match InboxSettings::load() {
            Ok(settings) => Ok(settings.directory),
            Err(aimem_core::db::DbError::Io(err))
                if err.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                Ok(None)
            }
            Err(err) => Err(err),
        },
    }
}

pub(crate) fn load_context_memories(
    store: &ReadStore,
    detected: &aimem_core::project::DetectedProject,
    pid: &str,
    load_memories: bool,
) -> Result<(Project, Vec<Memory>, Vec<Memory>, aimem_core::db::AppConfig), String> {
    let proj = store.get_project(pid)?.unwrap_or_else(|| Project {
        id: pid.to_string(),
        name: detected.name.clone(),
        git_remote: detected.git_remote.clone(),
        summary: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
    });
    let global = if load_memories {
        store.list_memories(Some("global"), i64::MAX as usize)?
    } else {
        Vec::new()
    };
    let mut local = if !load_memories || pid == "global" {
        Vec::new()
    } else {
        store.list_memories(Some(pid), i64::MAX as usize)?
    };
    let cfg = load_config();
    if load_memories {
        for source in cfg.sources_for(pid) {
            local.extend(store.list_memories(Some(&source), i64::MAX as usize)?);
        }
        local.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    }
    Ok((proj, global, local, cfg))
}

fn configured_inbox_dir() -> Option<PathBuf> {
    resolve_inbox_dir(None).ok().flatten()
}

pub(crate) fn open_read_store() -> Result<ReadStore, String> {
    let db_path = data_dir().join("memory.db");
    let db_err = if db_path.exists() {
        match Database::open_read_only(&db_path) {
            Ok(db) => match db.get_project("global") {
                Ok(_) => return Ok(ReadStore::Db(db)),
                Err(err) => Some(err.to_string()),
            },
            Err(err) => Some(err.to_string()),
        }
    } else {
        None
    };

    if let Some(dir) = configured_inbox_dir() {
        if let Ok(mirror) = load_mirror(&dir) {
            eprintln!("Using read-only mirror ({})", mirror.exported_at);
            return Ok(ReadStore::Mirror(mirror, dir));
        }
    }

    match db_err {
        Some(err) => Err(err),
        None => Database::open_default()
            .map(ReadStore::Db)
            .map_err(|e| e.to_string()),
    }
}

pub(crate) fn refresh_mirror_if_configured(db: &Database) {
    if let Some(dir) = configured_inbox_dir() {
        if let Err(error) = export_mirror(db, &dir) {
            eprintln!("Mirror refresh failed: {error}");
        }
    }
}

fn compact_memory_json(m: &Memory) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".into(), serde_json::json!(short_id(&m.id)));
    obj.insert("project_id".into(), serde_json::json!(m.project_id));
    obj.insert("kind".into(), serde_json::json!(m.kind));
    obj.insert("content".into(), serde_json::json!(m.content));
    if !m.tags.trim().is_empty() {
        obj.insert("tags".into(), serde_json::json!(m.tags));
    }
    if m.source_agent != "user" {
        obj.insert("agent".into(), serde_json::json!(m.source_agent));
    }
    obj.insert("updated_at".into(), serde_json::json!(m.updated_at));
    serde_json::Value::Object(obj)
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn count_pending_inbox_files(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .ok()
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| {
                    let p = e.path();
                    p.extension().and_then(|s| s.to_str()) == Some("json")
                        && p.file_name().and_then(|s| s.to_str()) != Some(MIRROR_FILENAME)
                })
                .count()
        })
        .unwrap_or(0)
}

fn context_mode_str(mode: ContextMode) -> &'static str {
    match mode {
        ContextMode::Compact => "compact",
        ContextMode::Index => "index",
        ContextMode::Full => "full",
        ContextMode::Smart => "smart",
    }
}

pub(crate) fn render_context_text(params: ContextParams) -> Result<String, String> {
    let store = open_read_store()?;
    let detected = detect_project(params.cwd.as_deref());
    let pid = params.project.unwrap_or_else(|| detected.id.clone());
    let limit = params.limit.unwrap_or(30);
    let (proj, global, local, cfg) = load_context_memories(&store, &detected, &pid, limit > 0)?;
    let render_mode = match params.mode.as_str() {
        "index" => RenderMode::Index,
        "full" => RenderMode::Full,
        "smart" => RenderMode::Smart,
        _ => RenderMode::Compact,
    };
    let budget = match params.max_chars {
        Some(0) => usize::MAX,
        Some(n) => n,
        None => match render_mode {
            RenderMode::Smart => DEFAULT_SMART_CHARS,
            RenderMode::Compact => cfg.context_max_chars.min(DEFAULT_COMPACT_CHARS),
            RenderMode::Index | RenderMode::Full => cfg.context_max_chars,
        },
    };
    let (current_branch, git_hints) = if params.no_git_hints || local.is_empty() {
        (None, Vec::new())
    } else {
        git_context_hints(&detected.root_path)
    };
    let render_opts = RenderOptions {
        mode: render_mode,
        strict_query: params.strict,
        git_hints,
        current_branch,
        kind_filter: params.kind,
        tag_filter: params.tag,
        deduplicate_semantic: render_mode != RenderMode::Full,
        conflict_ids: store.conflicting_memory_ids(&pid).unwrap_or_default(),
        ..Default::default()
    };

    if params.json {
        let preview = render_with_options(
            &proj,
            global.clone(),
            local.clone(),
            &params.query,
            limit,
            budget,
            &render_opts,
        );
        let included_ids: std::collections::HashSet<&str> = preview
            .entries
            .iter()
            .filter(|e| !e.omitted)
            .map(|e| e.id.as_str())
            .collect();
        let global_out: Vec<_> = global
            .iter()
            .filter(|m| included_ids.contains(m.id.as_str()))
            .map(compact_memory_json)
            .collect();
        let local_out: Vec<_> = local
            .iter()
            .filter(|m| included_ids.contains(m.id.as_str()))
            .map(compact_memory_json)
            .collect();
        let out = serde_json::json!({
            "project": { "id": proj.id, "name": proj.name, "summary": proj.summary },
            "global": global_out,
            "memories": local_out,
            "used_chars": preview.used_chars,
            "omitted_count": preview.omitted_count,
            "query_hits": preview.query_hits
        });
        return Ok(format!("{out}\n"));
    }

    let preview = render_with_options(
        &proj,
        global,
        local,
        &params.query,
        limit,
        budget,
        &render_opts,
    );
    let mut out = preview.rendered;
    if preview.omitted_count > 0 || preview.truncated_count > 0 {
        out.push_str(&format!(
            "\n[{} omitted, {} truncated. Refine with --query.]\n",
            preview.omitted_count, preview.truncated_count
        ));
    }
    if !params.query.trim().is_empty() && preview.query_hits == 0 {
        out.push_str("[No direct matches. Try aimem search.]\n");
    }
    Ok(out)
}

pub(crate) fn render_search_text(params: SearchParams) -> Result<String, String> {
    let store = open_read_store()?;
    let pid = if let Some(p) = params.project {
        Some(p)
    } else if params.project_only {
        Some(detect_project(params.cwd.as_deref()).id)
    } else {
        None
    };
    let opts = SearchOptions {
        include_inactive: params.include_inactive,
        kind: params.kind.clone(),
        tag: params.tag.clone(),
    };
    let res = store.search_memories_with_options(&params.query, pid.as_deref(), params.limit, &opts)?;
    if params.json {
        let items: Vec<_> = res.memories.iter().map(compact_memory_json).collect();
        let payload = serde_json::json!({
            "relaxed": res.relaxed,
            "matched_terms": res.matched_terms,
            "total_terms": res.total_terms,
            "items": items
        });
        return Ok(format!("{}\n", serde_json::to_string(&payload).unwrap()));
    }
    if res.memories.is_empty() {
        let mut out = format!("No matches for \"{}\".\n", params.query);
        if pid.is_some() {
            if let Ok(global_res) =
                store.search_memories_with_options(&params.query, None, 5, &opts)
            {
                if !global_res.memories.is_empty() {
                    out.push_str(&format!(
                        "Hint: {} matches exist across other projects — retry without --project-only.\n",
                        global_res.memories.len()
                    ));
                }
            }
        }
        if !params.include_inactive {
            let inc_opts = SearchOptions {
                include_inactive: true,
                kind: params.kind,
                tag: params.tag,
            };
            if let Ok(inc_res) =
                store.search_memories_with_options(&params.query, pid.as_deref(), 5, &inc_opts)
            {
                if !inc_res.memories.is_empty() {
                    out.push_str(&format!(
                        "Hint: {} inactive/resolved matches found — retry with --include-inactive.\n",
                        inc_res.memories.len()
                    ));
                }
            }
        }
        return Ok(out);
    }

    let mut out = String::new();
    if res.relaxed {
        out.push_str(&format!(
            "[relaxed: matched {}/{} terms]\n",
            res.matched_terms, res.total_terms
        ));
    }
    for m in res.memories {
        let tags_part = if m.tags.trim().is_empty() {
            String::new()
        } else {
            format!(" [{}]", m.tags.trim())
        };
        let text = if params.brief {
            m.content
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or(&m.content)
                .trim()
                .chars()
                .take(100)
                .collect()
        } else if params.full {
            m.content
        } else {
            aimem_core::text::truncate_chars(&m.content, 260)
        };
        out.push_str(&format!(
            "[{}#{}] ({}){} — {}\n",
            m.kind,
            short_id(&m.id),
            m.project_id,
            tags_part,
            text
        ));
    }
    Ok(out)
}

pub(crate) fn render_show_text(id: &str, json: bool) -> Result<String, String> {
    let db = Database::open_read_only_default().map_err(|e| e.to_string())?;
    let Some(m) = db.get_memory_by_prefix(id).map_err(|e| e.to_string())? else {
        return Err(format!("Not found: {id}"));
    };
    if json {
        return Ok(format!("{}\n", serde_json::to_string(&m).unwrap()));
    }
    Ok(format!(
        "ID:      {}\nProject: {}\nKind:    {}\nTags:    {}\nAgent:   {}\nUpdated: {}\n\n{}\n",
        m.id,
        m.project_id,
        m.kind,
        if m.tags.is_empty() { "-" } else { &m.tags },
        m.source_agent,
        m.updated_at,
        m.content
    ))
}

pub(crate) fn render_list_text(
    projects: bool,
    project: Option<String>,
    cwd: Option<PathBuf>,
    limit: usize,
) -> Result<String, String> {
    let store = open_read_store()?;
    let mut out = String::new();
    if projects {
        for (p, count) in store.list_projects_with_counts()? {
            out.push_str(&format!("{} — {} ({count} memories)\n", p.id, p.name));
        }
        return Ok(out);
    }
    let pid = project.unwrap_or_else(|| detect_project(cwd.as_deref()).id);
    for m in store.list_memories(Some(&pid), limit)? {
        out.push_str(&format!("[{}#{}] — {}\n", m.kind, short_id(&m.id), m.content));
    }
    Ok(out)
}

pub(crate) fn run_edit_direct(
    id: &str,
    content: Option<&str>,
    kind: Option<&str>,
    tags: Option<&str>,
) -> Result<String, String> {
    if content.is_none() && kind.is_none() && tags.is_none() {
        return Err(
            "Provide at least one of --content, --stdin, --content-file, --kind, or --tags."
                .to_string(),
        );
    }
    let db = Database::open_default().map_err(|e| e.to_string())?;
    match db
        .update_memory_by_prefix(id, kind, content, tags)
        .map_err(|e| e.to_string())?
    {
        Some(m) => {
            refresh_mirror_if_configured(&db);
            Ok(format!("Updated [{}] {} — {}", m.kind, short_id(&m.id), m.content))
        }
        None => Ok(format!("Not found: {id}")),
    }
}

pub(crate) fn run_resolve_direct(id: &str, tag: &str, verb: &str) -> Result<String, String> {
    let db = Database::open_default().map_err(|e| e.to_string())?;
    match db.append_tag_by_prefix(id, tag).map_err(|e| e.to_string())? {
        Some(m) => {
            refresh_mirror_if_configured(&db);
            Ok(format!("{verb} [{}#{}] (tags: {})", m.kind, short_id(&m.id), m.tags))
        }
        None => Ok(format!("Not found: {id}")),
    }
}

pub(crate) fn run_rm_direct(id: &str) -> Result<String, String> {
    let db = Database::open_default().map_err(|e| e.to_string())?;
    match db
        .soft_delete_memory_by_prefix(id)
        .map_err(|e| e.to_string())?
    {
        Some(full_id) => {
            refresh_mirror_if_configured(&db);
            Ok(format!("Deleted {full_id}"))
        }
        None => Ok(format!("Not found: {id}")),
    }
}

pub(crate) fn run_sync_text() -> Result<String, String> {
    let mut db = Database::open_default().map_err(|e| e.to_string())?;
    let mut cfg = load_config();
    let report = sync_with_drive(&mut db, &mut cfg).map_err(|e| e.to_string())?;
    Ok(format!(
        "Synced at {}: +{} added, ~{} updated, {} total memories uploaded.",
        report.synced_at,
        report.merged.memories_added,
        report.merged.memories_updated,
        report.uploaded_memories
    ))
}

fn run_inbox_cmd(action: InboxAction) -> Result<(), String> {
    match action {
        InboxAction::Setup { directory } => {
            let mut settings = InboxSettings::load().map_err(|e| e.to_string())?;
            let dir = directory
                .or_else(configured_inbox_dir)
                .unwrap_or_else(|| data_dir().join("agent-inbox"));
            if !dir.is_absolute() {
                return Err("Use an absolute private directory".into());
            }
            let project = detect_project(None);
            if project.id == "global" {
                return Err("Run inside a project".into());
            }
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            if dir.canonicalize().map_err(|e| e.to_string())?.starts_with(
                project
                    .root_path
                    .canonicalize()
                    .map_err(|e| e.to_string())?,
            ) {
                return Err("Keep the memory mirror outside the repository".into());
            }
            let db = Database::open_default().map_err(|e| e.to_string())?;
            settings.projects.push(project.id);
            export_mirror(&db, &dir).map_err(|e| e.to_string())?;
            InboxSettings::save_with_options(
                Some(dir.clone()),
                settings.projects,
                settings.allow_all_projects,
            )
            .map_err(|e| e.to_string())?;
            println!("Private mirror and project inbox: {}", dir.display());
        }
        InboxAction::Status => {
            let settings = InboxSettings::load().unwrap_or_default();
            let env_dir = std::env::var("AIMEM_INBOX_DIR")
                .ok()
                .filter(|s| !s.trim().is_empty());
            println!(
                "Inbox dir (config): {}",
                settings
                    .directory
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "not configured".into())
            );
            println!("AIMEM_INBOX_DIR:    {}", env_dir.as_deref().unwrap_or("not set"));
            println!("Allow all projects: {}", settings.allow_all_projects);
            println!("Allowed projects:   {}", settings.projects.len());
            let active_dir = env_dir.map(PathBuf::from).or(settings.directory);
            let pending = active_dir
                .as_deref()
                .map(count_pending_inbox_files)
                .unwrap_or(0);
            println!("Pending requests:   {pending}");
            let mirror_info = active_dir
                .as_ref()
                .map(|d| d.join(MIRROR_FILENAME))
                .map(|p| match std::fs::metadata(&p) {
                    Ok(m) => format!("{} ({})", p.display(), format_bytes(m.len())),
                    Err(_) => "missing".to_string(),
                })
                .unwrap_or_else(|| "not configured".to_string());
            println!("Read mirror:        {mirror_info}");
        }
        InboxAction::Import => {
            let report = import_configured().map_err(|e| e.to_string())?;
            if report.imported > 0 {
                if let Ok(db) = Database::open_read_only_default() {
                    refresh_mirror_if_configured(&db);
                }
            }
            println!(
                "Inbox import: {} imported, {} duplicates, {} skipped, {} invalid, {} pending.",
                report.imported,
                report.duplicates,
                report.skipped,
                report.invalid,
                report.pending
            );
        }
    }
    Ok(())
}

fn run_setup_cmd(all_rules: bool, no_mcp: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let bin_dir = default_cli_bin_dir();
    std::fs::create_dir_all(&bin_dir).map_err(|e| e.to_string())?;
    let bin_name = if cfg!(windows) { "aimem.exe" } else { "aimem" };
    let target_bin = bin_dir.join(bin_name);
    if exe != target_bin {
        std::fs::copy(&exe, &target_bin).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&target_bin)
                .map_err(|e| e.to_string())?
                .permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&target_bin, perms).map_err(|e| e.to_string())?;
        }
        println!("Installed CLI binary: {}", target_bin.display());
    } else {
        println!("CLI binary already in place: {}", target_bin.display());
    }
    let path_ok = ensure_dir_in_path(&bin_dir);
    println!(
        "PATH configured ({}): {}",
        bin_dir.display(),
        if path_ok { "ok" } else { "check manually" }
    );
    let _ = Database::open_default().map_err(|e| e.to_string())?;
    let rules = install_global_rules_selective(all_rules).map_err(|e| e.to_string())?;
    println!("Configured {} agent rule/hook files.", rules.len());
    if !no_mcp {
        let mcps = install_mcp_configs_selective(all_rules).map_err(|e| e.to_string())?;
        println!("Configured {} MCP server config files.", mcps.len());
        for p in mcps {
            println!("  - {}", p.display());
        }
    }
    println!("Done. Open a new shell and run `aimem doctor` or `aimem status`.");
    Ok(())
}

fn run_consolidate_cmd(
    project: Option<String>,
    cwd: Option<PathBuf>,
    json: bool,
) -> Result<(), String> {
    let db = Database::open_read_only_default().map_err(|e| e.to_string())?;
    let pid = project.unwrap_or_else(|| detect_project(cwd.as_deref()).id);
    let cfg = load_config();
    let packet = db
        .consolidation_packet(&pid, cfg.context_max_chars)
        .map_err(|e| e.to_string())?;
    if json {
        println!("{}", serde_json::to_string(&packet).unwrap());
    } else {
        println!(
            "Consolidation packet for {} ({} active, {}/{} chars, missing_summary={}):",
            packet.project_id,
            packet.active_count,
            packet.active_chars,
            packet.budget_chars,
            packet.missing_summary
        );
        println!("  Exact/high-sim duplicate groups: {}", packet.duplicate_groups.len());
        for g in &packet.duplicate_groups {
            let ids: Vec<_> = g.memories.iter().map(|m| short_id(&m.id)).collect();
            println!("    [{}] {}", g.reason, ids.join(", "));
        }
        println!("  Near-duplicate clusters (0.40..0.72): {}", packet.near_clusters.len());
        for c in &packet.near_clusters {
            let ids: Vec<_> = c
                .items
                .iter()
                .map(|i| format!("{}({})", i.id, i.kind))
                .collect();
            println!("    [sim={:.2}] {}", c.similarity, ids.join(", "));
        }
        println!("  Oversized (>700 chars): {}", packet.oversized.len());
        for i in &packet.oversized {
            println!("    [{}#{}] {} chars — {}", i.kind, i.id, i.chars, i.snippet);
        }
        println!("  Stale unpinned bugs (>30d): {}", packet.stale_bugs.len());
        for i in &packet.stale_bugs {
            println!("    [{}#{}] {}", i.kind, i.id, i.snippet);
        }
        println!("  Inactive/superseded items: {}", packet.inactive_items.len());
        println!(
            "\nActions: merge duplicates via 'aimem merge <target> <src...>', resolve fixed bugs via 'aimem resolve <id>', replace outdated facts via 'aimem add --supersedes <id>', set summary via 'aimem project-summary --set \"...\"'."
        );
    }
    Ok(())
}

fn run_status_cmd(cwd: Option<PathBuf>) -> Result<(), String> {
    let store = open_read_store()?;
    let cfg = load_config();
    let detected = detect_project(cwd.as_deref());
    let projects = store.list_projects()?;
    let active_memories = store.count_memories()?;
    let db_size = std::fs::metadata(data_dir().join("memory.db"))
        .map(|m| format_bytes(m.len()))
        .unwrap_or_else(|_| "via mirror".into());
    let inbox = InboxSettings::load().ok();
    let inbox_summary = match configured_inbox_dir() {
        Some(ref dir) => {
            let pending = count_pending_inbox_files(dir);
            let allow_all = inbox.as_ref().is_some_and(|s| s.allow_all_projects);
            let proj_cnt = inbox.as_ref().map(|s| s.projects.len()).unwrap_or(0);
            let mirror_ok = dir.join(MIRROR_FILENAME).is_file();
            format!(
                "{} (allow_all={allow_all}, projects={proj_cnt}, pending={pending}, mirror={mirror_ok})",
                dir.display()
            )
        }
        None => "not configured".to_string(),
    };
    println!("Data source:      {}", store.source_label());
    println!("Database size:    {db_size}");
    println!("Current project:  {} ({})", detected.name, detected.id);
    println!("Projects:         {}", projects.len());
    println!("Active memories:  {active_memories}");
    println!("Inbox:            {inbox_summary}");
    println!("Google connected: {}", cfg.google_refresh_token.is_some());
    println!(
        "Last sync:        {}",
        cfg.last_sync_at.as_deref().unwrap_or("never")
    );
    Ok(())
}

fn run_doctor(fix: bool) {
    if fix {
        match install_global_rules_selective(false) {
            Ok(paths) => println!("[FIX ] updated {} agent rule/hook config(s)", paths.len()),
            Err(e) => println!("[WARN] install rules failed: {e}"),
        }
        match install_mcp_configs_selective(false) {
            Ok(paths) => println!("[FIX ] updated {} MCP config(s)", paths.len()),
            Err(e) => println!("[WARN] install MCP configs failed: {e}"),
        }
        let updated_path = aimem_core::rules::ensure_aimem_in_path();
        println!(
            "[FIX ] aimem PATH {}",
            if updated_path { "updated" } else { "already ok" }
        );
    }

    if let Ok(exe) = std::env::current_exe() {
        let exe_str = exe.display().to_string();
        let in_target = exe_str.contains(r"\target\") || exe_str.contains("/target/");
        let tag = if in_target { "WARN" } else { "OK  " };
        println!(
            "[{tag}] binary: {exe_str}{}",
            if in_target {
                " (in target/; copy to stable bin)"
            } else {
                ""
            }
        );
    }

    let db_path = data_dir().join("memory.db");
    match Database::open_read_only(&db_path) {
        Ok(db) => {
            let size = std::fs::metadata(&db_path)
                .map(|m| format_bytes(m.len()))
                .unwrap_or_default();
            let count = db.count_memories().unwrap_or(0);
            println!("[OK  ] db read: {} ({size}, {count} active)", db_path.display());
        }
        Err(e) => println!("[FAIL] db read: {} ({e})", db_path.display()),
    }
    match Database::open_default() {
        Ok(_) => println!("[OK  ] db write: accessible"),
        Err(e) => println!("[WARN] db write: {e}"),
    }

    let home = home_dir();
    let rule_files = [
        ("Claude", home.join(".claude").join("CLAUDE.md")),
        ("Antigravity AGENTS", home.join(".gemini").join("antigravity").join("AGENTS.md")),
        ("Gemini", home.join(".gemini").join("GEMINI.md")),
        ("Codex", home.join(".codex").join("AGENTS.md")),
        ("Cursor", home.join(".cursor").join("rules").join("aimem.mdc")),
    ];
    for (name, path) in rule_files {
        let has_block = std::fs::read_to_string(&path)
            .map(|c| c.contains("<!-- AI-MEMORY-START -->"))
            .unwrap_or(false);
        println!("[{}] rule {name}: {}", if has_block { "OK  " } else { "WARN" }, path.display());
    }

    let mcp_checks = [
        ("Antigravity MCP", home.join(".gemini").join("config").join("mcp_config.json"), "\"aimem\""),
        ("Cursor MCP", home.join(".cursor").join("mcp.json"), "\"aimem\""),
        ("Claude MCP", home.join(".claude.json"), "\"aimem\""),
        ("Codex MCP", home.join(".codex").join("config.toml"), "[mcp_servers.aimem]"),
    ];
    for (name, path, marker) in mcp_checks {
        if !path.exists() {
            continue;
        }
        let ok = std::fs::read_to_string(&path)
            .map(|c| c.contains(marker))
            .unwrap_or(false);
        println!("[{}] {name}: {}", if ok { "OK  " } else { "WARN" }, path.display());
    }
}

fn run(cmd: Commands) -> Result<(), String> {
    match cmd {
        Commands::Mcp => mcp::serve()?,
        Commands::Context {
            mode,
            full,
            query,
            strict,
            no_git_hints,
            kind,
            tag,
            project,
            cwd,
            limit,
            max_chars,
            smart,
            json,
        } => {
            let eff_mode = if full {
                "full"
            } else if smart {
                "smart"
            } else {
                context_mode_str(mode)
            };
            let out = render_context_text(ContextParams {
                query,
                mode: eff_mode.to_string(),
                kind,
                tag,
                max_chars,
                limit,
                project,
                cwd,
                strict,
                no_git_hints,
                json,
            })?;
            print!("{out}");
        }
        Commands::Add(args) => add::run(args).map_err(|err| err.to_string())?,
        Commands::Search {
            mode,
            query,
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
        } => {
            let mode_s = mode.map(context_mode_str);
            let out = render_search_text(SearchParams {
                query,
                project_only,
                project,
                cwd,
                kind,
                tag,
                include_inactive,
                brief: brief || mode_s == Some("index"),
                full: full || mode_s == Some("full"),
                limit,
                json,
            })?;
            print!("{out}");
        }
        Commands::Show { id, json } => print!("{}", render_show_text(&id, json)?),
        Commands::List {
            projects,
            project,
            cwd,
            limit,
        } => print!("{}", render_list_text(projects, project, cwd, limit)?),
        Commands::Edit {
            id,
            content,
            stdin,
            content_file,
            kind,
            tags,
        } => {
            let resolved_content = if let Some(path) = content_file {
                let s = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
                Some(s.trim().to_string())
            } else if stdin {
                let mut buf = String::new();
                std::io::stdin()
                    .read_to_string(&mut buf)
                    .map_err(|e| e.to_string())?;
                Some(buf.trim().to_string())
            } else {
                content
            };
            println!(
                "{}",
                run_edit_direct(&id, resolved_content.as_deref(), kind.as_deref(), tags.as_deref())?
            );
        }
        Commands::Resolve { id } => {
            println!("{}", run_resolve_direct(&id, "status:resolved", "Resolved")?);
        }
        Commands::Archive { id } => {
            println!("{}", run_resolve_direct(&id, "status:archived", "Archived")?);
        }
        Commands::Merge {
            target_id,
            source_ids,
            content,
            kind,
            tags,
            delete_sources,
        } => {
            let db = Database::open_default().map_err(|e| e.to_string())?;
            let merged = db
                .merge_memories(
                    &target_id,
                    &source_ids,
                    content.as_deref(),
                    kind.as_deref(),
                    tags.as_deref(),
                    delete_sources,
                )
                .map_err(|e| e.to_string())?;
            refresh_mirror_if_configured(&db);
            println!(
                "Merged into [{}#{}] (tags: {}): {}",
                merged.kind,
                short_id(&merged.id),
                merged.tags,
                merged.content
            );
        }
        Commands::Consolidate { project, cwd, json } => run_consolidate_cmd(project, cwd, json)?,
        Commands::ProjectSummary { set, project, cwd } => {
            let detected = detect_project(cwd.as_deref());
            let pid = project.unwrap_or_else(|| detected.id.clone());
            if let Some(summary) = set {
                let db = Database::open_default().map_err(|e| e.to_string())?;
                if pid != "global" {
                    db.ensure_project(&pid, &detected.name, detected.git_remote.as_deref())
                        .map_err(|e| e.to_string())?;
                }
                db.update_project_summary(&pid, summary.trim())
                    .map_err(|e| e.to_string())?;
                refresh_mirror_if_configured(&db);
                println!("Updated summary for {pid}");
            } else {
                let store = open_read_store()?;
                match store.get_project(&pid)? {
                    Some(p) if !p.summary.trim().is_empty() => println!("{}", p.summary),
                    _ => println!("No summary set for {pid}."),
                }
            }
        }
        Commands::Hook { platform, cwd } => hook::run(platform, cwd.as_deref()),
        Commands::Rm { id } => println!("{}", run_rm_direct(&id)?),
        Commands::Auth {
            credentials,
            client_id,
            client_secret,
            no_sync,
            logout,
        } => {
            let mut cfg = load_config();
            if logout {
                disconnect_google(&mut cfg).map_err(|e| e.to_string())?;
                println!("Signed out of Google Drive.");
                return Ok(());
            }
            let mut modified = false;
            if let Some(path) = credentials {
                let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
                let (id, secret) = parse_oauth_credentials_json(&raw).map_err(|e| e.to_string())?;
                cfg.google_client_id = Some(id);
                cfg.google_client_secret = secret;
                modified = true;
            }
            if let Some(id) = client_id {
                cfg.google_client_id = Some(id);
                modified = true;
            }
            if let Some(sec) = client_secret {
                cfg.google_client_secret = Some(sec);
                modified = true;
            }
            if modified {
                save_config(&mut cfg).map_err(|e| e.to_string())?;
            }
            authenticate_google(&mut cfg).map_err(|e| e.to_string())?;
            println!("Google Drive authenticated successfully.");
            if !no_sync {
                println!("{}", run_sync_text()?);
            }
        }
        Commands::Sync => println!("{}", run_sync_text()?),
        Commands::Alias { set, rm } => {
            let mut cfg = load_config();
            if let Some(pair) = set {
                let Some((k, v)) = pair.split_once('=') else {
                    return Err("Expected KEY=VALUE for --set".into());
                };
                let key = k.trim().to_lowercase();
                let val = v.trim().to_lowercase();
                if key.is_empty() || val.is_empty() {
                    return Err("Both alias key and target must be non-empty".into());
                }
                cfg.aliases.insert(key.clone(), val.clone());
                save_config(&mut cfg).map_err(|e| e.to_string())?;
                println!("Alias set: {key} -> {val}");
            } else if let Some(key) = rm {
                let k = key.trim().to_lowercase();
                if cfg.aliases.remove(&k).is_some() {
                    save_config(&mut cfg).map_err(|e| e.to_string())?;
                    println!("Removed alias: {k}");
                } else {
                    println!("Alias not found: {k}");
                }
            } else if cfg.aliases.is_empty() {
                println!("No custom aliases configured. Add one with: aimem alias --set word=target");
            } else {
                let mut pairs: Vec<_> = cfg.aliases.iter().collect();
                pairs.sort_by_key(|(k, _)| *k);
                for (k, v) in pairs {
                    println!("{k} -> {v}");
                }
            }
        }
        Commands::Setup { all_rules, no_mcp } => run_setup_cmd(all_rules, no_mcp)?,
        Commands::InstallRules { local, all } => {
            let global_files = install_global_rules_selective(all).map_err(|e| e.to_string())?;
            println!("Updated global agent rules & hooks:");
            for f in global_files {
                println!("  - {}", f.display());
            }
            if local {
                let detected = detect_project(None);
                let local_files =
                    install_local_rules(&detected.root_path).map_err(|e| e.to_string())?;
                println!("Updated local project rules:");
                for f in local_files {
                    println!("  - {}", f.display());
                }
            }
        }
        Commands::Import { projects_dir } => {
            let db = Database::open_default().map_err(|e| e.to_string())?;
            let report = import_all(&db, projects_dir.as_deref())?;
            println!(
                "Scanned {} files: {} imported, {} duplicates skipped ({} projects).",
                report.files_scanned,
                report.memories_imported,
                report.memories_skipped_duplicate,
                report.projects_touched
            );
        }
        Commands::Gc { days } => {
            let db = Database::open_default().map_err(|e| e.to_string())?;
            let removed = db.gc_deleted(days).map_err(|e| e.to_string())?;
            println!("Scrubbed {removed} deleted payloads older than {days} days.");
        }
        Commands::Compact { purge_deleted_days } => {
            let mut db = Database::open_default().map_err(|e| e.to_string())?;
            let db_path = data_dir().join("memory.db");
            let report = db
                .compact(&db_path, purge_deleted_days)
                .map_err(|e| e.to_string())?;
            refresh_mirror_if_configured(&db);
            println!(
                "Compacted {}: {} -> {} (scrubbed {} tombstones, purged {}).",
                db_path.display(),
                format_bytes(report.size_before),
                format_bytes(report.size_after),
                report.tombstones_scrubbed,
                report.tombstones_purged
            );
        }
        Commands::Inbox { action } => run_inbox_cmd(action)?,
        Commands::Doctor { fix } => run_doctor(fix),
        Commands::Health => {
            let db = Database::open_read_only_default().map_err(|e| e.to_string())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&db.health().map_err(|e| e.to_string())?).unwrap()
            );
        }
        Commands::Backup => {
            let db = Database::open_read_only_default().map_err(|e| e.to_string())?;
            println!("{}", db.backup("manual").map_err(|e| e.to_string())?.display());
        }
        Commands::Link {
            source,
            target,
            apply,
        } => {
            let store = open_read_store()?;
            let mut cfg = load_config();
            if !source.starts_with("local/")
                || target.starts_with("local/")
                || target == "global"
                || store.get_project(&source)?.is_none()
                || store.get_project(&target)?.is_none()
            {
                return Err("Expected existing local source and Git target".into());
            }
            if cfg.context_links.contains_key(&source) {
                return Err("Unlink the existing source first".into());
            }
            let n = store.list_memories(Some(&source), i64::MAX as usize)?.len();
            println!("{source} -> {target} ({n} additional context candidates, no records moved)");
            if apply {
                cfg.context_links.insert(source, target);
                save_config(&mut cfg).map_err(|e| e.to_string())?;
            } else {
                println!("Preview only. Use --apply to link on this device.");
            }
        }
        Commands::Unlink { source } => {
            let mut cfg = load_config();
            cfg.context_links
                .remove(&source)
                .ok_or("Unknown context link")?;
            save_config(&mut cfg).map_err(|e| e.to_string())?;
        }
        Commands::Status { cwd } => run_status_cmd(cwd)?,
    }
    Ok(())
}

fn run_cli() {
    let cli = Cli::parse();
    if let Err(err) = run(cli.command) {
        eprintln!("Error: {err}");
        std::process::exit(1);
    }
}

fn main() {
    #[cfg(all(windows, debug_assertions))]
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(run_cli)
        .unwrap()
        .join()
        .unwrap();
    #[cfg(not(all(windows, debug_assertions)))]
    run_cli();
}
