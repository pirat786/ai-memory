use crate::tokens;
use aimem_core::{
    context::split_camel_and_snake,
    graph,
    project::detect_project,
    semantic,
    telemetry::percentile_u64,
};
use chrono::Utc;
use clap::Args;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const SCHEMA_VERSION: u32 = 1;

#[derive(Args, Debug)]
pub struct BenchmarkArgs {
    /// Compare Rust source retrieval against ripgrep using a JSON fixture (requires Node.js and rg)
    #[arg(long, value_name = "FIXTURE", conflicts_with_all = ["suite", "compare", "compare_bin", "export_suite", "use_daemon", "repos", "model", "fail_on_regression"])]
    pub ab: Option<PathBuf>,
    /// Measure task --code-only instead of automatic task output in A/B mode
    #[arg(long, requires = "ab")]
    pub code_only: bool,
    /// Load benchmark suite from a JSON or JSONL file
    #[arg(long)]
    pub suite: Option<PathBuf>,
    /// Target repository path (repeatable) for auto-generated benchmarks
    #[arg(long = "repo")]
    pub repos: Vec<PathBuf>,
    /// Target number of auto-generated queries when --suite is omitted
    #[arg(long, default_value_t = 100)]
    pub auto_generate: usize,
    /// Export the loaded or generated suite JSON for reproducible reruns
    #[arg(long)]
    pub export_suite: Option<PathBuf>,
    /// Write benchmark report JSON to this path
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Compare against a saved baseline JSON report
    #[arg(long)]
    pub compare: Option<PathBuf>,
    /// Saved candidate JSON report for offline comparison with --compare
    #[arg(long, requires = "compare")]
    pub candidate: Option<PathBuf>,
    /// Run the same suite against another aimem executable as baseline
    #[arg(long, conflicts_with = "compare")]
    pub compare_bin: Option<PathBuf>,
    /// Measured iterations per query
    #[arg(long, default_value_t = 1)]
    pub runs: usize,
    /// Warmup queries per repo before measurement
    #[arg(long, default_value_t = 1)]
    pub warmup: usize,
    /// Override AIMEM_MODEL_DIR ("off" or directory path)
    #[arg(long)]
    pub model: Option<String>,
    /// Exit non-zero if comparison detects regressions
    #[arg(long)]
    pub fail_on_regression: bool,
    /// Start an isolated local aimem daemon for each benchmarked repo
    #[arg(long)]
    pub use_daemon: bool,
    /// Emit JSON output to stdout
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkSuite {
    pub schema_version: u32,
    pub name: String,
    pub repos: Vec<RepoSpec>,
    pub cases: Vec<BenchmarkCase>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RepoSpec {
    pub id: String,
    #[serde(default)]
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub files: Vec<SyntheticFile>,
    #[serde(default)]
    pub memories: Vec<SeedMemory>,
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyntheticFile {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeedMemory {
    pub content: String,
    #[serde(default = "default_note_kind")]
    pub kind: String,
    #[serde(default)]
    pub tags: String,
}

fn default_note_kind() -> String {
    "note".into()
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CaseKind {
    Task,
    Search,
    Context,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkCase {
    pub id: String,
    pub repo: String,
    pub kind: CaseKind,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub budget: Option<usize>,
    #[serde(default)]
    pub expected_files: Vec<String>,
    #[serde(default)]
    pub expected_symbols: Vec<String>,
    #[serde(default)]
    pub expected_memories: Vec<String>,
    #[serde(default)]
    pub negative: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JsonlCaseLine {
    id: String,
    #[serde(default)]
    repo: String,
    #[serde(default)]
    repo_path: Option<PathBuf>,
    kind: CaseKind,
    #[serde(default)]
    category: String,
    #[serde(default)]
    query: String,
    #[serde(default)]
    budget: Option<usize>,
    #[serde(default)]
    expected_files: Vec<String>,
    #[serde(default)]
    expected_symbols: Vec<String>,
    #[serde(default)]
    expected_memories: Vec<String>,
    #[serde(default)]
    negative: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LatencyStats {
    pub count: usize,
    pub avg_ms: f64,
    pub p50_ms: u64,
    pub p95_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CategoryMetrics {
    pub count: usize,
    pub hit_at_1: f64,
    pub hit_at_3: f64,
    pub hit_at_5: f64,
    pub recall_at_5: f64,
    pub mrr: f64,
    pub ndcg_at_5: f64,
    pub avg_tokens: f64,
    pub p50_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RepoReport {
    pub id: String,
    pub files: usize,
    pub symbols: usize,
    pub calls: usize,
    pub index_latency_ms: u64,
    pub queries: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SummaryMetrics {
    pub total_cases: usize,
    pub retrieval_cases: usize,
    pub hit_at_1: f64,
    pub hit_at_3: f64,
    pub hit_at_5: f64,
    pub recall_at_5: f64,
    pub mrr: f64,
    pub ndcg_at_5: f64,
    pub cross_lingual_cases: usize,
    pub cross_lingual_hit_at_1: Option<f64>,
    pub cross_lingual_hit_at_3: Option<f64>,
    pub cross_lingual_mrr: Option<f64>,
    pub negative_cases: usize,
    pub false_positive_rate: Option<f64>,
    pub initial_context_tokens_avg: Option<f64>,
    pub task_tokens_avg: Option<f64>,
    pub index_latency_ms_avg: f64,
    pub context_latency_ms: LatencyStats,
    pub search_latency_ms: LatencyStats,
    pub task_latency_ms: LatencyStats,
    pub by_category: BTreeMap<String, CategoryMetrics>,
    pub by_repo: Vec<RepoReport>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaseResult {
    pub id: String,
    pub repo: String,
    pub kind: CaseKind,
    pub category: String,
    pub query: String,
    pub negative: bool,
    pub ok: bool,
    pub error: Option<String>,
    pub tokens: usize,
    pub latency_ms: u64,
    pub returned_count: usize,
    pub hit_at_1: Option<f64>,
    pub hit_at_3: Option<f64>,
    pub hit_at_5: Option<f64>,
    pub recall_at_5: Option<f64>,
    pub mrr: Option<f64>,
    pub ndcg_at_5: Option<f64>,
    pub false_positive: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkReport {
    pub schema_version: u32,
    pub timestamp: String,
    pub suite_name: String,
    pub aimem_version: String,
    pub binary: String,
    pub os: String,
    pub model_mode: String,
    pub runs: usize,
    pub warmup: usize,
    pub summary: SummaryMetrics,
    pub cases: Vec<CaseResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricDelta {
    pub metric: String,
    pub baseline: f64,
    pub candidate: f64,
    pub delta: f64,
    pub regression: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompareReport {
    pub baseline: String,
    pub candidate: String,
    pub has_regression: bool,
    pub deltas: Vec<MetricDelta>,
}

#[derive(Debug, Clone, Default)]
struct ReturnedItem {
    file: Option<String>,
    symbol: Option<String>,
    memory: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct RankingScores {
    hit_at_1: f64,
    hit_at_3: f64,
    hit_at_5: f64,
    recall_at_5: f64,
    mrr: f64,
    ndcg_at_5: f64,
}

struct TempDirGuard(PathBuf);

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self, String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "{prefix}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn norm_path(p: &str) -> String {
    let s = p.trim().replace('\\', "/").to_ascii_lowercase();
    s.strip_prefix("./").unwrap_or(&s).to_string()
}

fn path_matches(actual: &str, expected: &str) -> bool {
    let a = norm_path(actual);
    let e = norm_path(expected);
    if e.is_empty() || a.is_empty() {
        return false;
    }
    a == e || a.ends_with(&format!("/{e}"))
}

fn parse_def_line(line: &str) -> (Option<String>, Option<String>) {
    // Expected format from graph::related_code: "path/to/file.rs:42 symbol_name"
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with("Index unavailable:") {
        return (None, None);
    }
    let mut parts = trimmed.split_whitespace();
    let Some(loc) = parts.next() else {
        return (None, None);
    };
    let sym = parts.next().map(|s| s.to_string());
    let file = match loc.rsplit_once(':') {
        Some((f, line_no)) if line_no.chars().all(|c| c.is_ascii_digit()) => Some(f.to_string()),
        _ => Some(loc.to_string()),
    };
    (file, sym)
}

fn evaluate_ranking(
    returned: &[ReturnedItem],
    expected_files: &[String],
    expected_symbols: &[String],
    expected_memories: &[String],
) -> RankingScores {
    let exp_files: Vec<String> = expected_files
        .iter()
        .map(|s| norm_path(s))
        .filter(|s| !s.is_empty())
        .collect();
    let exp_syms: Vec<String> = expected_symbols
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let exp_mems: Vec<String> = expected_memories
        .iter()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let total_targets = if !exp_files.is_empty() || !exp_syms.is_empty() || !exp_mems.is_empty() {
        exp_files.len() + exp_syms.len() + exp_mems.len()
    } else {
        return RankingScores::default();
    };

    let mut matched_files = BTreeSet::new();
    let mut matched_syms = BTreeSet::new();
    let mut matched_mems = BTreeSet::new();
    let mut first_hit_rank: Option<usize> = None;
    let mut dcg = 0.0f64;

    for (idx, item) in returned.iter().enumerate() {
        let rank = idx + 1;
        let mut is_hit = false;
        let mut is_new_target_hit = false;

        if let Some(ref f) = item.file {
            for (ti, ef) in exp_files.iter().enumerate() {
                if path_matches(f, ef) {
                    is_hit = true;
                    if rank <= 5 && matched_files.insert(ti) {
                        is_new_target_hit = true;
                    }
                }
            }
        }
        if let Some(ref s) = item.symbol {
            let sl = s.trim().to_ascii_lowercase();
            for (ti, es) in exp_syms.iter().enumerate() {
                if sl == *es {
                    is_hit = true;
                    if rank <= 5 && matched_syms.insert(ti) {
                        is_new_target_hit = true;
                    }
                }
            }
        }
        if let Some(ref m) = item.memory {
            let ml = m.to_lowercase();
            for (ti, em) in exp_mems.iter().enumerate() {
                if ml.contains(em) {
                    is_hit = true;
                    if rank <= 5 && matched_mems.insert(ti) {
                        is_new_target_hit = true;
                    }
                }
            }
        }

        if is_hit && first_hit_rank.is_none() {
            first_hit_rank = Some(rank);
        }
        if rank <= 5 && is_new_target_hit {
            dcg += 1.0 / (rank as f64 + 1.0).log2();
        }
    }

    let ideal_hits = total_targets.min(5);
    let idcg: f64 = (1..=ideal_hits)
        .map(|r| 1.0 / (r as f64 + 1.0).log2())
        .sum();

    let covered = matched_files.len() + matched_syms.len() + matched_mems.len();
    RankingScores {
        hit_at_1: f64::from(first_hit_rank == Some(1)),
        hit_at_3: f64::from(first_hit_rank.is_some_and(|r| r <= 3)),
        hit_at_5: f64::from(first_hit_rank.is_some_and(|r| r <= 5)),
        recall_at_5: covered as f64 / total_targets as f64,
        mrr: first_hit_rank.map_or(0.0, |r| 1.0 / r as f64),
        ndcg_at_5: if idcg > 0.0 {
            (dcg / idcg).min(1.0)
        } else {
            0.0
        },
    }
}

fn parse_suite(path: &Path) -> Result<BenchmarkSuite, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("Failed to read suite: {e}"))?;
    let is_jsonl = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"));
    if is_jsonl {
        let mut repos_map: BTreeMap<String, RepoSpec> = BTreeMap::new();
        let mut cases = Vec::new();
        for (i, line) in raw.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let row: JsonlCaseLine = serde_json::from_str(trimmed)
                .map_err(|e| format!("Invalid JSONL at line {}: {e}", i + 1))?;
            let repo_id = if !row.repo.is_empty() {
                row.repo.clone()
            } else if let Some(ref p) = row.repo_path {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("repo")
                    .to_string()
            } else {
                return Err(format!(
                    "JSONL line {} requires either 'repo' or 'repo_path'",
                    i + 1
                ));
            };
            repos_map.entry(repo_id.clone()).or_insert_with(|| RepoSpec {
                id: repo_id.clone(),
                path: row.repo_path.clone(),
                ..Default::default()
            });
            cases.push(BenchmarkCase {
                id: row.id,
                repo: repo_id,
                kind: row.kind,
                category: row.category,
                query: row.query,
                budget: row.budget,
                expected_files: row.expected_files,
                expected_symbols: row.expected_symbols,
                expected_memories: row.expected_memories,
                negative: row.negative,
            });
        }
        return Ok(BenchmarkSuite {
            schema_version: SCHEMA_VERSION,
            name: path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("jsonl-suite")
                .to_string(),
            repos: repos_map.into_values().collect(),
            cases,
        });
    }
    serde_json::from_str(&raw).map_err(|e| format!("Invalid suite JSON: {e}"))
}

fn synthetic_fallback_suite() -> BenchmarkSuite {
    let py_files = vec![
        SyntheticFile {
            path: "src/inventory_sync.py".into(),
            content: "def sync_warehouse_stock(items):\n    return len(items)\n\ndef calculate_reorder_point(rate, lead_days):\n    return rate * lead_days\n".into(),
        },
        SyntheticFile {
            path: "src/auth_tokens.py".into(),
            content: "def refresh_session_token(token):\n    return token + '_next'\n\ndef revoke_expired_sessions(sessions):\n    return [s for s in sessions if s]\n".into(),
        },
        SyntheticFile {
            path: "tests/test_inventory_sync.py".into(),
            content: "from src.inventory_sync import sync_warehouse_stock\n\ndef test_sync_warehouse_stock():\n    assert sync_warehouse_stock([1, 2]) == 2\n".into(),
        },
    ];
    let ts_files = vec![
        SyntheticFile {
            path: "src/chartRenderer.ts".into(),
            content: "export function renderLatencyHistogram(values: number[]) {\n  return values.length;\n}\n".into(),
        },
        SyntheticFile {
            path: "src/cacheStore.ts".into(),
            content: "export function invalidateQueryCache(key: string) {\n  return key.length > 0;\n}\n".into(),
        },
    ];
    let rs_files = vec![
        SyntheticFile {
            path: "src/metrics.rs".into(),
            content: "pub fn compute_percentile_rank(values: &[u64]) -> u64 {\n    values.first().copied().unwrap_or(0)\n}\n".into(),
        },
    ];
    let repos = vec![
        RepoSpec {
            id: "synthetic-python".into(),
            path: None,
            files: py_files,
            memories: vec![
                SeedMemory {
                    content: "Warehouse stock sync must run inside a single transaction to prevent lost updates.".into(),
                    kind: "arch".into(),
                    tags: "inventory".into(),
                },
                SeedMemory {
                    content: "Session token refresh failed on clock skew exceeding 30 seconds.".into(),
                    kind: "bug".into(),
                    tags: "auth".into(),
                },
            ],
            aliases: BTreeMap::new(),
        },
        RepoSpec {
            id: "synthetic-ts".into(),
            path: None,
            files: ts_files,
            memories: vec![SeedMemory {
                content: "Query cache invalidation keys include the active project identifier.".into(),
                kind: "decision".into(),
                tags: "cache".into(),
            }],
            aliases: BTreeMap::new(),
        },
        RepoSpec {
            id: "synthetic-rust".into(),
            path: None,
            files: rs_files,
            memories: Vec::new(),
            aliases: BTreeMap::new(),
        },
    ];
    let cases = vec![
        BenchmarkCase {
            id: "py-context".into(),
            repo: "synthetic-python".into(),
            kind: CaseKind::Context,
            category: "context_init".into(),
            query: String::new(),
            budget: None,
            expected_files: vec![],
            expected_symbols: vec![],
            expected_memories: vec![],
            negative: false,
        },
        BenchmarkCase {
            id: "py-sync".into(),
            repo: "synthetic-python".into(),
            kind: CaseKind::Task,
            category: "code_conceptual".into(),
            query: "sync warehouse stock".into(),
            budget: None,
            expected_files: vec!["src/inventory_sync.py".into()],
            expected_symbols: vec!["sync_warehouse_stock".into()],
            expected_memories: vec![],
            negative: false,
        },
        BenchmarkCase {
            id: "py-reorder".into(),
            repo: "synthetic-python".into(),
            kind: CaseKind::Task,
            category: "code_exact".into(),
            query: "calculate_reorder_point".into(),
            budget: None,
            expected_files: vec!["src/inventory_sync.py".into()],
            expected_symbols: vec!["calculate_reorder_point".into()],
            expected_memories: vec![],
            negative: false,
        },
        BenchmarkCase {
            id: "py-auth".into(),
            repo: "synthetic-python".into(),
            kind: CaseKind::Task,
            category: "code_conceptual".into(),
            query: "refresh session token".into(),
            budget: None,
            expected_files: vec!["src/auth_tokens.py".into()],
            expected_symbols: vec!["refresh_session_token".into()],
            expected_memories: vec![],
            negative: false,
        },
        BenchmarkCase {
            id: "py-mem-tx".into(),
            repo: "synthetic-python".into(),
            kind: CaseKind::Search,
            category: "memory_search".into(),
            query: "warehouse transaction lost updates".into(),
            budget: None,
            expected_files: vec![],
            expected_symbols: vec![],
            expected_memories: vec!["single transaction".into()],
            negative: false,
        },
        BenchmarkCase {
            id: "ts-cache".into(),
            repo: "synthetic-ts".into(),
            kind: CaseKind::Task,
            category: "code_conceptual".into(),
            query: "invalidate query cache".into(),
            budget: None,
            expected_files: vec!["src/cacheStore.ts".into()],
            expected_symbols: vec!["invalidateQueryCache".into()],
            expected_memories: vec![],
            negative: false,
        },
        BenchmarkCase {
            id: "rs-pct".into(),
            repo: "synthetic-rust".into(),
            kind: CaseKind::Task,
            category: "code_conceptual".into(),
            query: "compute percentile rank".into(),
            budget: None,
            expected_files: vec!["src/metrics.rs".into()],
            expected_symbols: vec!["compute_percentile_rank".into()],
            expected_memories: vec![],
            negative: false,
        },
        BenchmarkCase {
            id: "py-negative".into(),
            repo: "synthetic-python".into(),
            kind: CaseKind::Search,
            category: "negative".into(),
            query: "zzqqxx nonexisting quantum flux capacitor".into(),
            budget: None,
            expected_files: vec![],
            expected_symbols: vec![],
            expected_memories: vec![],
            negative: true,
        },
    ];
    BenchmarkSuite {
        schema_version: SCHEMA_VERSION,
        name: "synthetic-multilang".into(),
        repos,
        cases,
    }
}

fn is_test_path(path: &str) -> bool {
    aimem_core::graph::is_test_path(path)
}

fn is_trivial_subject(subject: &str) -> bool {
    let words: Vec<&str> = subject.split_whitespace().collect();
    if words.len() < 3 || words.len() > 18 {
        return true;
    }
    let lower = subject.to_ascii_lowercase();
    matches!(lower.as_str(), "initial commit" | "update readme")
        || lower.starts_with("merge ")
        || lower.starts_with("bump version")
}

fn symbol_query_words(sym: &str, file: &str) -> String {
    let mut parts = split_camel_and_snake(sym);
    if parts.len() < 2 {
        let stem = Path::new(file)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        for w in split_camel_and_snake(stem) {
            if !parts.contains(&w) {
                parts.push(w);
            }
        }
    }
    parts.into_iter().take(6).collect::<Vec<_>>().join(" ")
}

fn is_indexable_source_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [
        ".rs", ".py", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".vue", ".svelte", ".go",
        ".c", ".cc", ".cpp", ".h", ".hpp", ".java", ".kt", ".cs", ".rb", ".php",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn git_history_cases(repo_root: &Path, repo_id: &str, max_count: usize) -> Vec<BenchmarkCase> {
    if max_count == 0 {
        return Vec::new();
    }
    let mut cmd = Command::new("git");
    aimem_core::project::no_window(&mut cmd);
    let Ok(out) = cmd
        .current_dir(repo_root)
        .args([
            "log",
            "-n",
            "150",
            "--no-merges",
            "--name-only",
            "--pretty=format:__AIMEM_COMMIT__%n%s",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut cases = Vec::new();
    let mut seen_subjects = BTreeSet::new();
    for block in text.split("__AIMEM_COMMIT__") {
        if cases.len() >= max_count {
            break;
        }
        let mut lines = block.lines().map(str::trim).filter(|l| !l.is_empty());
        let Some(subject) = lines.next() else {
            continue;
        };
        let clean_subj = subject
            .split_once(':')
            .map(|(_, rest)| rest.trim())
            .unwrap_or(subject);
        if is_trivial_subject(clean_subj) || !seen_subjects.insert(clean_subj.to_ascii_lowercase()) {
            continue;
        }
        let src_lines: Vec<String> = lines
            .filter(|f| is_indexable_source_file(f))
            .map(|f| f.replace('\\', "/"))
            .collect();
        let total_src = src_lines.len();
        let files: Vec<String> = src_lines
            .into_iter()
            .filter(|f| repo_root.join(f).is_file())
            .collect();
        if files.is_empty() || files.len() > 5 || files.len() * 2 < total_src {
            continue;
        }
        cases.push(BenchmarkCase {
            id: format!("{repo_id}-git-{}", cases.len() + 1),
            repo: repo_id.to_string(),
            kind: CaseKind::Task,
            category: "git_history".into(),
            query: clean_subj.to_string(),
            budget: None,
            expected_files: files,
            expected_symbols: Vec::new(),
            expected_memories: Vec::new(),
            negative: false,
        });
    }
    cases
}

type GraphCaseSample = (Vec<BenchmarkCase>, Vec<SeedMemory>, Vec<BenchmarkCase>);

fn sample_graph_cases(
    repo_root: &Path,
    repo_id: &str,
    code_quota: usize,
    test_quota: usize,
    mem_quota: usize,
) -> Result<GraphCaseSample, String> {
    let tmp = TempDirGuard::new("aimem-bench-gen")?;
    let prev_data = std::env::var_os("AIMEM_DATA_DIR");
    // Indexing inside a single-threaded generator run uses an isolated temp directory.
    std::env::set_var("AIMEM_DATA_DIR", tmp.path());
    let detected = detect_project(Some(repo_root));
    let idx_res = graph::index(&detected.root_path, &detected.id, false);
    let data_res = idx_res.and_then(|_| graph::sample_benchmark_data(&detected.id, tmp.path()));
    match prev_data {
        Some(v) => std::env::set_var("AIMEM_DATA_DIR", v),
        None => std::env::remove_var("AIMEM_DATA_DIR"),
    }
    let (raw_nodes, raw_edges) =
        data_res.map_err(|e| format!("Failed to index {}: {e}", repo_root.display()))?;
    let all_nodes: Vec<(String, String)> = raw_nodes
        .into_iter()
        .filter(|(name, path)| !is_test_path(path) && !name.eq_ignore_ascii_case("default"))
        .collect();

    // Sample evenly across distinct files first, then remaining symbols.
    let mut by_file: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, path) in &all_nodes {
        by_file.entry(path.clone()).or_default().push(name.clone());
    }
    let mut ordered_nodes: Vec<(String, String)> = Vec::new();
    let mut round = 0usize;
    loop {
        let mut added = false;
        for (path, syms) in &by_file {
            if let Some(sym) = syms.get(round) {
                ordered_nodes.push((sym.clone(), path.clone()));
                added = true;
            }
        }
        if !added || ordered_nodes.len() >= (code_quota + mem_quota + 20) * 2 {
            break;
        }
        round += 1;
    }

    let mut code_cases = Vec::new();
    let mut seen_queries = BTreeSet::new();
    for (sym, path) in &ordered_nodes {
        if code_cases.len() >= code_quota {
            break;
        }
        let is_exact = code_cases.len() % 3 == 0;
        let query = if is_exact {
            sym.clone()
        } else {
            symbol_query_words(sym, path)
        };
        if query.trim().is_empty() || !seen_queries.insert(query.to_ascii_lowercase()) {
            continue;
        }
        code_cases.push(BenchmarkCase {
            id: format!("{repo_id}-code-{}", code_cases.len() + 1),
            repo: repo_id.to_string(),
            kind: CaseKind::Task,
            category: if is_exact {
                "code_exact".into()
            } else {
                "code_conceptual".into()
            },
            query,
            budget: None,
            expected_files: vec![path.clone()],
            expected_symbols: vec![sym.clone()],
            expected_memories: Vec::new(),
            negative: false,
        });
    }

    let mut test_cases = Vec::new();
    if test_quota > 0 {
        let candidates: Vec<(String, String, String)> = raw_edges
            .into_iter()
            .filter(|(_, prod, test)| !is_test_path(prod) && is_test_path(test))
            .collect();
        for (sym, prod, test) in candidates {
            if test_cases.len() >= test_quota {
                break;
            }
            let query = symbol_query_words(&sym, &prod);
            if query.is_empty() || !seen_queries.insert(query.to_ascii_lowercase()) {
                continue;
            }
            test_cases.push(BenchmarkCase {
                id: format!("{repo_id}-test-{}", test_cases.len() + 1),
                repo: repo_id.to_string(),
                kind: CaseKind::Task,
                category: "test_link".into(),
                query,
                budget: None,
                expected_files: vec![prod, test],
                expected_symbols: vec![sym],
                expected_memories: Vec::new(),
                negative: false,
            });
        }
    }

    let mut seed_memories = Vec::new();
    let mut mem_cases = Vec::new();
    for (sym, path) in ordered_nodes.iter().rev() {
        if mem_cases.len() >= mem_quota {
            break;
        }
        let tag_key = format!("bench-ref-{}", mem_cases.len() + 1);
        let words = symbol_query_words(sym, path);
        if words.trim().is_empty() {
            continue;
        }
        seed_memories.push(SeedMemory {
            content: format!("Component {sym} defined in {path} handles {words} ({tag_key})."),
            kind: "arch".into(),
            tags: "benchmark".into(),
        });
        mem_cases.push(BenchmarkCase {
            id: format!("{repo_id}-mem-{}", mem_cases.len() + 1),
            repo: repo_id.to_string(),
            kind: CaseKind::Search,
            category: "memory_search".into(),
            query: format!("{words} {sym}"),
            budget: None,
            expected_files: Vec::new(),
            expected_symbols: Vec::new(),
            expected_memories: vec![tag_key],
            negative: false,
        });
    }

    code_cases.extend(test_cases);
    Ok((code_cases, seed_memories, mem_cases))
}

fn generate_suite(repo_paths: &[PathBuf], target_count: usize) -> Result<BenchmarkSuite, String> {
    let total = target_count.max(1);
    let mut repos = Vec::new();
    let mut cases = Vec::new();
    let per_repo = total / repo_paths.len().max(1);
    let remainder = total % repo_paths.len().max(1);

    for (idx, raw_path) in repo_paths.iter().enumerate() {
        let abs = raw_path
            .canonicalize()
            .map_err(|e| format!("Invalid repo path {}: {e}", raw_path.display()))?;
        let base_name = abs
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("repo")
            .to_string();
        let repo_id = if repo_paths.len() > 1 {
            format!("{base_name}-{}", idx + 1)
        } else {
            base_name
        };
        let quota = (per_repo + usize::from(idx < remainder)).max(2);
        let neg_quota = ((quota as f64 * 0.05).round() as usize).max(1);
        let remaining = quota.saturating_sub(1 + neg_quota);
        let git_target = (remaining * 35) / 100;
        let test_target = (remaining * 10) / 100;
        let mem_target = (remaining * 15) / 100;

        let git_cases = git_history_cases(&abs, &repo_id, git_target);
        let git_shortfall = git_target.saturating_sub(git_cases.len());
        let code_target = remaining
            .saturating_sub(git_cases.len() + test_target + mem_target)
            + git_shortfall.min(remaining);

        let (graph_cases, seed_memories, mem_cases) =
            sample_graph_cases(&abs, &repo_id, code_target, test_target, mem_target)?;

        repos.push(RepoSpec {
            id: repo_id.clone(),
            path: Some(abs),
            files: Vec::new(),
            memories: seed_memories,
            aliases: BTreeMap::new(),
        });

        cases.push(BenchmarkCase {
            id: format!("{repo_id}-context"),
            repo: repo_id.clone(),
            kind: CaseKind::Context,
            category: "context_init".into(),
            query: String::new(),
            budget: None,
            expected_files: Vec::new(),
            expected_symbols: Vec::new(),
            expected_memories: Vec::new(),
            negative: false,
        });
        cases.extend(git_cases);
        cases.extend(graph_cases);
        cases.extend(mem_cases);
        for n in 0..neg_quota {
            cases.push(BenchmarkCase {
                id: format!("{repo_id}-neg-{}", n + 1),
                repo: repo_id.clone(),
                kind: CaseKind::Search,
                category: "negative".into(),
                query: format!("zzqqxx_nonexistent_token_{idx}_{n}_flux"),
                budget: None,
                expected_files: Vec::new(),
                expected_symbols: Vec::new(),
                expected_memories: Vec::new(),
                negative: true,
            });
        }
    }

    Ok(BenchmarkSuite {
        schema_version: SCHEMA_VERSION,
        name: format!("auto-{}repos-{}cases", repos.len(), cases.len()),
        repos,
        cases,
    })
}

fn prepare_repo_dir(spec: &RepoSpec, workspace: &Path) -> Result<PathBuf, String> {
    if let Some(ref existing) = spec.path {
        return existing
            .canonicalize()
            .map_err(|e| format!("Invalid repo {}: {e}", existing.display()));
    }
    let dir = workspace.join(&spec.id);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for file in &spec.files {
        let dest = dir.join(&file.path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(&dest, &file.content).map_err(|e| e.to_string())?;
    }
    let mut init_cmd = Command::new("git");
    aimem_core::project::no_window(&mut init_cmd);
    let init = init_cmd
        .current_dir(&dir)
        .args(["init", "-q", "-b", "main"])
        .output()
        .map_err(|e| e.to_string())?;
    if !init.status.success() {
        return Err(format!("git init failed for synthetic repo {}", spec.id));
    }
    let mut add_cmd = Command::new("git");
    aimem_core::project::no_window(&mut add_cmd);
    let _ = add_cmd
        .current_dir(&dir)
        .args([
            "-c",
            "user.name=bench",
            "-c",
            "user.email=bench@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "add",
            ".",
        ])
        .output();
    let mut commit_cmd = Command::new("git");
    aimem_core::project::no_window(&mut commit_cmd);
    let _ = commit_cmd
        .current_dir(&dir)
        .args([
            "-c",
            "user.name=bench",
            "-c",
            "user.email=bench@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "synthetic fixture",
        ])
        .output();
    Ok(dir)
}

fn run_bin(
    bin: &Path,
    data_dir: &Path,
    model_override: Option<&str>,
    cwd: &Path,
    args: &[String],
) -> Result<(String, u64), String> {
    let mut cmd = Command::new(bin);
    aimem_core::project::no_window(&mut cmd);
    cmd.current_dir(cwd)
        .env("AIMEM_DATA_DIR", data_dir)
        .env("AIMEM_NO_TELEMETRY", "1")
        .env_remove("AIMEM_INBOX_DIR")
        .args(args);
    if let Some(m) = model_override {
        cmd.env("AIMEM_MODEL_DIR", m);
    }
    let start = Instant::now();
    let out = cmd.output().map_err(|e| format!("Failed to spawn aimem: {e}"))?;
    let elapsed_ms = start.elapsed().as_millis() as u64;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "Command {:?} failed (exit {:?}): {}",
            args,
            out.status.code(),
            stderr.trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    Ok((stdout, elapsed_ms))
}

fn latency_stats(values: &mut [u64]) -> LatencyStats {
    if values.is_empty() {
        return LatencyStats::default();
    }
    values.sort_unstable();
    let sum: u64 = values.iter().sum();
    LatencyStats {
        count: values.len(),
        avg_ms: sum as f64 / values.len() as f64,
        p50_ms: percentile_u64(values, 0.50),
        p95_ms: percentile_u64(values, 0.95),
    }
}

struct DaemonGuard {
    bin: PathBuf,
    data_dirs: Vec<PathBuf>,
    model_override: Option<String>,
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        for data in &self.data_dirs {
            let mut cmd = Command::new(&self.bin);
            aimem_core::project::no_window(&mut cmd);
            cmd.env("AIMEM_DATA_DIR", data)
                .env("AIMEM_NO_TELEMETRY", "1")
                .env_remove("AIMEM_INBOX_DIR")
                .args(["daemon", "stop"]);
            if let Some(ref m) = self.model_override {
                cmd.env("AIMEM_MODEL_DIR", m);
            }
            let _ = cmd.output();
        }
    }
}

fn execute_suite(
    suite: &BenchmarkSuite,
    bin: &Path,
    runs: usize,
    warmup: usize,
    model_override: Option<&str>,
    use_daemon: bool,
) -> Result<BenchmarkReport, String> {
    let runs = runs.max(1);
    let sandbox = TempDirGuard::new("aimem-bench-run")?;
    let mut daemon_guard = DaemonGuard {
        bin: bin.to_path_buf(),
        data_dirs: Vec::new(),
        model_override: model_override.map(str::to_string),
    };
    let mut repo_roots: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut repo_data_dirs: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut repo_reports: BTreeMap<String, RepoReport> = BTreeMap::new();

    for spec in &suite.repos {
        let root = prepare_repo_dir(spec, &sandbox.path().join("repos"))?;
        let data = sandbox.path().join("data").join(&spec.id);
        fs::create_dir_all(&data).map_err(|e| e.to_string())?;

        for (k, v) in &spec.aliases {
            let args = vec!["alias".into(), "--set".into(), format!("{k}={v}")];
            let _ = run_bin(bin, &data, model_override, &root, &args)?;
        }
        for mem in &spec.memories {
            let mut args = vec![
                "add".into(),
                mem.content.clone(),
                "--kind".into(),
                mem.kind.clone(),
                "--cwd".into(),
                root.to_string_lossy().into_owned(),
            ];
            if !mem.tags.is_empty() {
                args.push("--tags".into());
                args.push(mem.tags.clone());
            }
            let _ = run_bin(bin, &data, model_override, &root, &args)?;
        }

        let (idx_out, index_latency_ms) = run_bin(
            bin,
            &data,
            model_override,
            &root,
            &[
                "code".into(),
                "--cwd".into(),
                root.to_string_lossy().into_owned(),
                "index".into(),
            ],
        )?;
        let (mut files, mut symbols, mut calls) = (0usize, 0usize, 0usize);
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&idx_out) {
            files = val["stats"]["files"].as_u64().unwrap_or(0) as usize;
            symbols = val["stats"]["symbols"].as_u64().unwrap_or(0) as usize;
            calls = val["stats"]["calls"].as_u64().unwrap_or(0) as usize;
        }
        if use_daemon {
            let _ = run_bin(
                bin,
                &data,
                model_override,
                &root,
                &["daemon".into(), "start".into()],
            )?;
            daemon_guard.data_dirs.push(data.clone());
            // Wait briefly for tokenizer/model warmup before measuring queries.
            let deadline = Instant::now() + std::time::Duration::from_secs(10);
            while Instant::now() < deadline {
                if let Ok((st, _)) = run_bin(
                    bin,
                    &data,
                    model_override,
                    &root,
                    &["daemon".into(), "status".into(), "--json".into()],
                ) {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&st) {
                        let tok_ok = val["tokenizer_ready"].as_bool().unwrap_or(false);
                        let model_ok = val["model_ready"].as_bool().unwrap_or(false)
                            || model_override == Some("off");
                        if tok_ok && model_ok {
                            break;
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
        }
        repo_roots.insert(spec.id.clone(), root);
        repo_data_dirs.insert(spec.id.clone(), data);
        repo_reports.insert(
            spec.id.clone(),
            RepoReport {
                id: spec.id.clone(),
                files,
                symbols,
                calls,
                index_latency_ms,
                queries: 0,
            },
        );
    }

    // Warmup per repo before measuring.
    for spec in &suite.repos {
        let root = &repo_roots[&spec.id];
        let data = &repo_data_dirs[&spec.id];
        let sample_case = suite.cases.iter().find(|c| c.repo == spec.id);
        for _ in 0..warmup {
            if let Some(c) = sample_case {
                let args = build_case_args(c, root);
                let _ = run_bin(bin, data, model_override, root, &args);
            }
        }
    }

    let mut results = Vec::with_capacity(suite.cases.len());
    for case in &suite.cases {
        let Some(root) = repo_roots.get(&case.repo) else {
            return Err(format!("Case {} references unknown repo {}", case.id, case.repo));
        };
        let data = &repo_data_dirs[&case.repo];
        if let Some(rep) = repo_reports.get_mut(&case.repo) {
            rep.queries += 1;
        }
        let args = build_case_args(case, root);
        let mut iter_latencies = Vec::with_capacity(runs);
        let mut last_stdout = String::new();
        let mut last_err = None;
        for _ in 0..runs {
            match run_bin(bin, data, model_override, root, &args) {
                Ok((out, ms)) => {
                    iter_latencies.push(ms);
                    last_stdout = out;
                }
                Err(e) => {
                    last_err = Some(e);
                    break;
                }
            }
        }
        if let Some(err) = last_err {
            results.push(CaseResult {
                id: case.id.clone(),
                repo: case.repo.clone(),
                kind: case.kind,
                category: case.category.clone(),
                query: case.query.clone(),
                negative: case.negative,
                ok: false,
                error: Some(err),
                tokens: 0,
                latency_ms: 0,
                returned_count: 0,
                hit_at_1: None,
                hit_at_3: None,
                hit_at_5: None,
                recall_at_5: None,
                mrr: None,
                ndcg_at_5: None,
                false_positive: None,
            });
            continue;
        }
        iter_latencies.sort_unstable();
        let latency_ms = percentile_u64(&iter_latencies, 0.50);

        let (tok, returned_items) = match case.kind {
            CaseKind::Task => parse_task_output(&last_stdout),
            CaseKind::Search => parse_search_output(&last_stdout),
            CaseKind::Context => (tokens::count(&last_stdout), Vec::new()),
        };

        let has_targets = !case.expected_files.is_empty()
            || !case.expected_symbols.is_empty()
            || !case.expected_memories.is_empty();

        let (hit1, hit3, hit5, recall5, mrr, ndcg5, fp) = if case.negative {
            (
                None,
                None,
                None,
                None,
                None,
                None,
                Some(!returned_items.is_empty()),
            )
        } else if has_targets {
            let scores = evaluate_ranking(
                &returned_items,
                &case.expected_files,
                &case.expected_symbols,
                &case.expected_memories,
            );
            (
                Some(scores.hit_at_1),
                Some(scores.hit_at_3),
                Some(scores.hit_at_5),
                Some(scores.recall_at_5),
                Some(scores.mrr),
                Some(scores.ndcg_at_5),
                None,
            )
        } else {
            (None, None, None, None, None, None, None)
        };

        results.push(CaseResult {
            id: case.id.clone(),
            repo: case.repo.clone(),
            kind: case.kind,
            category: case.category.clone(),
            query: case.query.clone(),
            negative: case.negative,
            ok: true,
            error: None,
            tokens: tok,
            latency_ms,
            returned_count: returned_items.len(),
            hit_at_1: hit1,
            hit_at_3: hit3,
            hit_at_5: hit5,
            recall_at_5: recall5,
            mrr,
            ndcg_at_5: ndcg5,
            false_positive: fp,
        });
    }

    let summary = summarize(&results, repo_reports.into_values().collect());
    let model_mode = match model_override {
        Some("off") | Some("") => "off".to_string(),
        Some(p) if Path::new(p).join("model.safetensors").is_file() => "semantic".to_string(),
        Some(_) => "lexical".to_string(),
        None => semantic::model_mode().to_string(),
    };

    Ok(BenchmarkReport {
        schema_version: SCHEMA_VERSION,
        timestamp: Utc::now().to_rfc3339(),
        suite_name: suite.name.clone(),
        aimem_version: env!("CARGO_PKG_VERSION").to_string(),
        binary: bin.display().to_string(),
        os: std::env::consts::OS.to_string(),
        model_mode,
        runs,
        warmup,
        summary,
        cases: results,
    })
}

fn build_case_args(case: &BenchmarkCase, root: &Path) -> Vec<String> {
    let cwd = root.to_string_lossy().into_owned();
    match case.kind {
        CaseKind::Task => {
            let mut args = vec![
                "task".into(),
                case.query.clone(),
                "--cwd".into(),
                cwd,
                "--json".into(),
            ];
            if let Some(b) = case.budget {
                args.push("--budget".into());
                args.push(b.to_string());
            }
            args
        }
        CaseKind::Search => vec![
            "search".into(),
            case.query.clone(),
            "--cwd".into(),
            cwd,
            "--project-only".into(),
            "--json".into(),
        ],
        CaseKind::Context => {
            let mut args = vec!["context".into(), "--cwd".into(), cwd];
            if !case.query.is_empty() {
                args.push("--query".into());
                args.push(case.query.clone());
            }
            if let Some(b) = case.budget {
                args.push("--budget".into());
                args.push(b.to_string());
            }
            args
        }
    }
}

fn parse_task_output(stdout: &str) -> (usize, Vec<ReturnedItem>) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(stdout) else {
        return (tokens::count(stdout), Vec::new());
    };
    let tok = val["tokens"]
        .as_u64()
        .map(|n| n as usize)
        .unwrap_or_else(|| tokens::count(val["rendered"].as_str().unwrap_or(stdout)));
    let mut items = Vec::new();
    if let Some(arr) = val["code"].as_array() {
        for entry in arr {
            if let Some(s) = entry.as_str() {
                let (file, symbol) = parse_def_line(s);
                if file.is_some() || symbol.is_some() {
                    items.push(ReturnedItem {
                        file,
                        symbol,
                        memory: None,
                    });
                }
            }
        }
    }
    if let Some(arr) = val["tests"].as_array() {
        for entry in arr {
            if let Some(s) = entry.as_str() {
                items.push(ReturnedItem {
                    file: Some(s.to_string()),
                    symbol: None,
                    memory: None,
                });
            }
        }
    }
    if let Some(arr) = val["paths"].as_array() {
        for entry in arr {
            if let Some(s) = entry.as_str() {
                if !items.iter().any(|it| it.file.as_deref() == Some(s)) {
                    items.push(ReturnedItem {
                        file: Some(s.to_string()),
                        symbol: None,
                        memory: None,
                    });
                }
            }
        }
    }
    for key in ["memories", "bugs"] {
        if let Some(arr) = val[key].as_array() {
            for entry in arr {
                if let Some(s) = entry.as_str() {
                    items.push(ReturnedItem {
                        file: None,
                        symbol: None,
                        memory: Some(s.to_string()),
                    });
                }
            }
        }
    }
    (tok, items)
}

fn parse_search_output(stdout: &str) -> (usize, Vec<ReturnedItem>) {
    let tok = tokens::count(stdout);
    let Ok(val) = serde_json::from_str::<serde_json::Value>(stdout) else {
        return (tok, Vec::new());
    };
    let mut items = Vec::new();
    if let Some(arr) = val["items"].as_array() {
        for entry in arr {
            if let Some(content) = entry["content"].as_str() {
                items.push(ReturnedItem {
                    file: None,
                    symbol: None,
                    memory: Some(content.to_string()),
                });
            }
        }
    }
    (tok, items)
}

fn summarize(results: &[CaseResult], by_repo: Vec<RepoReport>) -> SummaryMetrics {
    let mut ret_n = 0usize;
    let (mut h1, mut h3, mut h5, mut rec5, mut mrr_sum, mut ndcg_sum) =
        (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let mut xl_n = 0usize;
    let (mut xl_h1, mut xl_h3, mut xl_mrr) = (0.0, 0.0, 0.0);
    let mut neg_n = 0usize;
    let mut fp_n = 0usize;
    let mut ctx_tokens = Vec::new();
    let mut task_tokens = Vec::new();
    let mut ctx_lat = Vec::new();
    let mut search_lat = Vec::new();
    let mut task_lat = Vec::new();
    let mut cat_map: BTreeMap<String, Vec<&CaseResult>> = BTreeMap::new();

    for r in results {
        if !r.ok {
            continue;
        }
        cat_map.entry(r.category.clone()).or_default().push(r);
        match r.kind {
            CaseKind::Context => {
                ctx_lat.push(r.latency_ms);
                ctx_tokens.push(r.tokens);
            }
            CaseKind::Search => search_lat.push(r.latency_ms),
            CaseKind::Task => {
                task_lat.push(r.latency_ms);
                task_tokens.push(r.tokens);
            }
        }
        if let Some(fp) = r.false_positive {
            neg_n += 1;
            if fp {
                fp_n += 1;
            }
        }
        if let Some(v) = r.hit_at_1 {
            ret_n += 1;
            h1 += v;
            h3 += r.hit_at_3.unwrap_or(0.0);
            h5 += r.hit_at_5.unwrap_or(0.0);
            rec5 += r.recall_at_5.unwrap_or(0.0);
            mrr_sum += r.mrr.unwrap_or(0.0);
            ndcg_sum += r.ndcg_at_5.unwrap_or(0.0);
            if r.category.eq_ignore_ascii_case("cross_lingual") {
                xl_n += 1;
                xl_h1 += v;
                xl_h3 += r.hit_at_3.unwrap_or(0.0);
                xl_mrr += r.mrr.unwrap_or(0.0);
            }
        }
    }

    let avg_usize = |xs: &[usize]| -> Option<f64> {
        (!xs.is_empty()).then(|| xs.iter().sum::<usize>() as f64 / xs.len() as f64)
    };
    let div = |sum: f64, n: usize| if n > 0 { sum / n as f64 } else { 0.0 };
    let index_latency_ms_avg = if by_repo.is_empty() {
        0.0
    } else {
        by_repo.iter().map(|r| r.index_latency_ms).sum::<u64>() as f64 / by_repo.len() as f64
    };

    let by_category = cat_map
        .into_iter()
        .map(|(cat, rows)| {
            let mut lats: Vec<u64> = rows.iter().map(|r| r.latency_ms).collect();
            lats.sort_unstable();
            let scored: Vec<&&CaseResult> = rows.iter().filter(|r| r.hit_at_1.is_some()).collect();
            let sn = scored.len();
            let m = CategoryMetrics {
                count: rows.len(),
                hit_at_1: div(scored.iter().map(|r| r.hit_at_1.unwrap_or(0.0)).sum(), sn),
                hit_at_3: div(scored.iter().map(|r| r.hit_at_3.unwrap_or(0.0)).sum(), sn),
                hit_at_5: div(scored.iter().map(|r| r.hit_at_5.unwrap_or(0.0)).sum(), sn),
                recall_at_5: div(
                    scored.iter().map(|r| r.recall_at_5.unwrap_or(0.0)).sum(),
                    sn,
                ),
                mrr: div(scored.iter().map(|r| r.mrr.unwrap_or(0.0)).sum(), sn),
                ndcg_at_5: div(scored.iter().map(|r| r.ndcg_at_5.unwrap_or(0.0)).sum(), sn),
                avg_tokens: div(rows.iter().map(|r| r.tokens as f64).sum(), rows.len()),
                p50_ms: percentile_u64(&lats, 0.50),
            };
            (cat, m)
        })
        .collect();

    SummaryMetrics {
        total_cases: results.len(),
        retrieval_cases: ret_n,
        hit_at_1: div(h1, ret_n),
        hit_at_3: div(h3, ret_n),
        hit_at_5: div(h5, ret_n),
        recall_at_5: div(rec5, ret_n),
        mrr: div(mrr_sum, ret_n),
        ndcg_at_5: div(ndcg_sum, ret_n),
        cross_lingual_cases: xl_n,
        cross_lingual_hit_at_1: (xl_n > 0).then(|| xl_h1 / xl_n as f64),
        cross_lingual_hit_at_3: (xl_n > 0).then(|| xl_h3 / xl_n as f64),
        cross_lingual_mrr: (xl_n > 0).then(|| xl_mrr / xl_n as f64),
        negative_cases: neg_n,
        false_positive_rate: (neg_n > 0).then(|| fp_n as f64 / neg_n as f64),
        initial_context_tokens_avg: avg_usize(&ctx_tokens),
        task_tokens_avg: avg_usize(&task_tokens),
        index_latency_ms_avg,
        context_latency_ms: latency_stats(&mut ctx_lat),
        search_latency_ms: latency_stats(&mut search_lat),
        task_latency_ms: latency_stats(&mut task_lat),
        by_category,
        by_repo,
    }
}

pub fn compare_reports(baseline: &BenchmarkReport, candidate: &BenchmarkReport) -> CompareReport {
    let b = &baseline.summary;
    let c = &candidate.summary;
    let mut deltas = Vec::new();
    let mut push = |metric: &str, bv: f64, cv: f64, regression: bool| {
        deltas.push(MetricDelta {
            metric: metric.to_string(),
            baseline: bv,
            candidate: cv,
            delta: cv - bv,
            regression,
        });
    };

    push("hit@1", b.hit_at_1, c.hit_at_1, c.hit_at_1 + 0.01 < b.hit_at_1);
    push("hit@3", b.hit_at_3, c.hit_at_3, c.hit_at_3 + 0.01 < b.hit_at_3);
    push("hit@5", b.hit_at_5, c.hit_at_5, c.hit_at_5 + 0.01 < b.hit_at_5);
    push("recall@5", b.recall_at_5, c.recall_at_5, c.recall_at_5 + 0.01 < b.recall_at_5);
    push("mrr", b.mrr, c.mrr, c.mrr + 0.01 < b.mrr);
    push("ndcg@5", b.ndcg_at_5, c.ndcg_at_5, c.ndcg_at_5 + 0.01 < b.ndcg_at_5);

    if let (Some(bfp), Some(cfp)) = (b.false_positive_rate, c.false_positive_rate) {
        push("false_positive_rate", bfp, cfp, cfp > bfp + 0.02);
    }
    if let (Some(bt), Some(ct)) = (b.initial_context_tokens_avg, c.initial_context_tokens_avg) {
        push(
            "initial_context_tokens",
            bt,
            ct,
            bt > 0.0 && ct > bt * 1.05,
        );
    }
    if let (Some(bt), Some(ct)) = (b.task_tokens_avg, c.task_tokens_avg) {
        push("task_tokens", bt, ct, bt > 0.0 && ct > bt * 1.05);
    }
    let bp = b.task_latency_ms.p50_ms as f64;
    let cp = c.task_latency_ms.p50_ms as f64;
    push(
        "task_p50_ms",
        bp,
        cp,
        bp > 0.0 && cp > bp * 1.15 && (cp - bp) > 15.0,
    );

    let has_regression = deltas.iter().any(|d| d.regression);
    CompareReport {
        baseline: format!("{} ({})", baseline.aimem_version, baseline.timestamp),
        candidate: format!("{} ({})", candidate.aimem_version, candidate.timestamp),
        has_regression,
        deltas,
    }
}

fn print_report(report: &BenchmarkReport) {
    let s = &report.summary;
    println!(
        "AI Memory Benchmark: {} | model={} | cases={} (retrieval={}, neg={})",
        report.suite_name, report.model_mode, s.total_cases, s.retrieval_cases, s.negative_cases
    );
    println!(
        "Accuracy: Hit@1 {:.1}% | Hit@3 {:.1}% | Hit@5 {:.1}% | Recall@5 {:.1}% | MRR {:.3} | NDCG@5 {:.3}",
        s.hit_at_1 * 100.0,
        s.hit_at_3 * 100.0,
        s.hit_at_5 * 100.0,
        s.recall_at_5 * 100.0,
        s.mrr,
        s.ndcg_at_5
    );
    if let Some(fp) = s.false_positive_rate {
        println!("Negative false-positive rate: {:.1}%", fp * 100.0);
    }
    println!(
        "Tokens (o200k_base): init_context={} | task={}",
        s.initial_context_tokens_avg
            .map_or("-".into(), |v| format!("{v:.1}")),
        s.task_tokens_avg.map_or("-".into(), |v| format!("{v:.1}"))
    );
    println!(
        "Latency (p50/p95 ms): index {:.1} avg | context {}/{} | search {}/{} | task {}/{}",
        s.index_latency_ms_avg,
        s.context_latency_ms.p50_ms,
        s.context_latency_ms.p95_ms,
        s.search_latency_ms.p50_ms,
        s.search_latency_ms.p95_ms,
        s.task_latency_ms.p50_ms,
        s.task_latency_ms.p95_ms
    );
    if !s.by_category.is_empty() {
        println!();
        println!(
            "{:<18} {:>6} {:>7} {:>7} {:>7} {:>8} {:>7}",
            "Category", "Count", "Hit@1", "Hit@3", "MRR", "Avg Tok", "P50 ms"
        );
        for (cat, m) in &s.by_category {
            println!(
                "{:<18} {:>6} {:>6.1}% {:>6.1}% {:>7.3} {:>8.1} {:>7}",
                cat,
                m.count,
                m.hit_at_1 * 100.0,
                m.hit_at_3 * 100.0,
                m.mrr,
                m.avg_tokens,
                m.p50_ms
            );
        }
    }
}

fn print_compare(cmp: &CompareReport) {
    println!("Benchmark Comparison");
    println!("Baseline:  {}", cmp.baseline);
    println!("Candidate: {}", cmp.candidate);
    println!();
    println!(
        "{:<24} {:>10} {:>10} {:>10} {:>10}",
        "Metric", "Baseline", "Candidate", "Delta", "Status"
    );
    for d in &cmp.deltas {
        let status = if d.regression { "REGRESS" } else { "OK" };
        println!(
            "{:<24} {:>10.3} {:>10.3} {:>+10.3} {:>10}",
            d.metric, d.baseline, d.candidate, d.delta, status
        );
    }
    if cmp.has_regression {
        println!("\nResult: REGRESSION DETECTED");
    } else {
        println!("\nResult: PASS (no regressions)");
    }
}

fn load_report(path: &Path) -> Result<BenchmarkReport, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("Invalid report JSON {}: {e}", path.display()))
}

fn save_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    fs::write(path, text).map_err(|e| e.to_string())
}

pub fn run(args: BenchmarkArgs) -> Result<(), String> {
    if let Some(fixture) = &args.ab {
        let mut cmd = Command::new("node");
        aimem_core::project::no_window(&mut cmd);
        cmd.args(["-e", include_str!("benchmark_ab.cjs"), "--"])
            .arg(std::env::current_exe().map_err(|e| e.to_string())?)
            .arg(fixture)
            .arg(args.runs.to_string())
            .arg(args.out.as_deref().unwrap_or(Path::new("")))
            .arg(if args.code_only { "code" } else { "auto" });
        if args.json {
            cmd.arg("--json");
        }
        let status = cmd.status().map_err(|e| format!("Cannot start Node.js: {e}"))?;
        return if status.success() { Ok(()) } else { Err(format!("A/B benchmark failed: {status}")) };
    }
    // Offline comparison of two saved reports.
    if let (Some(base_path), Some(cand_path)) = (&args.compare, &args.candidate) {
        let baseline = load_report(base_path)?;
        let candidate = load_report(cand_path)?;
        let cmp = compare_reports(&baseline, &candidate);
        if args.json {
            println!("{}", serde_json::to_string(&cmp).map_err(|e| e.to_string())?);
        } else {
            print_compare(&cmp);
        }
        if args.fail_on_regression && cmp.has_regression {
            return Err("Benchmark regression detected".into());
        }
        return Ok(());
    }

    let suite = if let Some(ref path) = args.suite {
        parse_suite(path)?
    } else if !args.repos.is_empty() {
        generate_suite(&args.repos, args.auto_generate)?
    } else {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        if cwd.join(".git").exists() {
            generate_suite(&[cwd], args.auto_generate)?
        } else {
            synthetic_fallback_suite()
        }
    };

    if let Some(ref export_path) = args.export_suite {
        save_json(export_path, &suite)?;
    }

    let current_bin = std::env::current_exe().map_err(|e| e.to_string())?;
    let report = execute_suite(
        &suite,
        &current_bin,
        args.runs,
        args.warmup,
        args.model.as_deref(),
        args.use_daemon,
    )?;

    if let Some(ref out_path) = args.out {
        save_json(out_path, &report)?;
    }

    let cmp = if let Some(ref base_bin) = args.compare_bin {
        let baseline = execute_suite(
            &suite,
            base_bin,
            args.runs,
            args.warmup,
            args.model.as_deref(),
            args.use_daemon,
        )?;
        Some(compare_reports(&baseline, &report))
    } else if let Some(ref base_path) = args.compare {
        let baseline = load_report(base_path)?;
        Some(compare_reports(&baseline, &report))
    } else {
        None
    };

    if args.json {
        let payload = match &cmp {
            Some(c) => serde_json::json!({ "report": report, "comparison": c }),
            None => serde_json::to_value(&report).map_err(|e| e.to_string())?,
        };
        println!("{}", serde_json::to_string(&payload).map_err(|e| e.to_string())?);
    } else {
        print_report(&report);
        if let Some(ref c) = cmp {
            println!();
            print_compare(c);
        }
    }

    if args.fail_on_regression && cmp.is_some_and(|c| c.has_regression) {
        return Err("Benchmark regression detected".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranking_metrics_match_exact_math() {
        let returned = vec![
            ReturnedItem {
                file: Some("src/other.rs".into()),
                symbol: Some("other_fn".into()),
                memory: None,
            },
            ReturnedItem {
                file: Some("src/target.rs".into()),
                symbol: Some("target_fn".into()),
                memory: None,
            },
        ];
        let s = evaluate_ranking(
            &returned,
            &["src/target.rs".into()],
            &["target_fn".into()],
            &[],
        );
        assert_eq!(s.hit_at_1, 0.0);
        assert_eq!(s.hit_at_3, 1.0);
        assert_eq!(s.hit_at_5, 1.0);
        assert!((s.recall_at_5 - 1.0).abs() < 1e-6);
        assert!((s.mrr - 0.5).abs() < 1e-6);
        assert!(s.ndcg_at_5 > 0.0 && s.ndcg_at_5 <= 1.0);
    }

    #[test]
    fn parse_jsonl_suite() {
        let tmp = TempDirGuard::new("aimem-jsonl").unwrap();
        let path = tmp.path().join("suite.jsonl");
        fs::write(
            &path,
            "{\"id\":\"c1\",\"repo\":\"demo\",\"kind\":\"search\",\"category\":\"memory_search\",\"query\":\"hello\",\"expected_memories\":[\"world\"]}\n",
        )
        .unwrap();
        let suite = parse_suite(&path).unwrap();
        assert_eq!(suite.repos.len(), 1);
        assert_eq!(suite.cases.len(), 1);
        assert_eq!(suite.cases[0].id, "c1");
    }

    #[test]
    fn compare_detects_regressions_and_passes_equal_reports() {
        let base = BenchmarkReport {
            schema_version: 1,
            timestamp: "t0".into(),
            suite_name: "s".into(),
            aimem_version: "0.9.0".into(),
            binary: "a".into(),
            os: "windows".into(),
            model_mode: "lexical".into(),
            runs: 1,
            warmup: 1,
            summary: SummaryMetrics {
                hit_at_1: 0.8,
                mrr: 0.85,
                task_tokens_avg: Some(300.0),
                task_latency_ms: LatencyStats {
                    p50_ms: 100,
                    ..Default::default()
                },
                ..Default::default()
            },
            cases: Vec::new(),
        };
        assert!(!compare_reports(&base, &base).has_regression);

        let mut worse = base.clone();
        worse.summary.hit_at_1 = 0.6;
        worse.summary.task_tokens_avg = Some(350.0);
        worse.summary.task_latency_ms.p50_ms = 200;
        let cmp = compare_reports(&base, &worse);
        assert!(cmp.has_regression);
        assert!(cmp.deltas.iter().any(|d| d.metric == "hit@1" && d.regression));
        assert!(cmp
            .deltas
            .iter()
            .any(|d| d.metric == "task_tokens" && d.regression));
        assert!(cmp
            .deltas
            .iter()
            .any(|d| d.metric == "task_p50_ms" && d.regression));
    }
}
