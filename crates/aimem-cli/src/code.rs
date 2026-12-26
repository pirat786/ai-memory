use aimem_core::{graph, project::detect_project};
use clap::{Args, Subcommand};

#[derive(Subcommand)]
pub enum Action {
    /// Build or refresh the local syntax index
    Index {
        #[arg(long)]
        rebuild: bool,
    },
    /// Show file and graph statistics
    Status,
    /// Show global project tree summary (modules, cross-module links, hubs)
    Tree {
        #[arg(long)]
        json: bool,
    },
    /// Compact dossier for a file or symbol (defs, callers, callees, tests, linked memories)
    Brief {
        target: String,
        #[arg(long, default_value_t = 8)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Analyze external callers, tests, and memories affected by git changes
    DiffImpact {
        #[arg(long)]
        base: Option<String>,
        #[arg(long, default_value_t = 12)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Inspect a saved graph as JSON, including both directions
    Show {
        #[arg(default_value = "")]
        symbol: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// Group repeated call sites as in the desktop diagram
        #[arg(long)]
        grouped: bool,
    },
    /// List matching definitions
    Find(Query),
    /// List possible incoming call sites
    Callers(Query),
    /// List possible outgoing calls
    Callees(Query),
    /// Follow scope-aware callers, affected modules, tests, endpoints, and risk
    Impact {
        symbol: String,
        #[arg(long, default_value_t = 3)]
        depth: usize,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long)]
        json: bool,
    },
    /// Trace scope-aware call chains upward and/or downward
    Trace {
        symbol: String,
        #[arg(long, default_value = "both")]
        direction: String,
        #[arg(long, default_value_t = 4)]
        depth: usize,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Summarize project architecture: modules, imports, entry points, API/IPC links, config refs
    Architecture {
        #[arg(long, default_value_t = 15)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Explain a file's role, docs, symbols, imports, endpoints, config keys, tests, and memories
    Explain {
        file: String,
        #[arg(long)]
        json: bool,
    },
    /// Show incoming/outgoing import, call, API/IPC, and config dependencies for a file or symbol
    Dependencies {
        target: String,
        #[arg(long, default_value_t = 2)]
        depth: usize,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Find possible affected tests via callers
    Tests {
        #[arg(required_unless_present = "changed", conflicts_with = "changed")]
        symbol: Option<String>,
        #[arg(long)]
        changed: bool,
        #[arg(long, requires = "changed")]
        base: Option<String>,
        #[arg(long, default_value_t = 12)]
        limit: usize,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long)]
        json: bool,
    },
    /// Compare indexed paths and revision without modifying the index
    Verify,
    /// Calls to definitions removed since the base revision
    BrokenRefs(Review),
    /// Compile a budget-optimal Multi-LOD Edit Capsule (target body, data contracts, call sites, skeletons, memories)
    Pack {
        /// Target file, symbol, path#symbol, or short query
        target: String,
        #[arg(long, default_value_t = 1200)]
        budget: usize,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        json: bool,
    },
    /// Zero-LSP diff pre-flight: broken refs, arity mismatches, and unpropagated AST clone edits
    CheckDiff {
        #[arg(long)]
        base: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Exact, Type-2 AST, Type-3 near-clone, and drifted-helper duplicate detection
    Duplicates(DuplicatesArgs),
    /// File churn in the last 100 commits weighted by caller files
    Hotspots(Review),
    /// Functions without a known caller (heuristic)
    Unused(Review),
    /// Show memory, backups and local graph disk usage
    Storage,
    /// Show symbol outlines with line ranges (or longest symbols across the project)
    Outline {
        files: Vec<String>,
        #[arg(long, default_value_t = 0)]
        min_lines: usize,
        #[arg(long, default_value_t = 40)]
        limit: usize,
        #[arg(long, default_value_t = 8000)]
        max_chars: usize,
        #[arg(long)]
        json: bool,
    },
    /// Batch literal or regex search across repository files in a single pass
    Search {
        #[arg(required = true)]
        patterns: Vec<String>,
        #[arg(long)]
        regex: bool,
        #[arg(short = 'i', long)]
        ignore_case: bool,
        #[arg(long)]
        path: Option<String>,
        #[arg(long)]
        ext: Option<String>,
        #[arg(long)]
        glob: Option<String>,
        #[arg(long)]
        exclude: Option<String>,
        #[arg(long, default_value = "content")]
        mode: String,
        #[arg(short = 'C', long, default_value_t = 0)]
        context: usize,
        #[arg(long, default_value_t = 40)]
        max_results: usize,
        #[arg(long, default_value_t = 8500)]
        max_chars: usize,
        #[arg(long)]
        json: bool,
    },
    /// Read budgeted line slices from multiple project files (e.g. "path:10-40,60-80")
    Slice {
        #[arg(required = true)]
        specs: Vec<String>,
        #[arg(long, default_value_t = 8500)]
        max_chars: usize,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        json: bool,
    },
    /// Remove only the current project's local index
    Clear {
        #[arg(long, required = true)]
        yes: bool,
    },
}

#[derive(Args)]
pub struct DuplicatesArgs {
    #[arg(long)]
    base: Option<String>,
    #[arg(long, default_value = "all")]
    tier: String,
    #[arg(long, default_value_t = 0.72)]
    threshold: f64,
    #[arg(long, default_value_t = 20)]
    limit: usize,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct Review {
    #[arg(long)]
    base: Option<String>,
    #[arg(long, default_value_t = 20)]
    limit: usize,
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Query {
    pub(crate) symbol: String,
    #[arg(long, default_value_t = 12)]
    limit: usize,
    #[arg(long, default_value_t = 0)]
    offset: usize,
    #[arg(long)]
    json: bool,
}

fn ensure_indexed_if_needed(
    root: &std::path::Path,
    id: &str,
    skip_verify: bool,
) -> aimem_core::db::Result<String> {
    if !(skip_verify && graph::status(id)?.is_some()) && graph::ensure_indexed(root, id)? {
        Ok(format!("Auto-indexed local code graph for {id}.\n"))
    } else {
        Ok(String::new())
    }
}

fn emit_output<T: serde::Serialize>(json: bool, value: &T, text: impl FnOnce() -> String) {
    let out = if json {
        format!("{}\n", serde_json::to_string(value).unwrap())
    } else {
        text()
    };
    crate::stats::emit_stdout(&out);
}

pub(crate) fn render_pack(
    cwd: Option<&std::path::Path>,
    target: &str,
    budget: usize,
    session: Option<&str>,
    force: bool,
    json: bool,
    _skip_verify: bool,
) -> aimem_core::db::Result<crate::daemon::CapturedOutput> {
    let project = detect_project(cwd);
    let db = aimem_core::db::Database::open_read_only_default().ok();
    let stamps = session.map(|s| {
        aimem_core::telemetry::session_read_files(s, &read_scope(&project))
    });
    let cap = graph::pack(
        &project.root_path,
        &project.id,
        db.as_ref(),
        target,
        budget,
        stamps.as_ref(),
        force,
    )?;
    let stdout = if json {
        format!("{}\n", serde_json::to_string(&cap).unwrap_or_default())
    } else {
        format!("{}\n", graph::format_pack(&cap))
    };
    let count = cap.sections.len();
    Ok(crate::daemon::CapturedOutput {
        stdout,
        stderr: String::new(),
        result_count: Some(count),
        project_id: Some(project.id),
        tokens_exact: false,
    })
}

pub(crate) fn render_tree(
    cwd: Option<&std::path::Path>,
    json: bool,
    skip_verify: bool,
) -> aimem_core::db::Result<crate::daemon::CapturedOutput> {
    let project = detect_project(cwd);
    let id = &project.id;
    let stderr = ensure_indexed_if_needed(&project.root_path, id, skip_verify)?;
    let t = graph::tree(id)?;
    let stdout = if json {
        format!("{}\n", serde_json::to_string(&t).unwrap())
    } else {
        let mut out = format!(
            "Project tree: {} files, {} symbols, {} call sites\n",
            t.total_files, t.total_symbols, t.total_calls
        );
        if !t.module_edges.is_empty() {
            out.push_str("\nCross-module calls:\n");
            for e in t.module_edges.iter().take(12) {
                out.push_str(&format!("  {} -> {} ({})\n", e.from, e.to, e.count));
            }
        }
        if !t.hubs.is_empty() {
            out.push_str("\nKey symbols:\n");
            for h in &t.hubs {
                out.push_str(&format!(
                    "  {} {}  {}:{}  (in {}, out {})\n",
                    h.kind, h.label, h.file, h.line, h.incoming, h.outgoing
                ));
            }
        }
        out
    };
    Ok(crate::daemon::CapturedOutput {
        stdout,
        stderr,
        result_count: Some(t.total_symbols),
        project_id: Some(id.clone()),
        tokens_exact: false,
    })
}

pub(crate) fn render_brief(
    cwd: Option<&std::path::Path>,
    target: &str,
    limit: usize,
    json: bool,
    skip_verify: bool,
) -> aimem_core::db::Result<crate::daemon::CapturedOutput> {
    let project = detect_project(cwd);
    let id = &project.id;
    let stderr = ensure_indexed_if_needed(&project.root_path, id, skip_verify)?;
    let db = aimem_core::db::Database::open_read_only_default().ok();
    let b = graph::brief(id, target, db.as_ref(), limit)?;
    let count = b.definitions.len() + b.file_symbols.len();
    let stdout = if json {
        format!("{}\n", serde_json::to_string(&b).unwrap())
    } else {
        format!("{}\n", graph::format_brief(&b))
    };
    Ok(crate::daemon::CapturedOutput {
        stdout,
        stderr,
        result_count: Some(count),
        project_id: Some(id.clone()),
        tokens_exact: false,
    })
}

pub(crate) fn parse_search_mode(raw: &str) -> aimem_core::db::Result<graph::SearchMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "content" => Ok(graph::SearchMode::Content),
        "files" | "files_with_matches" => Ok(graph::SearchMode::Files),
        "count" => Ok(graph::SearchMode::Count),
        other => Err(aimem_core::db::DbError::InvalidInput(format!(
            "Invalid search mode '{other}' (expected content, files, or count)"
        ))),
    }
}

pub(crate) fn read_scope(project: &aimem_core::project::DetectedProject) -> String {
    use sha2::{Digest, Sha256};
    let root = project.root_path.canonicalize().unwrap_or_else(|_| project.root_path.clone());
    format!("{}:{:x}", project.id, Sha256::digest(root.as_os_str().as_encoded_bytes()))
}

pub(crate) fn mark_files_read(
    project: &aimem_core::project::DetectedProject,
    session: &str,
    files: &[String],
) -> Result<(), String> {
    let scope = read_scope(project);
    for path in files {
        let (rel, stamp) = graph::FileSlice::full_read_stamp(&project.root_path, path)
            .map_err(|e| e.to_string())?;
        aimem_core::telemetry::record_file_read(session, &scope, &rel, &stamp)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(crate) struct SlicePage {
    slices: Vec<graph::FileSlice>,
    skipped: Vec<String>,
}

impl SlicePage {
    pub(crate) fn render(&self, max_chars: usize) -> String {
        let mut out = graph::format_slices(&self.slices, max_chars);
        for path in &self.skipped {
            out.push_str(&format!("## {path} [already read in session (unchanged)]\n"));
        }
        out
    }

    fn json(&self) -> serde_json::Value {
        let remaining: Vec<_> = self.slices.iter().filter_map(|s| s.remaining.as_ref()).collect();
        let delivered_lines: usize = self.slices.iter().flat_map(|s| &s.chunks)
            .map(|c| c.lines.len()).sum();
        serde_json::json!({
            "slices": self.slices, "skipped": self.skipped,
            "remaining": remaining, "delivered_lines": delivered_lines,
        })
    }
}

pub(crate) fn read_slices_with_session(
    project: &aimem_core::project::DetectedProject,
    raw_specs: &[String],
    max_chars: usize,
    session: Option<&str>,
    force: bool,
) -> aimem_core::db::Result<SlicePage> {
    let parsed = raw_specs.iter().map(|s| graph::parse_slice_spec(s))
        .collect::<aimem_core::db::Result<Vec<_>>>()?;
    let scope = read_scope(project);
    let session = session.filter(|s| !s.trim().is_empty());
    let history = session.map(|s| aimem_core::telemetry::session_read_files(s, &scope))
        .unwrap_or_default();
    let mut slices = graph::FileSlice::read_page(&project.root_path, &parsed, max_chars, &history, force)?;
    let mut skipped = Vec::new();
    slices.retain(|file| {
        if file.skipped {
            skipped.push(file.path.clone());
        }
        !file.skipped
    });
    if let Some(sess) = session {
        for file in slices.iter().filter(|s| !s.chunks.is_empty()) {
            let _ = aimem_core::telemetry::record_file_read(sess, &scope, &file.path, &file.stamp);
        }
    }
    Ok(SlicePage { slices, skipped })
}

fn print_json<T: serde::Serialize>(value: &T) {
    let text = format!("{}\n", serde_json::to_string(value).unwrap());
    crate::stats::emit_stdout(&text);
}

pub(crate) fn render_outline(
    req: &crate::daemon::CodeOutlineRequest,
) -> aimem_core::db::Result<crate::daemon::CapturedOutput> {
    let project = detect_project(req.cwd.as_deref());
    let outlines = graph::outline(
        &project.root_path,
        &project.id,
        &req.files,
        req.min_lines,
        req.limit,
    )?;
    let count: usize = outlines.iter().map(|o| o.symbols.len()).sum();
    let stdout = if req.json {
        format!("{}\n", serde_json::to_string(&outlines).unwrap())
    } else {
        graph::format_outline(&outlines, req.max_chars)
    };
    Ok(crate::daemon::CapturedOutput {
        stdout,
        stderr: String::new(),
        result_count: Some(count),
        project_id: Some(project.id),
        tokens_exact: false,
    })
}

pub(crate) fn render_search(
    req: &crate::daemon::CodeSearchRequest,
) -> aimem_core::db::Result<crate::daemon::CapturedOutput> {
    let project = detect_project(req.cwd.as_deref());
    let report = graph::batch_search(&project.root_path, &req.queries)?;
    let total: usize = report.results.iter().map(|r| r.total_matches).sum();
    let stdout = if req.json {
        format!("{}\n", serde_json::to_string(&report).unwrap())
    } else {
        graph::format_batch_search(&report, req.max_chars)
    };
    Ok(crate::daemon::CapturedOutput {
        stdout,
        stderr: String::new(),
        result_count: Some(total),
        project_id: Some(project.id),
        tokens_exact: false,
    })
}

pub(crate) fn render_duplicates(
    req: &crate::daemon::CodeDuplicatesRequest,
    skip_verify: bool,
) -> aimem_core::db::Result<crate::daemon::CapturedOutput> {
    let project = detect_project(req.cwd.as_deref());
    let stderr = ensure_indexed_if_needed(&project.root_path, &project.id, skip_verify)?;
    let tier = graph::DuplicateTier::parse(&req.tier)?;
    let rows = graph::duplicates_filtered(
        &project.root_path,
        &project.id,
        &graph::DuplicateOptions {
            tier,
            threshold: req.threshold,
            limit: req.limit,
        },
    )?;
    let count = rows.len();
    let stdout = if req.json {
        format!("{}\n", serde_json::to_string(&rows).unwrap())
    } else if rows.is_empty() {
        String::new()
    } else {
        format!("{}\n", rows.join("\n"))
    };
    Ok(crate::daemon::CapturedOutput {
        stdout,
        stderr,
        result_count: Some(count),
        project_id: Some(project.id),
        tokens_exact: false,
    })
}

fn run_review_action(
    project: &aimem_core::project::DetectedProject,
    action: &Action,
    opts: &Review,
) -> aimem_core::db::Result<()> {
    graph::ensure_indexed(&project.root_path, &project.id)?;
    let kind = match action {
        Action::BrokenRefs(_) => "broken-refs",
        Action::Hotspots(_) => "hotspots",
        _ => "unused",
    };
    let rows = graph::review(
        &project.root_path,
        &project.id,
        kind,
        opts.base.as_deref(),
        opts.limit,
    )?;
    if opts.json {
        print_json(&rows)
    } else {
        for row in rows {
            println!("{row}")
        }
    }
    Ok(())
}

pub(crate) fn render_symbol_query(
    project: &aimem_core::project::DetectedProject,
    action: &Action,
    q: &Query,
    skip_verify: bool,
) -> aimem_core::db::Result<crate::daemon::CapturedOutput> {
    use std::fmt::Write;
    let id = &project.id;
    let stderr = ensure_indexed_if_needed(&project.root_path, id, skip_verify)?;
    let mut stdout = String::new();
    let n = q.limit.clamp(1, 200);
    let view = graph::view(id, &q.symbol, n, q.offset)?;
    let (rows, total, label) = match action {
        Action::Callers(_) => (view.callers, view.incoming, "callers"),
        Action::Callees(_) => (view.callees, view.outgoing, "callees"),
        _ => (view.definitions.clone(), view.matches, "definitions"),
    };

    let linked = if matches!(action, Action::Callers(_)) && !q.json {
        Vec::new()
    } else if let Ok(db) = aimem_core::db::Database::open_read_only_default() {
        let mut seen_files: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut files: Vec<String> = Vec::new();
        for f in rows
            .iter()
            .map(|r| &r.file)
            .chain(view.definitions.iter().map(|d| &d.file))
        {
            if seen_files.insert(f.clone()) {
                files.push(f.clone());
            }
        }
        db.memories_for_code(id, &view.symbol, &files, 5)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    if q.json {
        let mem_json: Vec<_> = linked
            .iter()
            .map(|(m, reason)| {
                serde_json::json!({
                    "id": aimem_core::text::short_id(&m.id),
                    "kind": m.kind,
                    "via": reason,
                    "content": m.content
                })
            })
            .collect();
        let mut payload =
            serde_json::json!({"symbol":view.symbol,"total":total,"items":rows});
        if !mem_json.is_empty() {
            payload["memories"] = serde_json::Value::Array(mem_json);
        }
        writeln!(stdout, "{payload}").unwrap();
    } else if rows.is_empty() {
        writeln!(stdout, "0 {label} for '{}'.", q.symbol).unwrap();
        if !matches!(action, Action::Find(_)) && !view.definitions.is_empty() {
            writeln!(stdout, "Matching definitions (retry with exact name):").unwrap();
            for d in view.definitions.iter().take(5) {
                writeln!(stdout, "  {} {}  {}:{}", d.kind, d.label, d.file, d.line).unwrap();
            }
        }
    } else {
        for row in &rows {
            writeln!(stdout, "{} {}  {}:{}", row.kind, row.label, row.file, row.line).unwrap();
        }
        let next = rows.len() + q.offset;
        if next < total {
            writeln!(stdout, "{total} matches. Next: --offset {next}").unwrap();
        }
        if !linked.is_empty() {
            writeln!(stdout, "\nLinked memories ({}):", linked.len()).unwrap();
            for (m, reason) in &linked {
                let sid = aimem_core::text::short_id(&m.id);
                let snip = aimem_core::text::truncate_chars(&m.content, 140);
                writeln!(stdout, "  - [{}#{}] ({}) {}", m.kind, sid, reason, snip).unwrap();
            }
        }
    }
    Ok(crate::daemon::CapturedOutput {
        stdout, stderr, result_count: Some(rows.len()),
        project_id: Some(id.clone()), ..Default::default()
    })
}

fn run_inspect_action(
    project: &aimem_core::project::DetectedProject,
    action: &Action,
    cwd: Option<&std::path::Path>,
) -> aimem_core::db::Result<bool> {
    let cwd_buf = cwd.map(std::path::PathBuf::from);
    match action {
        Action::Duplicates(opts) => {
            let req = crate::daemon::CodeDuplicatesRequest {
                cwd: cwd_buf,
                tier: opts.tier.clone(),
                threshold: opts.threshold,
                limit: opts.limit,
                json: opts.json,
            };
            render_duplicates(&req, false)?.emit();
        }
        Action::Outline {
            files,
            min_lines,
            limit,
            max_chars,
            json,
        } => {
            let req = crate::daemon::CodeOutlineRequest {
                cwd: cwd_buf,
                files: files.clone(),
                min_lines: *min_lines,
                limit: *limit,
                max_chars: *max_chars,
                json: *json,
            };
            render_outline(&req)?.emit();
        }
        Action::Search {
            patterns,
            regex,
            ignore_case,
            path,
            ext,
            glob,
            exclude,
            mode,
            context,
            max_results,
            max_chars,
            json,
        } => {
            let search_mode = parse_search_mode(mode)?;
            let queries: Vec<graph::CodeSearchQuery> = patterns
                .iter()
                .map(|pattern| graph::CodeSearchQuery {
                    pattern: pattern.clone(),
                    regex: *regex,
                    ignore_case: *ignore_case,
                    path: path.clone(),
                    ext: ext.clone(),
                    glob: glob.clone(),
                    exclude: exclude.clone(),
                    mode: search_mode,
                    context: *context,
                    max_results: *max_results,
                })
                .collect();
            let req = crate::daemon::CodeSearchRequest {
                cwd: cwd_buf,
                queries,
                max_chars: *max_chars,
                json: *json,
            };
            render_search(&req)?.emit();
        }
        Action::Slice {
            specs,
            max_chars,
            session,
            force,
            json,
        } => {
            let sess = session
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .or_else(|| {
                    std::env::var("AIMEM_SESSION_ID")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                });
            let page = read_slices_with_session(project, specs, *max_chars, sess.as_deref(), *force)?;
            crate::stats::record_results(page.slices.len());
            if *json {
                print_json(&page.json());
            } else {
                crate::stats::emit_stdout(&page.render(*max_chars));
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

impl Action {
    pub(crate) fn daemon_op(&self, cwd: Option<std::path::PathBuf>) -> Option<crate::daemon::DaemonOp> {
        match self {
            Action::Callers(query) => Some(crate::daemon::DaemonOp::CodeCallers {
                cwd, query: query.clone(),
            }),
            Action::Tree { json } => Some(crate::daemon::DaemonOp::CodeTree { cwd, json: *json }),
            Action::Brief {
                target,
                limit,
                json,
            } => Some(crate::daemon::DaemonOp::CodeBrief(
                crate::daemon::CodeBriefRequest {
                    cwd,
                    target: target.clone(),
                    limit: *limit,
                    json: *json,
                },
            )),
            Action::Outline {
                files,
                min_lines,
                limit,
                max_chars,
                json,
            } => Some(crate::daemon::DaemonOp::CodeOutline(
                crate::daemon::CodeOutlineRequest {
                    cwd,
                    files: files.clone(),
                    min_lines: *min_lines,
                    limit: *limit,
                    max_chars: *max_chars,
                    json: *json,
                },
            )),
            Action::Search {
                patterns,
                regex,
                ignore_case,
                path,
                ext,
                glob,
                exclude,
                mode,
                context,
                max_results,
                max_chars,
                json,
            } => {
                let search_mode = parse_search_mode(mode).ok()?;
                let queries = patterns
                    .iter()
                    .map(|pattern| graph::CodeSearchQuery {
                        pattern: pattern.clone(),
                        regex: *regex,
                        ignore_case: *ignore_case,
                        path: path.clone(),
                        ext: ext.clone(),
                        glob: glob.clone(),
                        exclude: exclude.clone(),
                        mode: search_mode,
                        context: *context,
                        max_results: *max_results,
                    })
                    .collect();
                Some(crate::daemon::DaemonOp::CodeSearch(
                    crate::daemon::CodeSearchRequest {
                        cwd,
                        queries,
                        max_chars: *max_chars,
                        json: *json,
                    },
                ))
            }
            Action::Pack {
                target,
                budget,
                session,
                force,
                json,
            } if session.is_none() && !*force => Some(crate::daemon::DaemonOp::CodePack(
                crate::daemon::CodePackRequest {
                    cwd,
                    target: target.clone(),
                    budget: *budget,
                    json: *json,
                },
            )),
            Action::Duplicates(opts) => Some(crate::daemon::DaemonOp::CodeDuplicates(
                crate::daemon::CodeDuplicatesRequest {
                    cwd,
                    tier: opts.tier.clone(),
                    threshold: opts.threshold,
                    limit: opts.limit,
                    json: opts.json,
                },
            )),
            _ => None,
        }
    }
}

pub fn run(action: Action, cwd: Option<&std::path::Path>) -> aimem_core::db::Result<()> {
    let project = detect_project(cwd);
    let id = &project.id;
    crate::stats::set_project(id);
    match &action {
        Action::Index { rebuild } => {
            let report = graph::index(&project.root_path, id, *rebuild)?;
            let mut val = serde_json::to_value(&report).unwrap();
            if *rebuild || report.parsed > 0 || report.removed > 0 {
                if let Ok(db) = aimem_core::db::Database::open_default() {
                    if let Ok(link_rep) = db.verify_project_links(id) {
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert("links_ok".into(), serde_json::json!(link_rep.links_ok));
                            obj.insert("links_stale".into(), serde_json::json!(link_rep.links_stale));
                        }
                        if link_rep.links_stale > 0 {
                            eprintln!(
                                "Warning: {} linked memories reference deleted/renamed symbols or files (run `aimem consolidate`).",
                                link_rep.links_stale
                            );
                        }
                    }
                }
            }
            print_json(&val);
        }
        Action::Show {
            symbol,
            project,
            offset,
            grouped,
        } => {
            let target = project.as_deref().unwrap_or(id);
            if *grouped {
                print_json(&graph::diagram(target, symbol, *offset)?);
            } else {
                print_json(&graph::view(target, symbol, 6, *offset)?);
            }
        }
        Action::Storage => print_json(&graph::storage()?),
        Action::Status => {
            let mut status = serde_json::to_value(graph::status(id)?).unwrap();
            if let Some(obj) = status.as_object_mut() {
                obj.insert(
                    "verification".into(),
                    serde_json::json!(graph::verify(&project.root_path, id)?),
                );
            }
            print_json(&status)
        }
        Action::Tree { json } => {
            render_tree(cwd, *json, false)?.emit();
        }
        Action::Brief {
            target,
            limit,
            json,
        } => {
            render_brief(cwd, target, *limit, *json, false)?.emit();
        }
        Action::Verify => {
            let state = graph::verify(&project.root_path, id)?;
            print_json(&state);
            if !state.fresh {
                return Err(aimem_core::db::DbError::InvalidInput(
                    "Stale or incomplete index".into(),
                ));
            }
        }
        Action::BrokenRefs(opts) | Action::Hotspots(opts) | Action::Unused(opts) => {
            run_review_action(&project, &action, opts)?;
        }
        Action::Pack {
            target,
            budget,
            session,
            force,
            json,
        } => {
            render_pack(cwd, target, *budget, session.as_deref(), *force, *json, false)?.emit();
        }
        Action::CheckDiff { base, limit, json } => {
            let rep = graph::check_diff(&project.root_path, id, base.as_deref(), *limit)?;
            if *json {
                print_json(&rep);
            } else {
                println!("{}", graph::format_diff_check(&rep));
            }
        }
        Action::Duplicates(_)
        | Action::Outline { .. }
        | Action::Search { .. }
        | Action::Slice { .. } => {
            run_inspect_action(&project, &action, cwd)?;
        }
        Action::Tests {
            symbol,
            changed,
            base,
            limit,
            offset,
            json,
        } => {
            graph::ensure_indexed(&project.root_path, id)?;
            let n = (*limit).clamp(1, 200).saturating_add(*offset).min(5000);
            let rows = if *changed {
                graph::diff_from(&project.root_path, id, None, n, base.as_deref())?.tests
            } else {
                graph::impact(id, symbol.as_deref().unwrap_or_default(), true, n)?
            };
            let rows: Vec<_> = rows.into_iter().skip(*offset).take(*limit).collect();
            crate::stats::record_results(rows.len());
            if *json {
                print_json(&rows)
            } else {
                let mut out = String::new();
                for row in rows {
                    out.push_str(&format!("{row}\n"));
                }
                crate::stats::emit_stdout(&out);
            }
        }
        Action::DiffImpact { limit, json, base } => {
            let note = ensure_indexed_if_needed(&project.root_path, id, false)?;
            if !note.is_empty() {
                eprint!("{note}");
            }
            let db = aimem_core::db::Database::open_read_only_default().ok();
            let d = graph::diff_from(&project.root_path, id, db.as_ref(), *limit, base.as_deref())?;
            crate::stats::record_results(d.changed_files.len());
            emit_output(*json, &d, || format!("{}\n", graph::format_diff_impact(&d)));
        }
        Action::Clear { yes: true } => graph::clear(id)?,
        Action::Clear { yes: false } => {
            return Err(aimem_core::db::DbError::InvalidInput(
                "Pass --yes to clear the graph".into(),
            ))
        }
        Action::Impact {
            symbol,
            depth,
            limit,
            offset: _,
            json,
        } => {
            let note = ensure_indexed_if_needed(&project.root_path, id, false)?;
            if !note.is_empty() {
                eprint!("{note}");
            }
            let report = graph::impact_analysis(id, symbol, *depth, *limit)?;
            crate::stats::record_results(report.callers.len());
            emit_output(*json, &report, || graph::format_impact(&report));
        }
        Action::Trace {
            symbol,
            direction,
            depth,
            limit,
            json,
        } => {
            let note = ensure_indexed_if_needed(&project.root_path, id, false)?;
            if !note.is_empty() {
                eprint!("{note}");
            }
            let report = graph::trace(id, symbol, direction, *depth, *limit)?;
            crate::stats::record_results(report.upstream.len() + report.downstream.len());
            emit_output(*json, &report, || graph::format_trace(&report));
        }
        Action::Architecture { limit, json } => {
            let note = ensure_indexed_if_needed(&project.root_path, id, false)?;
            if !note.is_empty() {
                eprint!("{note}");
            }
            let report = graph::architecture(&project.root_path, id, *limit)?;
            crate::stats::record_results(report.modules.len() + report.api_links.len());
            emit_output(*json, &report, || graph::format_architecture(&report));
        }
        Action::Explain { file, json } => {
            let note = ensure_indexed_if_needed(&project.root_path, id, false)?;
            if !note.is_empty() {
                eprint!("{note}");
            }
            let db = aimem_core::db::Database::open_read_only_default().ok();
            let report = graph::explain_file(&project.root_path, id, file, db.as_ref())?;
            crate::stats::record_results(report.symbols.len());
            emit_output(*json, &report, || graph::format_explain(&report));
        }
        Action::Dependencies {
            target,
            depth,
            limit,
            json,
        } => {
            let note = ensure_indexed_if_needed(&project.root_path, id, false)?;
            if !note.is_empty() {
                eprint!("{note}");
            }
            let report = graph::dependencies(id, target, *depth, *limit)?;
            crate::stats::record_results(
                report.incoming.len() + report.outgoing_internal.len() + report.callees.len(),
            );
            emit_output(*json, &report, || graph::format_dependencies(&report));
        }
        Action::Find(q) | Action::Callers(q) | Action::Callees(q) => {
            render_symbol_query(&project, &action, q, false)?.emit();
        }
    }
    Ok(())
}
