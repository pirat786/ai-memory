mod add;
mod assistant;
mod benchmark;
mod checks;
mod code;
mod daemon;
mod hook;
mod mcp;
mod stats;
mod tokens;
use aimem_core::context::{render_with_options, RenderMode, RenderOptions};
use aimem_core::graph;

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
use aimem_core::sync::{authenticate_google, sync_with_drive};
use clap::{Parser, Subcommand, ValueEnum};
use std::io::Read;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "aimem",
    version,
    about = "Unified cross-agent AI memory without MCP"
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
    /// Count o200k_base tokens in ordinary text (stdin if omitted)
    Tokens { text: Option<String> },
    /// Build a compact task context with memory, code and tests
    Task {
        query: String,
        #[arg(long, default_value_t = 3000)]
        budget: usize,
        /// Report actual o200k_base count on stderr
        #[arg(long)]
        tokens: bool,
        #[arg(long)]
        base: Option<String>,
        /// Emit structured JSON with sections, paths, tokens and timings
        #[arg(long)]
        json: bool,
        /// Detect project from this directory instead of current working directory
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
    /// Show CLI usage, latency, token and cache telemetry
    Stats(stats::StatsArgs),
    /// Run reproducible multi-project retrieval and latency benchmarks
    Benchmark(Box<benchmark::BenchmarkArgs>),
    /// Manage the local resident aimem daemon (keeps model, vectors & cache in RAM)
    Daemon {
        #[command(subcommand)]
        action: daemon::Action,
    },
    /// Run local checks and inspect recorded outcomes
    Checks {
        #[command(subcommand)]
        action: checks::Action,
    },
    /// Report release readiness without deploying
    Release {
        #[command(subcommand)]
        action: checks::Release,
    },
    /// Audit facts, link regression tests, or record helpfulness
    Memory {
        #[command(subcommand)]
        action: assistant::Action,
    },
    /// Browse local project symbols and call sites (no MCP or Docker)
    Code {
        /// Detect project from this directory instead of current working directory
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[command(subcommand)]
        action: code::Action,
    },
    /// Print global + current project memory context (for AI agents)
    Context {
        /// Output mode: compact (default), index (headlines + pinned/prefs), or full (attribution)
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
        /// Analyze symbols and calls locally with the built-in Tree-sitter parser or Git
        #[arg(long)]
        code: bool,
        /// Local sibling checkout name or owner/name for cross-project queries
        #[arg(long, requires = "code")]
        repo: Option<String>,
        #[arg(long)]
        project: Option<String>,
        /// Detect project from this directory instead of current working directory
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Entries per section (30 normally, 5 with --code, 0 for code alone)
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        max_chars: Option<usize>,
        /// Token ceiling for text (default 1300 in compact mode)
        #[arg(long = "budget", alias = "max-tokens", conflicts_with = "json")]
        token_budget: Option<usize>,
        /// Report actual o200k_base count on stderr
        #[arg(long)]
        tokens: bool,
        /// Use smart priority-compressed context (Core/Additional, default budget 500 tokens)
        #[arg(long, conflicts_with = "full")]
        smart: bool,
        /// Emit only memories not yet delivered in this session
        #[arg(long)]
        delta: bool,
        /// Session identifier for --delta (defaults to AIMEM_SESSION_ID or "default")
        #[arg(long)]
        session: Option<String>,
        /// Clear stored --delta state for this session/project before rendering
        #[arg(long)]
        reset_session: bool,
        #[arg(long)]
        json: bool,
    },
    /// Add a new memory entry
    Add(add::AddArgs),
    /// Full-text search across memories (FTS5 with OR relaxation and LIKE fallback)
    Search {
        query: String,
        #[arg(long,value_enum,conflicts_with_all=["full","brief"])]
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
    /// Authenticate with Google Drive (drive.appdata)
    Auth {
        #[arg(long)]
        client_id: Option<String>,
        #[arg(long)]
        client_secret: Option<String>,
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
    /// Run local stdio MCP server (shares core/daemon logic with CLI)
    Mcp,
    /// Save, list, claim, or complete unfinished task handoffs shared across agents
    Handoff {
        #[command(subcommand)]
        action: HandoffAction,
    },
    /// Track files already read in the current agent session
    Session {
        #[command(subcommand)]
        action: SessionAction,
    },
    /// Headless CLI-only setup: install binary to PATH, init DB, and configure agent rules/hooks/MCP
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
        projects_dir: Option<std::path::PathBuf>,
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
    /// Check binary path, DB access, inbox, rules, and agent permissions
    Doctor {
        /// Automatically install/update global rules, hooks, permissions, and PATH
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

fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

#[derive(Subcommand)]
enum HandoffAction {
    /// Save an unfinished task handoff for the next agent or session
    Save {
        title: String,
        #[arg(long, default_value = "")]
        summary: String,
        #[arg(long, default_value = "")]
        next_steps: String,
        #[arg(long)]
        files: Vec<String>,
        #[arg(long, default_value = "cli")]
        agent: String,
    },
    /// List open/claimed (or all) handoffs for the current project
    List {
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// Claim an open handoff for the given agent
    Claim {
        id: String,
        #[arg(long, default_value = "cli")]
        agent: String,
    },
    /// Mark a handoff completed
    Done { id: String },
}

#[derive(Subcommand)]
enum SessionAction {
    /// List files marked read in this session
    Reads {
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Mark files as already read in this session
    MarkRead {
        files: Vec<String>,
        #[arg(long)]
        session: Option<String>,
    },
    /// Clear recorded read files for this session
    Reset {
        #[arg(long)]
        session: Option<String>,
    },
}

fn default_cli_bin_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(local_app_data).join("ai-memory").join("bin");
        }
        home_dir().join("AppData").join("Local").join("ai-memory").join("bin")
    }
    #[cfg(not(target_os = "windows"))]
    {
        home_dir().join(".local").join("bin")
    }
}

pub(crate) enum ReadStore {
    Db(Database),
    Mirror(MemoryMirror, std::path::PathBuf),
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

    pub(crate) fn list_memories(&self, project_id: Option<&str>, limit: usize) -> Result<Vec<Memory>, String> {
        match self {
            Self::Db(db) => db
                .list_memories(project_id, limit)
                .map_err(|e| e.to_string()),
            Self::Mirror(m, _) => Ok(m.list_memories(project_id, limit)),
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

    #[allow(dead_code)]
    fn search_memories(
        &self,
        query: &str,
        project_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Memory>, String> {
        Ok(self
            .search_memories_with_options(query, project_id, limit, &SearchOptions::default())?
            .memories)
    }

    fn source_label(&self) -> String {
        match self {
            Self::Db(_) => data_dir().display().to_string(),
            Self::Mirror(_, dir) => format!("mirror ({})", dir.join(MIRROR_FILENAME).display()),
        }
    }
}

fn configured_inbox_dir() -> Option<std::path::PathBuf> {
    std::env::var("AIMEM_INBOX_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| InboxSettings::load().ok().and_then(|s| s.directory))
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
            aimem_core::telemetry::record_cache(
                aimem_core::telemetry::CacheKind::MirrorFallback,
                true,
            );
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
            eprintln!("Mirror refresh failed: {error}")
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

fn count_pending_inbox_files(dir: &std::path::Path) -> usize {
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

fn main() {
    // Unoptimized clap derives exceed the default Windows main-thread stack.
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

fn command_telemetry_meta(cmd: &Commands) -> (&'static str, String, Option<String>, bool) {
    match cmd {
        Commands::Tokens { text } => (
            "tokens",
            text.clone().unwrap_or_default(),
            None,
            true,
        ),
        Commands::Task { query, .. } => ("task", query.clone(), None, true),
        Commands::Stats(_) => ("stats", String::new(), None, false),
        Commands::Benchmark(_) => ("benchmark", String::new(), None, false),
        Commands::Mcp => ("mcp", String::new(), None, false),
        Commands::Handoff { .. } => ("handoff", String::new(), None, false),
        Commands::Session { .. } => ("session", String::new(), None, false),
        Commands::Daemon { .. } => ("daemon", String::new(), None, false),
        Commands::Checks { action } => match action {
            checks::Action::Detect { .. } => ("checks.detect", String::new(), None, true),
            checks::Action::Run { .. } => ("checks.run", String::new(), None, true),
            checks::Action::Diagnose { .. } => ("checks.diagnose", String::new(), None, true),
            checks::Action::Diff { .. } => ("checks.diff", String::new(), None, true),
            checks::Action::History { .. } => ("checks.history", String::new(), None, true),
            checks::Action::Failures => ("checks.failures", String::new(), None, true),
        },
        Commands::Release { .. } => ("release.readiness", String::new(), None, true),
        Commands::Memory { action } => match action {
            assistant::Action::Audit { .. } => ("memory.audit", String::new(), None, true),
            assistant::Action::Verify { .. } => ("memory.verify", String::new(), None, true),
            assistant::Action::Conflicts { .. } => ("memory.conflicts", String::new(), None, true),
            assistant::Action::Consolidate { .. } => ("memory.consolidate", String::new(), None, true),
            assistant::Action::History { id, .. } => ("memory.history", id.clone(), None, true),
            assistant::Action::Bind { id, .. } => ("memory.bind", id.clone(), None, true),
            assistant::Action::Suggest { .. } => ("memory.suggest", String::new(), None, true),
            assistant::Action::LinkTest { .. } => ("memory.link-test", String::new(), None, true),
            assistant::Action::Feedback { .. } => ("memory.feedback", String::new(), None, true),
            assistant::Action::Stats => ("memory.stats", String::new(), None, true),
        },
        Commands::Code { action, .. } => {
            let (name, input) = match action {
                code::Action::Index { .. } => ("code.index", String::new()),
                code::Action::Tree { .. } => ("code.tree", String::new()),
                code::Action::Brief { target, .. } => ("code.brief", target.clone()),
                code::Action::DiffImpact { .. } => ("code.diff-impact", String::new()),
                code::Action::Show { symbol, .. } => ("code.show", symbol.clone()),
                code::Action::Find(q) => ("code.find", q.symbol.clone()),
                code::Action::Callers(q) => ("code.callers", q.symbol.clone()),
                code::Action::Callees(q) => ("code.callees", q.symbol.clone()),
                code::Action::Impact { symbol, .. } => ("code.impact", symbol.clone()),
                code::Action::Trace { symbol, .. } => ("code.trace", symbol.clone()),
                code::Action::Architecture { .. } => ("code.architecture", String::new()),
                code::Action::Explain { file, .. } => ("code.explain", file.clone()),
                code::Action::Dependencies { target, .. } => ("code.dependencies", target.clone()),
                code::Action::Tests { symbol, .. } => {
                    ("code.tests", symbol.clone().unwrap_or_default())
                }
                code::Action::BrokenRefs(_) => ("code.broken-refs", String::new()),
                code::Action::Duplicates(_) => ("code.duplicates", String::new()),
                code::Action::Hotspots(_) => ("code.hotspots", String::new()),
                code::Action::Unused(_) => ("code.unused", String::new()),
                code::Action::Status => ("code.status", String::new()),
                code::Action::Verify => ("code.verify", String::new()),
                code::Action::Storage => ("code.storage", String::new()),
                code::Action::Clear { .. } => ("code.clear", String::new()),
            };
            (name, input, None, true)
        }
        Commands::Context { query, project, .. } => {
            ("context", query.clone(), project.clone(), true)
        }
        Commands::Add(args) => ("add", args.content.clone().unwrap_or_default(), args.project.clone(), true),
        Commands::Search { query, project, .. } => {
            ("search", query.clone(), project.clone(), true)
        }
        Commands::Show { id, .. } => ("show", id.clone(), None, true),
        Commands::List { project, .. } => ("list", String::new(), project.clone(), true),
        Commands::Edit { id, .. } => ("edit", id.clone(), None, true),
        Commands::Resolve { id } => ("resolve", id.clone(), None, true),
        Commands::Archive { id } => ("archive", id.clone(), None, true),
        Commands::Rm { id } => ("rm", id.clone(), None, true),
        Commands::Merge { target_id, .. } => ("merge", target_id.clone(), None, true),
        Commands::Consolidate { project, .. } => {
            ("consolidate", String::new(), project.clone(), true)
        }
        Commands::ProjectSummary { project, .. } => {
            ("project-summary", String::new(), project.clone(), true)
        }
        Commands::Hook { platform, .. } => {
            let name = match platform {
                hook::HookPlatform::Claude => "hook.claude",
                hook::HookPlatform::Gemini => "hook.gemini",
                hook::HookPlatform::Cursor => "hook.cursor",
                hook::HookPlatform::Codex => "hook.codex",
            };
            (name, String::new(), None, true)
        }
        Commands::Auth { .. } => ("auth", String::new(), None, false),
        Commands::Sync => ("sync", String::new(), None, true),
        Commands::Alias { .. } => ("alias", String::new(), None, true),
        Commands::Setup { .. } => ("setup", String::new(), None, false),
        Commands::InstallRules { .. } => ("install-rules", String::new(), None, false),
        Commands::Import { .. } => ("import", String::new(), None, true),
        Commands::Gc { .. } => ("gc", String::new(), None, true),
        Commands::Compact { .. } => ("compact", String::new(), None, true),
        Commands::Inbox { .. } => ("inbox", String::new(), None, true),
        Commands::Doctor { .. } => ("doctor", String::new(), None, false),
        Commands::Health => ("health", String::new(), None, true),
        Commands::Backup => ("backup", String::new(), None, true),
        Commands::Link { .. } => ("link", String::new(), None, true),
        Commands::Unlink { .. } => ("unlink", String::new(), None, true),
        Commands::Status { .. } => ("status", String::new(), None, true),
    }
}

fn run_cli() {
    let cli = Cli::parse();
    let (cmd_name, input_text, explicit_project, should_record) =
        command_telemetry_meta(&cli.command);
    aimem_core::telemetry::reset_cache_counters();
    stats::begin_run(cmd_name, &input_text, explicit_project, should_record);
    let started = std::time::Instant::now();
    match run(cli.command) {
        Ok(()) => {
            stats::finish_run(0, started.elapsed().as_millis() as u64);
        }
        Err(err) => {
            stats::finish_run(1, started.elapsed().as_millis() as u64);
            eprintln!("Error: {err}");
            std::process::exit(1);
        }
    }
}

fn emit_captured(cap: daemon::CapturedOutput) {
    if let Some(ref pid) = cap.project_id {
        stats::set_project(pid);
    }
    if let Some(count) = cap.result_count {
        stats::record_results(count);
    }
    if !cap.stderr.is_empty() {
        eprint!("{}", cap.stderr);
    }
    stats::emit_stdout(&cap.stdout);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_context(
    mode_name: &str,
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
    show_tokens: bool,
    json: bool,
) -> Result<daemon::CapturedOutput, String> {
    if token_budget == Some(0) {
        return Err("Expected a positive token budget".into());
    }
    let is_smart = smart || mode_name == "smart";
    let compact = mode_name == "compact" && !full && !is_smart;
    let ceiling = token_budget.or_else(|| {
        if is_smart && max_chars.is_none() {
            Some(tokens::SMART_CONTEXT)
        } else if compact && max_chars.is_none() {
            Some(tokens::DEFAULT_CONTEXT)
        } else {
            None
        }
    });
    let need_tok = ceiling.is_some() || show_tokens;
    let tokenizer = (need_tok && !tokens::is_loaded())
        .then(|| std::thread::spawn(tiktoken_rs::o200k_base_singleton));
    let limit = limit.unwrap_or(if code { 5 } else { 30 });
    let store = open_read_store()?;
    let detected = detect_project(cwd.as_deref());
    let pid = project.unwrap_or_else(|| detected.id.clone());
    let session_key = session
        .or_else(|| std::env::var("AIMEM_SESSION_ID").ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "default".to_string());
    if reset_session {
        let _ = aimem_core::telemetry::reset_session(&session_key, Some(&pid));
    }
    let exclude_seen = if delta {
        aimem_core::telemetry::session_seen_map(&session_key, &pid)
    } else {
        std::collections::HashMap::new()
    };
    let proj = store.get_project(&pid)?.unwrap_or_else(|| Project {
        id: pid.clone(),
        name: detected.name.clone(),
        git_remote: detected.git_remote.clone(),
        summary: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
    });
    let global = if limit == 0 {
        Vec::new()
    } else {
        store.list_memories(Some("global"), i64::MAX as usize)?
    };
    let mut local = if limit == 0 || pid == "global" {
        Vec::new()
    } else {
        store.list_memories(Some(&pid), i64::MAX as usize)?
    };
    let cfg = load_config();
    for source in cfg.sources_for(&pid).into_iter().filter(|_| limit > 0) {
        local.extend(store.list_memories(Some(&source), i64::MAX as usize)?);
    }
    local.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    let mut budget = max_chars.unwrap_or(cfg.context_max_chars);
    if code && max_chars.is_none() {
        budget = budget.min(3600);
    }
    if budget == 0 {
        budget = usize::MAX;
    }
    let mut locations = String::new();
    if code {
        if query.trim().is_empty() {
            return Err("--code requires a non-empty --query".into());
        }
        if pid != detected.id && repo.is_none() {
            return Err("Specify --repo when using --code outside the selected project".into());
        }
        locations = graph::lookup(&detected.root_path, &detected.id, repo.as_deref(), &query)?;
        let cap = if limit == 0 {
            budget.saturating_sub(128)
        } else {
            budget / 2
        }
        .min(2400);
        if locations.chars().count() > cap {
            locations = locations.chars().take(cap).collect();
            if let Some(end) = locations.rfind('\n') {
                locations.truncate(end + 1);
            }
        }
    }
    let (current_branch, git_hints) = if no_git_hints || local.is_empty() {
        (None, Vec::new())
    } else {
        git_context_hints(&detected.root_path)
    };
    let render_mode = if full {
        RenderMode::Full
    } else if is_smart {
        RenderMode::Smart
    } else {
        match mode_name {
            "index" => RenderMode::Index,
            "full" => RenderMode::Full,
            "smart" => RenderMode::Smart,
            _ => RenderMode::Compact,
        }
    };
    let render_opts = RenderOptions {
        mode: render_mode,
        strict_query: strict,
        git_hints,
        current_branch,
        kind_filter: kind,
        tag_filter: tag,
        exclude_seen,
        deduplicate_semantic: !full,
    };
    if let Some(worker) = tokenizer {
        worker.join().map_err(|_| "Tokenizer failed")?;
        tokens::mark_loaded();
    }
    let mut stderr = String::new();
    if json {
        let preview = render_with_options(
            &proj,
            global.clone(),
            local.clone(),
            &query,
            limit,
            budget.saturating_sub(locations.chars().count()),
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
        let rendered_count = preview.entries.iter().filter(|e| !e.omitted).count();
        let mut out = serde_json::json!({
            "project": { "id": proj.id, "name": proj.name, "summary": proj.summary },
            "global": global_out,
            "memories": local_out,
            "used_chars": preview.used_chars,
            "omitted_count": preview.omitted_count,
            "query_hits": preview.query_hits
        });
        if code {
            out["code"] = locations.into();
        }
        if delta && !preview.delivered_ids.is_empty() {
            let _ = aimem_core::telemetry::record_session_delivered(
                &session_key,
                &pid,
                &preview.delivered_ids,
            );
        }
        let stdout = format!("{out}\n");
        if show_tokens {
            stderr = format!("o200k_base: {} tokens\n", tokens::count(&stdout));
        }
        return Ok(daemon::CapturedOutput {
            stdout,
            stderr,
            result_count: Some(if query.trim().is_empty() {
                rendered_count
            } else {
                preview.query_hits
            }),
            project_id: Some(pid),
            tokens_exact: tokens::is_loaded(),
        });
    }
    let preview = render_with_options(
        &proj,
        global,
        local,
        &query,
        limit,
        budget.saturating_sub(locations.chars().count()),
        &render_opts,
    );
    let rendered_count = preview.entries.iter().filter(|e| !e.omitted).count();
    let result_count = if query.trim().is_empty() {
        rendered_count
    } else {
        preview.query_hits
    };
    if delta && preview.delivered_ids.is_empty() && locations.is_empty() {
        let stdout = "[No context changes since last check in this session.]\n".to_string();
        if show_tokens {
            stderr = format!("o200k_base: {} tokens\n", tokens::count(&stdout));
        }
        return Ok(daemon::CapturedOutput {
            stdout,
            stderr,
            result_count: Some(0),
            project_id: Some(pid),
            tokens_exact: tokens::is_loaded(),
        });
    }
    let mut notice = String::new();
    if preview.omitted_count > 0 || preview.truncated_count > 0 {
        notice = format!(
            "\n[{} omitted, {} truncated. Refine with --query.]\n",
            preview.omitted_count, preview.truncated_count
        );
    }
    if !query.trim().is_empty() && preview.query_hits == 0 {
        notice.push_str("[No direct matches. Try aimem search.]\n");
    }
    let stdout = match ceiling {
        Some(limit) if is_smart => tokens::context_smart(&preview, &locations, &notice, limit),
        Some(limit) => tokens::context(&preview, &locations, &notice, limit),
        None => format!("{}{locations}{notice}", preview.rendered),
    };
    if delta && !preview.delivered_ids.is_empty() {
        let actually_sent: Vec<(String, String)> = preview
            .delivered_ids
            .iter()
            .filter(|(id, _)| {
                let sid = short_id(id);
                stdout.contains(&format!("#{sid}]")) || stdout.contains(&format!("id: {sid}"))
            })
            .cloned()
            .collect();
        let _ = aimem_core::telemetry::record_session_delivered(&session_key, &pid, &actually_sent);
    }
    if show_tokens {
        stderr = format!("o200k_base: {} tokens\n", tokens::count(&stdout));
    }
    Ok(daemon::CapturedOutput {
        stdout,
        stderr,
        result_count: Some(result_count),
        project_id: Some(pid),
        tokens_exact: tokens::is_loaded(),
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_search(
    query: String,
    mode_name: Option<&str>,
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
) -> Result<daemon::CapturedOutput, String> {
    let store = open_read_store()?;
    let brief = brief || mode_name == Some("index");
    let full = full || mode_name == Some("full");
    let pid = if let Some(p) = project {
        Some(p)
    } else if project_only {
        Some(detect_project(cwd.as_deref()).id)
    } else {
        None
    };
    let opts = SearchOptions {
        include_inactive,
        kind: kind.clone(),
        tag: tag.clone(),
    };
    let res = store.search_memories_with_options(&query, pid.as_deref(), limit, &opts)?;
    let count = res.memories.len();
    let stdout = if json {
        let items: Vec<_> = res.memories.iter().map(compact_memory_json).collect();
        let payload = serde_json::json!({
            "relaxed": res.relaxed,
            "matched_terms": res.matched_terms,
            "total_terms": res.total_terms,
            "items": items
        });
        format!("{}\n", serde_json::to_string(&payload).unwrap())
    } else if res.memories.is_empty() {
        let mut out = format!("No matches for \"{query}\".\n");
        if pid.is_some() {
            if let Ok(global_res) = store.search_memories_with_options(&query, None, 5, &opts) {
                if !global_res.memories.is_empty() {
                    out.push_str(&format!(
                        "Hint: {} matches exist across other projects — retry without --project-only.\n",
                        global_res.memories.len()
                    ));
                }
            }
        }
        if !include_inactive {
            let inc_opts = SearchOptions {
                include_inactive: true,
                kind,
                tag,
            };
            if let Ok(inc_res) =
                store.search_memories_with_options(&query, pid.as_deref(), 5, &inc_opts)
            {
                if !inc_res.memories.is_empty() {
                    out.push_str(&format!(
                        "Hint: {} inactive/resolved matches found — retry with --include-inactive.\n",
                        inc_res.memories.len()
                    ));
                }
            }
        }
        out
    } else {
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
            if brief {
                let first_line: String = m
                    .content
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or(&m.content)
                    .trim()
                    .chars()
                    .take(100)
                    .collect();
                out.push_str(&format!(
                    "[{}#{}] ({}){} — {}\n",
                    m.kind,
                    short_id(&m.id),
                    m.project_id,
                    tags_part,
                    first_line
                ));
            } else if full {
                out.push_str(&format!(
                    "[{}#{}] ({}){} — {}\n",
                    m.kind,
                    short_id(&m.id),
                    m.project_id,
                    tags_part,
                    m.content
                ));
            } else {
                let mut snip: String = m.content.chars().take(260).collect();
                if snip.chars().count() < m.content.chars().count() {
                    snip.push('…');
                }
                out.push_str(&format!(
                    "[{}#{}] ({}){} — {}\n",
                    m.kind,
                    short_id(&m.id),
                    m.project_id,
                    tags_part,
                    snip
                ));
            }
        }
        out
    };
    Ok(daemon::CapturedOutput {
        stdout,
        stderr: String::new(),
        result_count: Some(count),
        project_id: pid,
        tokens_exact: false,
    })
}

fn context_mode_str(mode: ContextMode) -> &'static str {
    match mode {
        ContextMode::Compact => "compact",
        ContextMode::Index => "index",
        ContextMode::Full => "full",
        ContextMode::Smart => "smart",
    }
}

fn run(cmd: Commands) -> Result<(), String> {
    match cmd {
        Commands::Mcp => mcp::serve()?,
        Commands::Handoff { action } => {
            let proj = detect_project(None);
            match action {
                HandoffAction::Save {
                    title,
                    summary,
                    next_steps,
                    files,
                    agent,
                } => {
                    let h = aimem_core::telemetry::save_handoff(
                        &proj.id,
                        &title,
                        &summary,
                        &next_steps,
                        &files,
                        &agent,
                    )
                    .map_err(|e| e.to_string())?;
                    println!("{}", serde_json::to_string(&h).unwrap());
                }
                HandoffAction::List { all, json } => {
                    let list = aimem_core::telemetry::list_handoffs(&proj.id, all)
                        .map_err(|e| e.to_string())?;
                    if json {
                        println!("{}", serde_json::to_string(&list).unwrap());
                    } else if list.is_empty() {
                        println!("No pending handoffs.");
                    } else {
                        for h in list {
                            println!(
                                "[{}#{}] {} (from={} claimed={})",
                                h.status, h.id, h.title, h.from_agent, h.claimed_by
                            );
                        }
                    }
                }
                HandoffAction::Claim { id, agent } => {
                    let ok = aimem_core::telemetry::claim_handoff(&id, &agent)
                        .map_err(|e| e.to_string())?;
                    if !ok {
                        return Err(format!("Handoff not found: {id}"));
                    }
                    println!("Claimed {id} by {agent}");
                }
                HandoffAction::Done { id } => {
                    let ok = aimem_core::telemetry::complete_handoff(&id)
                        .map_err(|e| e.to_string())?;
                    if !ok {
                        return Err(format!("Handoff not found: {id}"));
                    }
                    println!("Completed {id}");
                }
            }
        }
        Commands::Session { action } => {
            let proj = detect_project(None);
            let sess_key = |opt: Option<String>| {
                opt.filter(|s| !s.trim().is_empty())
                    .or_else(|| std::env::var("AIMEM_SESSION_ID").ok().filter(|s| !s.is_empty()))
                    .unwrap_or_else(|| "default".into())
            };
            match action {
                SessionAction::Reads { session, json } => {
                    let key = sess_key(session);
                    let map = aimem_core::telemetry::session_read_files(&key, &proj.id);
                    if json {
                        println!("{}", serde_json::json!({ "session": key, "files": map }));
                    } else if map.is_empty() {
                        println!("No files recorded as read for session '{key}'.");
                    } else {
                        for f in map.keys() {
                            println!("{f}");
                        }
                    }
                }
                SessionAction::MarkRead { files, session } => {
                    let key = sess_key(session);
                    for f in &files {
                        let st = match std::fs::metadata(proj.root_path.join(f)) {
                            Ok(m) => {
                                let ns = m
                                    .modified()
                                    .ok()
                                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                    .map(|d| d.as_nanos())
                                    .unwrap_or(0);
                                format!("{}:{ns}", m.len())
                            }
                            Err(_) => "-".into(),
                        };
                        aimem_core::telemetry::record_file_read(&key, &proj.id, f, &st)
                            .map_err(|e| e.to_string())?;
                    }
                    println!("Marked {} file(s) as read for session '{key}'.", files.len());
                }
                SessionAction::Reset { session } => {
                    let key = sess_key(session);
                    let n = aimem_core::telemetry::reset_session_reads(&key, Some(&proj.id))
                        .map_err(|e| e.to_string())?;
                    println!("Cleared {n} read file record(s) for session '{key}'.");
                }
            }
        }
        Commands::Daemon { action } => daemon::run(action)?,
        Commands::Stats(args) => stats::run(args)?,
        Commands::Benchmark(args) => benchmark::run(*args)?,
        Commands::Checks { action } => checks::run(action)?,
        Commands::Release { action } => checks::readiness(action)?,
        Commands::Memory { action } => assistant::memory(action)?,
        Commands::Tokens { text } => {
            let input = match text {
                Some(value) => value,
                None => {
                    let mut value = String::new();
                    std::io::stdin()
                        .read_to_string(&mut value)
                        .map_err(|e| e.to_string())?;
                    value
                }
            };
            println!("{}", tokens::count(&input));
        }
        Commands::Task {
            query,
            budget,
            base,
            tokens,
            json,
            cwd,
        } => {
            let abs_cwd = cwd.or_else(|| std::env::current_dir().ok());
            if let Some(res) = daemon::try_call(daemon::DaemonOp::Task {
                query: query.clone(),
                budget,
                base: base.clone(),
                tokens,
                json,
                cwd: abs_cwd.clone(),
            }) {
                return res;
            }
            assistant::task(&query, budget, base.as_deref(), tokens, json, abs_cwd.as_deref())?
        }
        Commands::Code { cwd, action } => {
            let abs_cwd = cwd.or_else(|| std::env::current_dir().ok());
            match &action {
                code::Action::Tree { json } => {
                    if let Some(res) = daemon::try_call(daemon::DaemonOp::CodeTree {
                        cwd: abs_cwd.clone(),
                        json: *json,
                    }) {
                        return res;
                    }
                }
                code::Action::Brief {
                    target,
                    limit,
                    json,
                } => {
                    if let Some(res) = daemon::try_call(daemon::DaemonOp::CodeBrief {
                        cwd: abs_cwd.clone(),
                        target: target.clone(),
                        limit: *limit,
                        json: *json,
                    }) {
                        return res;
                    }
                }
                _ => {}
            }
            code::run(action, abs_cwd.as_deref()).map_err(|e| e.to_string())?
        }
        Commands::Context {
            mode,
            full,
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
            smart,
            delta,
            session,
            reset_session,
            json,
        } => {
            let abs_cwd = cwd.or_else(|| std::env::current_dir().ok());
            let mode_str = context_mode_str(mode);
            if let Some(res) = daemon::try_call(daemon::DaemonOp::Context {
                mode: mode_str.to_string(),
                full,
                smart,
                delta,
                session: session.clone(),
                reset_session,
                query: query.clone(),
                strict,
                no_git_hints,
                kind: kind.clone(),
                tag: tag.clone(),
                code,
                repo: repo.clone(),
                project: project.clone(),
                cwd: abs_cwd.clone(),
                limit,
                max_chars,
                token_budget,
                tokens,
                json,
            }) {
                return res;
            }
            let cap = render_context(
                mode_str,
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
                abs_cwd,
                limit,
                max_chars,
                token_budget,
                tokens,
                json,
            )?;
            emit_captured(cap);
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
            let abs_cwd = cwd.or_else(|| std::env::current_dir().ok());
            let mode_str = mode.map(context_mode_str);
            if let Some(res) = daemon::try_call(daemon::DaemonOp::Search {
                query: query.clone(),
                mode: mode_str.map(str::to_string),
                project_only,
                project: project.clone(),
                cwd: abs_cwd.clone(),
                kind: kind.clone(),
                tag: tag.clone(),
                include_inactive,
                brief,
                full,
                limit,
                json,
            }) {
                return res;
            }
            let cap = render_search(
                query,
                mode_str,
                project_only,
                project,
                abs_cwd,
                kind,
                tag,
                include_inactive,
                brief,
                full,
                limit,
                json,
            )?;
            emit_captured(cap);
        }
        Commands::Show { id, json } => {
            let db = Database::open_read_only_default().map_err(|e| e.to_string())?;
            let Some(m) = db.get_memory_by_prefix(&id).map_err(|e| e.to_string())? else {
                return Err(format!("Not found: {id}"));
            };
            if json {
                println!("{}", serde_json::to_string(&m).unwrap());
            } else {
                println!("ID:      {}", m.id);
                println!("Project: {}", m.project_id);
                println!("Kind:    {}", m.kind);
                println!("Tags:    {}", if m.tags.is_empty() { "-" } else { &m.tags });
                println!("Agent:   {}", m.source_agent);
                println!("Updated: {}", m.updated_at);
                println!("\n{}", m.content);
            }
        }
        Commands::List {
            projects,
            project,
            cwd,
            limit,
        } => {
            let store = open_read_store()?;
            if projects {
                for (p, count) in store.list_projects_with_counts()? {
                    println!("{} — {} ({count} memories)", p.id, p.name);
                }
                return Ok(());
            }
            let pid = project.unwrap_or_else(|| detect_project(cwd.as_deref()).id);
            let items = store.list_memories(Some(&pid), limit)?;
            for m in items {
                println!("[{}#{}] — {}", m.kind, short_id(&m.id), m.content);
            }
        }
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
                std::io::stdin().read_to_string(&mut buf).map_err(|e| e.to_string())?;
                Some(buf.trim().to_string())
            } else {
                content
            };
            if resolved_content.is_none() && kind.is_none() && tags.is_none() {
                return Err(
                    "Provide at least one of --content, --stdin, --content-file, --kind, or --tags."
                        .to_string(),
                );
            }
            let db = Database::open_default().map_err(|e| e.to_string())?;
            match db
                .update_memory_by_prefix(
                    &id,
                    kind.as_deref(),
                    resolved_content.as_deref(),
                    tags.as_deref(),
                )
                .map_err(|e| e.to_string())?
            {
                Some(m) => {
                    refresh_mirror_if_configured(&db);
                    println!("Updated [{}] {} — {}", m.kind, short_id(&m.id), m.content);
                }
                None => println!("Not found: {id}"),
            }
        }
        Commands::Resolve { id } => {
            let db = Database::open_default().map_err(|e| e.to_string())?;
            match db
                .append_tag_by_prefix(&id, "status:resolved")
                .map_err(|e| e.to_string())?
            {
                Some(m) => {
                    refresh_mirror_if_configured(&db);
                    println!("Resolved [{}#{}] (tags: {})", m.kind, short_id(&m.id), m.tags);
                }
                None => println!("Not found: {id}"),
            }
        }
        Commands::Archive { id } => {
            let db = Database::open_default().map_err(|e| e.to_string())?;
            match db
                .append_tag_by_prefix(&id, "status:archived")
                .map_err(|e| e.to_string())?
            {
                Some(m) => {
                    refresh_mirror_if_configured(&db);
                    println!("Archived [{}#{}] (tags: {})", m.kind, short_id(&m.id), m.tags);
                }
                None => println!("Not found: {id}"),
            }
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
        Commands::Consolidate { project, cwd, json } => {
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
                    let ids: Vec<_> = c.items.iter().map(|i| format!("{}({})", i.id, i.kind)).collect();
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
                    "  Stale code links (deleted/renamed symbols/files): {}",
                    packet.stale_code_links.len()
                );
                for l in &packet.stale_code_links {
                    println!(
                        "    [#{}] missing {}:{}",
                        short_id(&l.memory_id),
                        l.target_kind,
                        l.target_key
                    );
                }
                println!(
                    "\nActions: merge duplicates via 'aimem merge <target> <src...>', resolve fixed bugs via 'aimem resolve <id>', replace outdated facts via 'aimem add --supersedes <id>', set summary via 'aimem project-summary --set \"...\"'."
                );
            }
        }
        Commands::ProjectSummary { set, project, cwd } => {
            let detected = detect_project(cwd.as_deref());
            let pid = project.unwrap_or_else(|| detected.id.clone());
            stats::set_project(&pid);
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
        Commands::Hook { platform, cwd } => {
            hook::run(platform, cwd.as_deref());
        }
        Commands::Rm { id } => {
            let db = Database::open_default().map_err(|e| e.to_string())?;
            match db
                .soft_delete_memory_by_prefix(&id)
                .map_err(|e| e.to_string())?
            {
                Some(full_id) => {
                    refresh_mirror_if_configured(&db);
                    println!("Deleted {full_id}");
                }
                None => println!("Not found: {id}"),
            }
        }
        Commands::Auth {
            client_id,
            client_secret,
        } => {
            let mut cfg = load_config();
            if let Some(id) = client_id {
                cfg.google_client_id = Some(id);
            }
            if let Some(sec) = client_secret {
                cfg.google_client_secret = Some(sec);
            }
            save_config(&mut cfg).map_err(|e| e.to_string())?;
            authenticate_google(&mut cfg).map_err(|e| e.to_string())?;
            println!("Google Drive authenticated successfully.");
        }
        Commands::Sync => {
            let mut db = Database::open_default().map_err(|e| e.to_string())?;
            let mut cfg = load_config();
            let report = sync_with_drive(&mut db, &mut cfg).map_err(|e| e.to_string())?;
            println!(
                "Synced at {}: +{} added, ~{} updated, {} total memories uploaded.",
                report.synced_at,
                report.merged.memories_added,
                report.merged.memories_updated,
                report.uploaded_memories
            );
        }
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
        Commands::Setup { all_rules, no_mcp } => {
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
            }
            println!("Done. Open a new shell and run `aimem doctor` or `aimem status`.");
        }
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
        Commands::Inbox { action } => match action {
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
                println!(
                    "AIMEM_INBOX_DIR:    {}",
                    env_dir.as_deref().unwrap_or("not set")
                );
                println!("Allow all projects: {}", settings.allow_all_projects);
                println!("Allowed projects:   {}", settings.projects.len());
                let active_dir = env_dir.map(std::path::PathBuf::from).or(settings.directory);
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
        },
        Commands::Doctor { fix } => {
            run_doctor(fix);
        }
        Commands::Health => {
            let db = Database::open_read_only_default().map_err(|e| e.to_string())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&db.health().map_err(|e| e.to_string())?).unwrap()
            );
        }
        Commands::Backup => {
            let db = Database::open_read_only_default().map_err(|e| e.to_string())?;
            println!(
                "{}",
                db.backup("manual").map_err(|e| e.to_string())?.display()
            );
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
        Commands::Status { cwd } => {
            let store = open_read_store()?;
            let cfg = load_config();
            let detected = detect_project(cwd.as_deref());
            let projects = store.list_projects()?;
            let active_memories = store.count_memories()?;
            let db_size = std::fs::metadata(data_dir().join("memory.db"))
                .map(|m| format_bytes(m.len()))
                .unwrap_or_else(|_| "via mirror".into());
            let inbox = InboxSettings::load().ok();
            let inbox_dir = configured_inbox_dir();
            let inbox_summary = match inbox_dir {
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
            println!("Active memories:  {}", active_memories);
            println!("Inbox:            {inbox_summary}");
            println!("Google connected: {}", cfg.google_refresh_token.is_some());
            println!(
                "Last sync:        {}",
                cfg.last_sync_at.as_deref().unwrap_or("never")
            );
        }
    }
    Ok(())
}

fn run_doctor(fix: bool) {
    if fix {
        match install_global_rules_selective(false) {
            Ok(paths) => println!("[FIX ] updated {} agent rule/hook config(s)", paths.len()),
            Err(e) => println!("[WARN] install rules failed: {e}"),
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
            println!(
                "[OK  ] db read: {} ({size}, {count} active)",
                db_path.display()
            );
        }
        Err(e) => println!("[FAIL] db read: {} ({e})", db_path.display()),
    }
    match Database::open_default() {
        Ok(_) => println!("[OK  ] db write: accessible"),
        Err(e) => println!("[WARN] db write: {e}"),
    }

    let env_inbox = std::env::var("AIMEM_INBOX_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let settings = InboxSettings::load().ok();
    let inbox_dir = env_inbox
        .as_ref()
        .map(std::path::PathBuf::from)
        .or_else(|| settings.as_ref().and_then(|s| s.directory.clone()));
    match inbox_dir {
        Some(dir) => {
            let exists = dir.is_dir();
            let pending = count_pending_inbox_files(&dir);
            let allow_all = settings.as_ref().is_some_and(|s| s.allow_all_projects);
            let proj_cnt = settings.as_ref().map(|s| s.projects.len()).unwrap_or(0);
            let mirror_ok = dir.join(MIRROR_FILENAME).is_file();
            let tag = if exists && env_inbox.is_some() && mirror_ok {
                "OK  "
            } else {
                "WARN"
            };
            println!(
                "[{tag}] inbox: {} (exists={exists}, env_set={}, allow_all={allow_all}, projects={proj_cnt}, mirror={mirror_ok}, pending={pending})",
                dir.display(),
                env_inbox.is_some()
            );
        }
        None => println!("[WARN] inbox: not configured (no AIMEM_INBOX_DIR or inbox.json)"),
    }

    let home = home_dir();
    let rule_files = [
        ("Claude", home.join(".claude").join("CLAUDE.md")),
        (
            "Antigravity AGENTS",
            home.join(".gemini").join("antigravity").join("AGENTS.md"),
        ),
        ("Gemini", home.join(".gemini").join("GEMINI.md")),
        ("Codex", home.join(".codex").join("AGENTS.md")),
        (
            "Cursor",
            home.join(".cursor").join("rules").join("aimem.mdc"),
        ),
    ];
    for (name, path) in rule_files {
        let has_block = std::fs::read_to_string(&path)
            .map(|c| c.contains("<!-- AI-MEMORY-START -->"))
            .unwrap_or(false);
        let tag = if has_block { "OK  " } else { "WARN" };
        println!("[{tag}] rule {name}: {}", path.display());
    }

    let claude_settings = home.join(".claude").join("settings.json");
    let (has_perm, has_deprecated_perm, has_hook) = std::fs::read_to_string(&claude_settings)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .map(|v| {
            let arr = v["permissions"]["allow"].as_array();
            let modern = arr.is_some_and(|a| a.iter().any(|x| x.as_str() == Some("Bash(aimem *)")));
            let legacy = arr.is_some_and(|a| a.iter().any(|x| x.as_str() == Some("Bash(aimem:*)")));
            let hook = v["hooks"]["SessionStart"].as_array().is_some_and(|a| {
                serde_json::to_string(a)
                    .is_ok_and(|s| s.contains("aimem hook claude") || s.contains("aimem context"))
            });
            (modern, legacy, hook)
        })
        .unwrap_or((false, false, false));
    let tag = if has_perm && has_hook { "OK  " } else { "WARN" };
    println!(
        "[{tag}] claude settings: allow_aimem={has_perm}{} session_start_hook={has_hook}",
        if has_deprecated_perm {
            " (deprecated Bash(aimem:*) found; run aimem install-rules)"
        } else {
            ""
        }
    );

    let gemini_settings = home.join(".gemini").join("settings.json");
    let gemini_ok = std::fs::read_to_string(&gemini_settings)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .is_some_and(|v| {
            v["hooksConfig"]["enabled"] == true
                && serde_json::to_string(&v["hooks"]).is_ok_and(|s| s.contains("aimem hook gemini"))
        });
    println!(
        "[{}] gemini hooks: {}",
        if gemini_ok { "OK  " } else { "WARN" },
        gemini_settings.display()
    );

    let cursor_hooks = home.join(".cursor").join("hooks.json");
    let cursor_ok = std::fs::read_to_string(&cursor_hooks)
        .ok()
        .is_some_and(|s| s.contains("aimem hook cursor"));
    println!(
        "[{}] cursor hooks: {}",
        if cursor_ok { "OK  " } else { "WARN" },
        cursor_hooks.display()
    );

    let codex_rules = home.join(".codex").join("rules").join("default.rules");
    let codex_ok = std::fs::read_to_string(&codex_rules)
        .ok()
        .is_some_and(|s| s.contains(r#"prefix_rule(pattern=["aimem"]"#));
    println!(
        "[{}] codex rules: {}",
        if codex_ok { "OK  " } else { "WARN" },
        codex_rules.display()
    );

    let detected = detect_project(None);
    if detected.id != "global" && detected.root_path.is_dir() {
        match graph::status(&detected.id) {
            Ok(Some(st)) => {
                let st = match graph::verify(&detected.root_path, &detected.id) {
                    Ok(state) if state.fresh => st,
                    Ok(state) if !fix => {
                        println!(
                            "[WARN] code graph stale ({} changed, {} skipped)",
                            state.changed.len(),
                            state.skipped
                        );
                        return;
                    }
                    Ok(_) => match graph::index(&detected.root_path, &detected.id, false) {
                        Ok(report) if report.stats.skipped == 0 => report.stats,
                        Ok(report) => {
                            println!("[WARN] incomplete graph: {} skipped", report.stats.skipped);
                            return;
                        }
                        Err(error) => {
                            println!("[WARN] index failed: {error}");
                            return;
                        }
                    },
                    Err(error) => {
                        println!("[WARN] verification failed: {error}");
                        return;
                    }
                };
                println!(
                    "[OK  ] code graph: {} ({} files, {} symbols, {} calls)",
                    detected.id, st.files, st.symbols, st.calls
                );
            }
            Ok(None) => match graph::index(&detected.root_path, &detected.id, false) {
                Ok(report) => println!(
                    "[OK  ] code graph: auto-built {} ({} files, {} symbols, {} calls)",
                    detected.id, report.stats.files, report.stats.symbols, report.stats.calls
                ),
                Err(e) => println!("[WARN] code graph auto-build failed: {e}"),
            },
            Err(e) => println!("[WARN] code graph: {e}"),
        }
    } else {
        println!("[INFO] code graph: not in a local project folder");
    }
}
