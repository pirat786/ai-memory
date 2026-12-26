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
    /// Identical function bodies of at least 40 bytes
    Duplicates(Review),
    /// File churn in the last 100 commits weighted by caller files
    Hotspots(Review),
    /// Functions without a known caller (heuristic)
    Unused(Review),
    /// Show memory, backups and local graph disk usage
    Storage,
    /// Remove only the current project's local index
    Clear {
        #[arg(long, required = true)]
        yes: bool,
    },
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

#[derive(Args)]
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

fn print_json<T: serde::Serialize>(value: &T) {
    let text = format!("{}\n", serde_json::to_string(value).unwrap());
    crate::stats::emit_stdout(&text);
}

pub fn run(action: Action, cwd: Option<&std::path::Path>) -> aimem_core::db::Result<()> {
    let project = detect_project(cwd);
    let id = &project.id;
    crate::stats::set_project(id);
    match &action {
        Action::Index { rebuild } => {
            let report = graph::index(&project.root_path, id, *rebuild)?;
            let mut val = serde_json::to_value(&report).unwrap();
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
        Action::BrokenRefs(opts)
        | Action::Duplicates(opts)
        | Action::Hotspots(opts)
        | Action::Unused(opts) => {
            graph::ensure_indexed(&project.root_path, id)?;
            let kind = match action {
                Action::BrokenRefs(_) => "broken-refs",
                Action::Duplicates(_) => "duplicates",
                Action::Hotspots(_) => "hotspots",
                _ => "unused",
            };
            let rows = graph::review(
                &project.root_path,
                id,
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
            let note = ensure_indexed_if_needed(&project.root_path, id, false)?;
            if !note.is_empty() {
                eprint!("{note}");
            }
            let n = q.limit.clamp(1, 200);
            let view = graph::view(id, &q.symbol, n, q.offset)?;
            let (rows, total, label) = match action {
                Action::Callers(_) => (view.callers, view.incoming, "callers"),
                Action::Callees(_) => (view.callees, view.outgoing, "callees"),
                _ => (view.definitions.clone(), view.matches, "definitions"),
            };
            crate::stats::record_results(rows.len());
            let linked = if let Ok(db) = aimem_core::db::Database::open_read_only_default() {
                let mut seen_files: std::collections::HashSet<String> =
                    std::collections::HashSet::new();
                let mut files: Vec<String> = Vec::new();
                for f in rows.iter().map(|r| &r.file).chain(view.definitions.iter().map(|d| &d.file)) {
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
                print_json(&payload);
            } else if rows.is_empty() {
                println!("0 {label} for '{}'.", q.symbol);
                if !matches!(action, Action::Find(_)) && !view.definitions.is_empty() {
                    println!("Matching definitions (retry with exact name):");
                    for d in view.definitions.iter().take(5) {
                        println!("  {} {}  {}:{}", d.kind, d.label, d.file, d.line);
                    }
                }
            } else {
                for row in &rows {
                    println!("{} {}  {}:{}", row.kind, row.label, row.file, row.line);
                }
                let next = rows.len() + q.offset;
                if next < total {
                    println!("{total} matches. Next: --offset {next}");
                }
                if !linked.is_empty() {
                    println!("\nLinked memories ({}):", linked.len());
                    for (m, reason) in &linked {
                        let sid = aimem_core::text::short_id(&m.id);
                        let snip = aimem_core::text::truncate_chars(&m.content, 140);
                        println!("  - [{}#{}] ({}) {}", m.kind, sid, reason, snip);
                    }
                }
            }
        }
    }
    Ok(())
}
