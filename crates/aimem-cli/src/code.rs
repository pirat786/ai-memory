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
    /// Follow callers up to three levels (bounded)
    Impact(Query),
    /// Find possible affected tests via callers
    Tests(Query),
    /// Show memory, backups and local graph disk usage
    Storage,
    /// Remove only the current project's local index
    Clear {
        #[arg(long, required = true)]
        yes: bool,
    },
}

#[derive(Args)]
pub struct Query {
    symbol: String,
    #[arg(long, default_value_t = 12)]
    limit: usize,
    #[arg(long, default_value_t = 0)]
    offset: usize,
    #[arg(long)]
    json: bool,
}

fn print_json<T: serde::Serialize>(value: &T) {
    println!("{}", serde_json::to_string(value).unwrap());
}

pub fn run(action: Action, cwd: Option<&std::path::Path>) -> aimem_core::db::Result<()> {
    let project = detect_project(cwd);
    let id = &project.id;
    match &action {
        Action::Index { rebuild } => print_json(&graph::index(&project.root_path, id, *rebuild)?),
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
        Action::Status => print_json(&graph::status(id)?),
        Action::Clear { yes: true } => graph::clear(id)?,
        Action::Clear { yes: false } => {
            return Err(aimem_core::db::DbError::InvalidInput(
                "Pass --yes to clear the graph".into(),
            ))
        }
        Action::Find(q)
        | Action::Callers(q)
        | Action::Callees(q)
        | Action::Impact(q)
        | Action::Tests(q) => {
            if graph::status(id)?.is_none() {
                return Err(aimem_core::db::DbError::InvalidInput(
                    "No graph yet. Run aimem code index in this checkout.".into(),
                ));
            }
            let n = q.limit.clamp(1, 200);
            if matches!(action, Action::Impact(_) | Action::Tests(_)) {
                let rows = graph::impact(
                    id,
                    &q.symbol,
                    matches!(action, Action::Tests(_)),
                    n.saturating_add(q.offset).min(5000),
                )?;
                let rows = &rows[q.offset.min(rows.len())..];
                if q.json {
                    print_json(&rows);
                } else if rows.is_empty() {
                    let kind_label = if matches!(action, Action::Tests(_)) {
                        "tests"
                    } else {
                        "impact callers"
                    };
                    println!("0 {kind_label} for '{}'.", q.symbol);
                    if let Ok(view) = graph::view(id, &q.symbol, 5, 0) {
                        if !view.definitions.is_empty() {
                            println!("Matching definitions:");
                            for d in view.definitions.iter().take(5) {
                                println!("  {} {}  {}:{}", d.kind, d.label, d.file, d.line);
                            }
                        }
                    }
                } else {
                    for row in rows {
                        println!("{row}");
                    }
                }
                return Ok(());
            }
            let view = graph::view(id, &q.symbol, n, q.offset)?;
            let (rows, total, label) = match action {
                Action::Callers(_) => (view.callers, view.incoming, "callers"),
                Action::Callees(_) => (view.callees, view.outgoing, "callees"),
                _ => (view.definitions.clone(), view.matches, "definitions"),
            };
            if q.json {
                print_json(&serde_json::json!({"symbol":view.symbol,"total":total,"items":rows}));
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
            }
        }
    }
    Ok(())
}
