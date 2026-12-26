use crate::{checks::local_dir, open_read_store, short_id, tokens};
use aimem_core::{
    context::inactive,
    db::{Database, Memory, SearchOptions},
    graph,
    project::detect_project,
};
use clap::Subcommand;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    process::Command,
};

#[derive(Subcommand)]
pub enum Action {
    /// Flag aging facts, opposing statements, stale links and file renames
    Audit {
        #[arg(long, default_value_t = 90)]
        days: u32,
    },
    /// Attach an existing regression test file to a bug (including resolved bugs)
    LinkTest { id: String, file: String },
    /// Record explicit agent feedback locally
    Feedback {
        id: String,
        #[arg(long)]
        agent: String,
        #[arg(
            long,
            conflicts_with = "unhelpful",
            required_unless_present = "unhelpful"
        )]
        helpful: bool,
        #[arg(long)]
        unhelpful: bool,
    },
    /// Aggregate helpful and unhelpful votes per agent and memory
    Stats,
}

fn display_fact(m: &Memory) -> String {
    let flat = m.content.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut snippet: String = flat.chars().take(225).collect();
    if snippet.len() < flat.len() {
        snippet.push('…')
    }
    format!("[{}#{}] {}", m.kind, short_id(&m.id), snippet)
}

fn relevant_memories(query: &str, id: &str) -> (Vec<String>, Vec<String>) {
    let mut facts = Vec::new();
    let mut bugs = Vec::new();
    let search = open_read_store().and_then(|store| {
        store.search_memories_with_options(
            query,
            Some(id),
            16,
            &SearchOptions {
                include_inactive: true,
                ..Default::default()
            },
        )
    });
    match search {
        Ok(results) => {
            let mut seen = BTreeSet::new();
            for entry in results.memories {
                if !seen.insert(entry.content.to_lowercase()) {
                    continue;
                }
                if entry.kind == "bug" && bugs.len() < 2 {
                    let state = if inactive(&entry) { " [inactive]" } else { "" };
                    bugs.push(format!("{}{state}", display_fact(&entry)))
                } else if entry.kind != "bug" && !inactive(&entry) && facts.len() < 3 {
                    facts.push(display_fact(&entry))
                }
            }
        }
        Err(error) => facts.push(format!("Unavailable: {error}")),
    }
    (facts, bugs)
}

pub(crate) fn render_task(
    query: &str,
    budget: usize,
    base: Option<&str>,
    stats: bool,
    json: bool,
    cwd: Option<&Path>,
    skip_verify: bool,
    prefetched_changes: Option<Vec<String>>,
) -> Result<crate::daemon::CapturedOutput, String> {
    if budget == 0 || query.trim().is_empty() {
        return Err("Expected a query and a positive budget".into());
    }
    let total_start = std::time::Instant::now();
    let tokenizer = (!tokens::is_loaded()).then(|| std::thread::spawn(tiktoken_rs::o200k_base_singleton));
    let project = detect_project(cwd);
    let id = &project.id;
    let root = &project.root_path;
    let ((facts, bugs, memory_ms), mut code, (changes, git_ms), code_ms) =
        std::thread::scope(|scope| {
            let memory = scope.spawn(|| {
                let start = std::time::Instant::now();
                let (f, b) = relevant_memories(query, id);
                (f, b, start.elapsed().as_millis() as u64)
            });
            let use_prefetched = base.is_none().then_some(prefetched_changes).flatten();
            let git = use_prefetched.is_none().then(|| {
                scope.spawn(|| {
                    let start = std::time::Instant::now();
                    let res = aimem_core::project::changed_since(root, base, false);
                    res.map(|c| (c, start.elapsed().as_millis() as u64))
                })
            });
            let code_start = std::time::Instant::now();
            let code = if skip_verify && graph::status(id).ok().flatten().is_some() {
                graph::related_code(root, id, query)
            } else {
                graph::ensure_indexed(root, id).and_then(|_| graph::related_code(root, id, query))
            };
            let code_ms = code_start.elapsed().as_millis() as u64;
            let changes = match (git, use_prefetched) {
                (Some(worker), _) => worker
                    .join()
                    .map_err(|_| "Git worker failed")?
                    .map_err(|e| e.to_string())?,
                (None, Some(files)) => (files, 0),
                (None, None) => (Vec::new(), 0),
            };
            let memories = memory.join().map_err(|_| "Memory worker failed")?;
            Ok::<_, String>((
                memories,
                code.unwrap_or_else(|error| graph::RelatedCode {
                    definitions: vec![format!("Index unavailable: {error}")],
                    ..Default::default()
                }),
                changes,
                code_ms,
            ))
        })?;
    let mut changes = changes;
    changes.sort_by_key(|file| !(code.paths.contains(file) || code.tests.contains(file)));
    if changes.len() > 5 {
        let omitted = changes.len() - 5;
        changes.truncate(5);
        changes.push(format!("+{omitted} more"));
    }
    let mut seen = BTreeSet::new();
    code.edges.retain(|edge| seen.insert(edge.clone()));
    let mut paths: Vec<String> = code.paths.into_iter().collect();
    paths.sort();
    let result_count = code.definitions.len() + facts.len() + bugs.len();
    let sections = [
        ("Code", code.definitions),
        ("Tests", code.tests),
        ("Dependencies", code.edges),
        ("Memory", facts),
        ("Bugs", bugs),
        ("Git", changes),
    ];
    let format_start = std::time::Instant::now();
    if let Some(worker) = tokenizer {
        worker.join().map_err(|_| "Tokenizer failed")?;
        tokens::mark_loaded();
    }
    let output = tokens::task(&sections, budget);
    let format_ms = format_start.elapsed().as_millis() as u64;
    let mut stderr = String::new();
    let stdout = if json {
        let tok = tokens::count(&output);
        if stats {
            stderr = format!("o200k_base: {tok} tokens\n");
        }
        let payload = serde_json::json!({
            "query": query,
            "project_id": id,
            "budget": budget,
            "tokens": tok,
            "timings_ms": {
                "total": total_start.elapsed().as_millis() as u64,
                "memory": memory_ms,
                "code": code_ms,
                "git": git_ms,
                "format": format_ms,
            },
            "code": sections[0].1,
            "paths": paths,
            "tests": sections[1].1,
            "dependencies": sections[2].1,
            "memories": sections[3].1,
            "bugs": sections[4].1,
            "git": sections[5].1,
            "rendered": output,
        });
        format!("{}\n", serde_json::to_string(&payload).unwrap())
    } else {
        if stats {
            stderr = format!("o200k_base: {} tokens\n", tokens::count(&output));
        }
        output
    };
    Ok(crate::daemon::CapturedOutput {
        stdout,
        stderr,
        result_count: Some(result_count),
        project_id: Some(id.to_string()),
        tokens_exact: true,
    })
}

pub fn task(
    query: &str,
    budget: usize,
    base: Option<&str>,
    stats: bool,
    json: bool,
    cwd: Option<&Path>,
) -> Result<(), String> {
    let cap = render_task(query, budget, base, stats, json, cwd, false, None)?;
    if let Some(ref pid) = cap.project_id {
        crate::stats::set_project(pid);
    }
    if let Some(count) = cap.result_count {
        crate::stats::record_results(count);
    }
    if !cap.stderr.is_empty() {
        eprint!("{}", cap.stderr);
    }
    crate::stats::emit_stdout(&cap.stdout);
    Ok(())
}

fn polarity(content: &str) -> (bool, BTreeSet<String>) {
    let mut negative = false;
    let mut terms = BTreeSet::new();
    for word in content
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '_')
    {
        match word {
            "not" | "never" | "no" | "не" | "нельзя" | "запрещено" | "disabled" | "false"
            | "forbidden" => negative = true,
            "" | "is" | "do" | "use" | "must" | "enabled" | "true" | "allowed" | "можно"
            | "разрешено" => (),
            _ => {
                terms.insert(word.to_string());
            }
        }
    }
    (negative, terms)
}

fn conflicts(memories: &[Memory]) -> Vec<(String, String)> {
    let mut groups = BTreeMap::<_, [Vec<String>; 2]>::new();
    for m in memories.iter().filter(|m| !inactive(m)) {
        let (negative, key) = polarity(&m.content);
        if key.is_empty() {
            continue;
        }
        groups.entry(key).or_default()[negative as usize].push(m.id.clone());
    }
    groups
        .values()
        .flat_map(|group| {
            group[0]
                .iter()
                .flat_map(|a| group[1].iter().map(move |b| (a.clone(), b.clone())))
        })
        .take(100)
        .collect()
}

fn renames(root: &Path) -> BTreeMap<String, String> {
    let mut moves = BTreeMap::new();
    for args in [
        vec![
            "log",
            "-100",
            "--format=",
            "--name-status",
            "--diff-filter=R",
            "-M",
            "-z",
        ],
        vec![
            "diff",
            "HEAD",
            "--name-status",
            "--diff-filter=R",
            "-M",
            "-z",
        ],
    ] {
        let mut cmd = Command::new("git");
        aimem_core::project::no_window(&mut cmd);
        let Ok(out) = cmd.current_dir(root).args(args).output() else {
            continue;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let fields: Vec<_> = text.split('\0').filter(|s| !s.trim().is_empty()).collect();
        for triple in fields.as_chunks::<3>().0 {
            if triple[0].trim().starts_with('R') {
                moves
                    .entry(triple[1].into())
                    .or_insert_with(|| triple[2].to_owned());
            }
        }
    }
    moves
}

fn audit(db: &Database, root: &Path, id: &str, days: u32) -> Result<(), String> {
    graph::ensure_indexed(root, id).map_err(|e| e.to_string())?;
    let state = graph::verify(root, id).map_err(|e| e.to_string())?;
    if !state.fresh {
        return Err("Cannot verify facts against incomplete index".into());
    }
    db.verify_project_links(id).map_err(|e| e.to_string())?;
    let records = db
        .list_memories(Some(id), i64::MAX as usize)
        .map_err(|e| e.to_string())?;
    let now = chrono::Utc::now();
    let aging: Vec<_> = records
        .iter()
        .filter(|m| {
            !inactive(m)
                && !aimem_core::context::tags(m).any(|t| t == "pinned")
                && chrono::DateTime::parse_from_rfc3339(&m.updated_at)
                    .is_ok_and(|d| now.signed_duration_since(d).num_days() >= i64::from(days))
        })
        .map(|m| &m.id)
        .collect();
    let moves = renames(root);
    let mut missing = Vec::new();
    let mut renamed = Vec::new();
    for m in &records {
        for tag in aimem_core::context::tags(m) {
            let Some(file) = tag
                .strip_prefix("regression:")
                .or_else(|| tag.strip_prefix("scope:"))
            else {
                continue;
            };
            if Path::new(file).is_absolute()
                || file.split(['/', '\\']).any(|part| part == "..")
                || root.join(file).is_file()
            {
                continue;
            }
            let mut current = file;
            for _ in 0..100 {
                let Some(next) = moves.get(current) else {
                    break;
                };
                current = next;
            }
            if current != file && root.join(current).is_file() {
                renamed.push((&m.id, file, current))
            } else {
                missing.push((&m.id, file))
            }
        }
    }
    let stale = db.stale_links(Some(id)).map_err(|e| e.to_string())?;
    println!(
        "{}",
        serde_json::json!({"aging":aging,"possible_conflicts":conflicts(&records),"stale_links":stale,"missing_files":missing,"renamed":renamed,"git_renames":moves})
    );
    Ok(())
}

pub fn memory(action: Action) -> Result<(), String> {
    let project = detect_project(None);
    let pid = &project.id;
    let dir = local_dir(pid);
    let path = dir.join("feedback.jsonl");
    if matches!(action, Action::Stats) {
        let mut totals = BTreeMap::<String, BTreeMap<String, [u64; 2]>>::new();
        if path.exists() {
            for line in fs::read_to_string(path).map_err(|e| e.to_string())?.lines() {
                let (id, agent, helpful): (String, String, bool) =
                    serde_json::from_str(line).map_err(|e| e.to_string())?;
                totals.entry(id).or_default().entry(agent).or_default()[usize::from(!helpful)] += 1;
            }
        }
        println!(
            "{}",
            serde_json::json!({"columns":["helpful","unhelpful"],"votes":totals})
        );
        return Ok(());
    }
    let db = Database::open_default().map_err(|e| e.to_string())?;
    let prefix = match &action {
        Action::Audit { days } => return audit(&db, &project.root_path, pid, *days),
        Action::LinkTest { id, .. } | Action::Feedback { id, .. } => id,
        Action::Stats => unreachable!(),
    };
    let entry = db
        .get_memory_by_prefix(prefix)
        .map_err(|e| e.to_string())?
        .filter(|m| m.project_id == *pid)
        .ok_or("Unknown project memory")?;
    match action {
        Action::LinkTest { file, .. } => {
            let file = file.replace('\\', "/");
            let root = project
                .root_path
                .canonicalize()
                .map_err(|e| e.to_string())?;
            let target = root.join(&file).canonicalize().map_err(|e| e.to_string())?;
            if entry.kind != "bug"
                || !target.starts_with(&root)
                || !target.is_file()
                || Path::new(&file).is_absolute()
                || file.split('/').any(|p| matches!(p, "" | "." | ".."))
                || file.contains(',')
                || file.contains(char::is_whitespace)
                || !(file.contains("test") || file.contains("spec"))
            {
                return Err(
                    "Expected a project bug and relative test path without spaces or commas".into(),
                );
            }
            db.append_tag_by_prefix(&entry.id, &format!("regression:{file}"))
                .map_err(|e| e.to_string())?;
            crate::refresh_mirror_if_configured(&db);
            println!("Linked {} to {file}", entry.id);
        }
        Action::Feedback { agent, helpful, .. } => {
            if agent.trim().is_empty() {
                return Err("Agent required".into());
            }
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            crate::checks::append_event(&path, &(&entry.id, agent, helpful))?;
            println!("Recorded feedback");
        }
        _ => unreachable!(),
    }
    Ok(())
}
