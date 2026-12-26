mod learning;
pub(crate) use learning::{ranking_stamp, record_check_evidence};

pub(crate) fn utility_report_json(cwd: Option<&Path>) -> Result<String, String> {
    let project = detect_project(cwd);
    Ok(learning::report_value(&project.id)?.to_string())
}

use crate::{checks::local_dir, open_read_store, short_id, tokens};
use aimem_core::{
    context::inactive,
    db::{Database, Memory},
    graph,
    project::detect_project,
};
use clap::Subcommand;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::Path,
    process::Command,
};

#[derive(Subcommand)]
pub enum Action {
    /// Flag aging facts, opposing statements, stale links, duplicates, confidence, and renames
    Audit {
        #[arg(long, default_value_t = 90)]
        days: u32,
    },
    /// Verify active project memories against code graph, git commits, and feedback confidence
    Verify {
        #[arg(long)]
        json: bool,
    },
    /// Detect exact and near-overlap polarity contradictions across active memories
    Conflicts {
        #[arg(long)]
        json: bool,
    },
    /// Cluster near-duplicate memories and optionally consolidate them non-destructively
    Consolidate {
        #[arg(long)]
        apply: bool,
        #[arg(long, default_value_t = 0.72)]
        threshold: f32,
        #[arg(long)]
        json: bool,
    },
    /// Show decision evolution chain (supersedes/superseded_by, commits, links, votes)
    History {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Bind a memory to a git commit and/or code symbol
    Bind {
        id: String,
        #[arg(long)]
        commit: Option<String>,
        #[arg(long)]
        symbol: Option<String>,
    },
    /// Suggest new durable memories based on recent git changes not yet covered by memory
    Suggest {
        #[arg(long)]
        base: Option<String>,
        #[arg(long)]
        json: bool,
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
    /// Show briefing exposure, test evidence and paired memory outcomes as JSON
    Utility,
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

fn terms(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .flat_map(aimem_core::context::split_camel_and_snake)
        .filter(|s| !aimem_core::text::is_noise_token(s))
        .map(|s| s.to_lowercase())
        .collect()
}

fn focused_lookup(query: &str, definitions: &[String]) -> bool {
    let Some(symbol) = definitions.first().and_then(|d| d.split_whitespace().nth(1)) else {
        return false;
    };
    let words = terms(query);
    let name = terms(symbol);
    let common = words.intersection(&name).count();
    query.trim().eq_ignore_ascii_case(symbol)
        || (common >= 2 && common * 2 >= name.len() && common * 3 >= words.len())
}

fn relevant_memories(query: &str, id: &str) -> (Vec<String>, Vec<String>, Vec<learning::Candidate>) {
    let mut candidates = Vec::new();
    let mut facts = Vec::new();
    let mut bugs = Vec::new();
    let search = open_read_store().and_then(|store| store.task_memories(query, id, 16));
    match search {
        Ok(mut results) => {
            learning::rank(id, &mut results.memories);
            let mut seen = BTreeSet::new();
            for entry in results.memories {
                if !seen.insert(entry.content.to_lowercase()) {
                    continue;
                }
                candidates.push(learning::Candidate::new(&entry));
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
    (facts, bugs, candidates)
}

pub(crate) fn render_task(
    req: &crate::daemon::TaskRequest,
    skip_verify: bool,
    prefetched_changes: Option<Vec<String>>,
) -> Result<crate::daemon::CapturedOutput, String> {
    let query = req.query.as_str();
    let budget = req.budget;
    let base = req.base.as_deref();
    let stats = req.tokens;
    let json = req.json;
    let cwd = req.cwd.as_deref();
    if req.code_only && (req.full || base.is_some()) {
        return Err("code_only conflicts with full and base".into());
    }
    if budget == 0 || query.trim().is_empty() {
        return Err("Expected a query and a positive budget".into());
    }
    let total_start = std::time::Instant::now();
    let tokenizer = (!tokens::is_loaded()).then(|| std::thread::spawn(tiktoken_rs::o200k_base_singleton));
    let project = detect_project(cwd);
    let id = &project.id;
    let root = &project.root_path;
    let ((mut facts, mut bugs, candidates, memory_ms), mut code, (changes, git_ms), code_ms) =
        std::thread::scope(|scope| {
            let memory = (!req.code_only).then(|| scope.spawn(|| {
                let start = std::time::Instant::now();
                let (f, b, candidates) = relevant_memories(query, id);
                (f, b, candidates, start.elapsed().as_millis() as u64)
            }));
            let use_prefetched = base.is_none().then_some(prefetched_changes).flatten();
            let git = (!req.code_only && use_prefetched.is_none()).then(|| {
                scope.spawn(|| {
                    let start = std::time::Instant::now();
                    let res = aimem_core::project::changed_since(root, base, false);
                    res.map(|c| (c, start.elapsed().as_millis() as u64))
                })
            });
            let code_start = std::time::Instant::now();
            let retrieve = if req.code_only { graph::related_definitions } else { graph::related_code };
            let code = if skip_verify && graph::status(id).ok().flatten().is_some() {
                retrieve(root, id, query)
            } else {
                graph::ensure_indexed(root, id).and_then(|_| retrieve(root, id, query))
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
            let memories = match memory {
                Some(worker) => worker.join().map_err(|_| "Memory worker failed")?,
                None => Default::default(),
            };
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
    if !req.code_only && !req.full && base.is_none() && focused_lookup(query, &code.definitions) {
        facts.truncate(1);
        bugs.truncate(1);
        code.tests.truncate(1);
        code.edges.truncate(1);
        changes.retain(|file| code.paths.contains(file) || code.tests.contains(file));
    }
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
    let mut sections = [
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
    let original = tokens::task(&sections, budget);
    let output = learning::prepare(req, id, root, &candidates, &mut sections, original)?;
    let result_count = sections[0].1.len() + sections[3].1.len() + sections[4].1.len();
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

pub fn task(req: &crate::daemon::TaskRequest) -> Result<(), String> {
    let cap = render_task(req, false, None)?;
    cap.emit();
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

pub(crate) fn load_feedback_records(path: &Path) -> Vec<(String, String, bool)> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(|line| serde_json::from_str::<(String, String, bool)>(line).ok())
        .collect()
}

fn load_feedback_totals(pid: &str) -> BTreeMap<String, (u64, u64)> {
    let mut out = BTreeMap::<String, (u64, u64)>::new();
    for (id, _agent, helpful) in load_feedback_records(&local_dir(pid).join("feedback.jsonl")) {
        let slot = out.entry(id).or_default();
        if helpful {
            slot.0 += 1;
        } else {
            slot.1 += 1;
        }
    }
    out
}

fn git_commit_exists_cached(root: &Path, sha: &str, cache: &mut HashMap<String, bool>) -> bool {
    if let Some(&ok) = cache.get(sha) {
        return ok;
    }
    let mut cmd = Command::new("git");
    aimem_core::project::no_window(&mut cmd);
    let ok = cmd
        .current_dir(root)
        .args(["rev-parse", "--verify", "--quiet", &format!("{sha}^{{commit}}")])
        .output()
        .is_ok_and(|o| o.status.success());
    cache.insert(sha.to_string(), ok);
    ok
}

fn memory_confidence(
    m: &Memory,
    stale_ids: &BTreeSet<String>,
    root: &Path,
    votes: (u64, u64),
    now: chrono::DateTime<chrono::Utc>,
    commit_cache: &mut HashMap<String, bool>,
) -> (f32, String, Vec<String>) {
    let pinned = aimem_core::context::tags(m).any(|t| t == "pinned");
    let mut score: f32 = if pinned { 0.90 } else { 0.75 };
    let mut reasons = Vec::new();
    let mut aging = false;
    if !pinned {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&m.updated_at) {
            let days = now.signed_duration_since(dt).num_days();
            if days >= 180 {
                score -= 0.20;
                aging = true;
                reasons.push(format!("aging:{days}d"));
            } else if days >= 90 {
                score -= 0.10;
                aging = true;
                reasons.push(format!("aging:{days}d"));
            }
        }
    }
    let has_stale = stale_ids.contains(&m.id);
    if has_stale {
        score -= 0.25;
        reasons.push("stale_code_link".into());
    } else if !aimem_core::db::extract_code_refs(&m.content, &m.tags).is_empty() {
        score += 0.10;
        reasons.push("code_ref_present".into());
    }
    for tag in aimem_core::context::tags(m) {
        if let Some(sha) = tag.strip_prefix("commit:") {
            if !sha.is_empty() {
                if git_commit_exists_cached(root, sha, commit_cache) {
                    score += 0.05;
                    reasons.push(format!("commit_ok:{sha}"));
                } else {
                    score -= 0.15;
                    reasons.push(format!("commit_missing:{sha}"));
                }
            }
        }
    }
    if votes.0 > 0 {
        score += (votes.0 as f32 * 0.05).min(0.15);
        reasons.push(format!("helpful:{}", votes.0));
    }
    if votes.1 > 0 {
        score -= (votes.1 as f32 * 0.15).min(0.45);
        reasons.push(format!("unhelpful:{}", votes.1));
    }
    score = score.clamp(0.05, 1.0);
    let status = if has_stale {
        "stale"
    } else if score < 0.55 {
        "low_confidence"
    } else if aging {
        "aging"
    } else {
        "ok"
    };
    (score, status.to_string(), reasons)
}

fn find_conflicts_detailed(memories: &[Memory]) -> Vec<serde_json::Value> {
    let active: Vec<(&Memory, bool, BTreeSet<String>, HashSet<String>)> = memories
        .iter()
        .filter(|m| !inactive(m))
        .map(|m| {
            let (neg, terms) = polarity(&m.content);
            let toks = aimem_core::db::content_tokens(&m.content);
            (m, neg, terms, toks)
        })
        .filter(|(_, _, terms, _)| !terms.is_empty())
        .collect();
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    for i in 0..active.len() {
        let (a, neg_a, terms_a, tok_a) = &active[i];
        for (b, neg_b, terms_b, tok_b) in active.iter().skip(i + 1) {
            if neg_a == neg_b {
                continue;
            }
            let exact = terms_a == terms_b;
            let overlap = if exact {
                1.0
            } else {
                aimem_core::db::jaccard_similarity(tok_a, tok_b) as f32
            };
            if exact || overlap >= 0.55 {
                let key = (a.id.clone(), b.id.clone());
                if seen.insert(key) {
                    found.push(serde_json::json!({
                        "a": short_id(&a.id),
                        "a_id": a.id,
                        "b": short_id(&b.id),
                        "b_id": b.id,
                        "reason": if exact { "exact_polarity_conflict" } else { "near_polarity_conflict" },
                        "overlap": if exact { 1.0 } else { (overlap * 100.0).round() / 100.0 },
                        "a_content": display_fact(a),
                        "b_content": display_fact(b),
                    }));
                    if found.len() >= 100 {
                        return found;
                    }
                }
            }
        }
    }
    found
}

fn duplicate_clusters(memories: &[Memory], threshold: f32) -> Vec<Vec<usize>> {
    let active: Vec<(usize, &Memory, HashSet<String>, bool)> = memories
        .iter()
        .enumerate()
        .filter(|(_, m)| !inactive(m))
        .map(|(idx, m)| {
            let (neg, _) = polarity(&m.content);
            (idx, m, aimem_core::db::content_tokens(&m.content), neg)
        })
        .collect();
    let n = active.len();
    let mut visited = vec![false; n];
    let mut clusters = Vec::new();
    let compat = |k1: &str, k2: &str| {
        k1 == k2 || matches!((k1, k2), ("note", "arch") | ("arch", "note"))
    };
    for i in 0..n {
        if visited[i] || active[i].2.len() < 2 {
            continue;
        }
        let mut group = vec![active[i].0];
        visited[i] = true;
        for j in (i + 1)..n {
            if visited[j] || !compat(&active[i].1.kind, &active[j].1.kind) || active[i].3 != active[j].3 {
                continue;
            }
            if aimem_core::db::jaccard_similarity(&active[i].2, &active[j].2) >= threshold as f64 {
                visited[j] = true;
                group.push(active[j].0);
            }
        }
        if group.len() >= 2 {
            clusters.push(group);
        }
    }
    clusters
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
    let stale_ids: BTreeSet<String> = stale.iter().map(|l| l.memory_id.clone()).collect();
    let votes = load_feedback_totals(id);
    let mut low_confidence = Vec::new();
    let mut conf_sum = 0.0f32;
    let mut active_count = 0usize;
    let mut commit_cache = HashMap::new();
    for m in records.iter().filter(|m| !inactive(m)) {
        let v = votes.get(&m.id).copied().unwrap_or((0, 0));
        let (conf, status, reasons) =
            memory_confidence(m, &stale_ids, root, v, now, &mut commit_cache);
        conf_sum += conf;
        active_count += 1;
        if status == "low_confidence" || status == "stale" {
            low_confidence.push(serde_json::json!({"id": short_id(&m.id), "confidence": conf, "status": status, "reasons": reasons}));
        }
    }
    let clusters: Vec<Vec<String>> = duplicate_clusters(&records, 0.72)
        .into_iter()
        .map(|g| g.into_iter().map(|idx| short_id(&records[idx].id).to_string()).collect())
        .collect();
    let avg_confidence = if active_count == 0 {
        1.0
    } else {
        (conf_sum / active_count as f32 * 100.0).round() / 100.0
    };
    println!(
        "{}",
        serde_json::json!({
            "aging": aging,
            "possible_conflicts": conflicts(&records),
            "stale_links": stale,
            "missing_files": missing,
            "renamed": renamed,
            "git_renames": moves,
            "duplicate_clusters": clusters,
            "low_confidence": low_confidence,
            "avg_confidence": avg_confidence
        })
    );
    Ok(())
}

fn verify_memories(db: &Database, root: &Path, id: &str, json: bool) -> Result<(), String> {
    graph::ensure_indexed(root, id).map_err(|e| e.to_string())?;
    let _ = db.verify_project_links(id);
    let records = db
        .list_memories(Some(id), i64::MAX as usize)
        .map_err(|e| e.to_string())?;
    let stale = db.stale_links(Some(id)).map_err(|e| e.to_string())?;
    let stale_ids: BTreeSet<String> = stale.iter().map(|l| l.memory_id.clone()).collect();
    let votes = load_feedback_totals(id);
    let now = chrono::Utc::now();
    let mut commit_cache = HashMap::new();
    let mut items = Vec::new();
    for m in records.iter().filter(|m| !inactive(m)) {
        let v = votes.get(&m.id).copied().unwrap_or((0, 0));
        let (conf, status, reasons) =
            memory_confidence(m, &stale_ids, root, v, now, &mut commit_cache);
        items.push(serde_json::json!({
            "id": short_id(&m.id),
            "full_id": m.id,
            "kind": m.kind,
            "confidence": (conf * 100.0).round() / 100.0,
            "status": status,
            "reasons": reasons,
            "content": display_fact(m),
        }));
    }
    if json {
        println!("{}", serde_json::json!({"project_id": id, "checked": items.len(), "stale_links": stale.len(), "items": items}));
    } else {
        println!("Verified {} active memory entries ({} stale links):", items.len(), stale.len());
        for it in &items {
            println!("  {} [{}] conf={:.2} {}", it["id"].as_str().unwrap_or(""), it["status"].as_str().unwrap_or(""), it["confidence"].as_f64().unwrap_or(0.0), it["content"].as_str().unwrap_or(""));
        }
    }
    Ok(())
}

fn consolidate(
    db: &Database,
    root: &Path,
    id: &str,
    apply: bool,
    threshold: f32,
    json: bool,
) -> Result<(), String> {
    let records = db
        .list_memories(Some(id), i64::MAX as usize)
        .map_err(|e| e.to_string())?;
    let stale_ids: BTreeSet<String> = db
        .stale_links(Some(id))
        .unwrap_or_default()
        .into_iter()
        .map(|l| l.memory_id)
        .collect();
    let votes = load_feedback_totals(id);
    let clusters = duplicate_clusters(&records, threshold.clamp(0.4, 0.99));
    let now = chrono::Utc::now();
    let mut commit_cache = HashMap::new();
    let mut actions = Vec::new();
    for mut cluster in clusters {
        let scores: HashMap<usize, f32> = cluster
            .iter()
            .map(|&idx| {
                let v = votes.get(&records[idx].id).copied().unwrap_or((0, 0));
                let conf =
                    memory_confidence(&records[idx], &stale_ids, root, v, now, &mut commit_cache)
                        .0;
                (idx, conf)
            })
            .collect();
        cluster.sort_by(|&a, &b| {
            scores[&b]
                .partial_cmp(&scores[&a])
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| records[b].updated_at.cmp(&records[a].updated_at))
        });
        let keep_idx = cluster[0];
        let keep = &records[keep_idx];
        let keep_short = short_id(&keep.id).to_string();
        let drop_ids: Vec<String> = cluster[1..].iter().map(|&i| records[i].id.clone()).collect();
        let mut merged_tags: BTreeSet<String> = aimem_core::context::tags(keep).map(str::to_string).collect();
        if apply {
            for &di in &cluster[1..] {
                let d = &records[di];
                for t in aimem_core::context::tags(d) {
                    if !t.starts_with("status:") && !t.starts_with("superseded") {
                        merged_tags.insert(t.to_string());
                    }
                }
                let _ = db.append_tag_by_prefix(&d.id, "status:superseded");
                let _ = db.append_tag_by_prefix(&d.id, &format!("superseded_by:{keep_short}"));
            }
            let joined = merged_tags.into_iter().collect::<Vec<_>>().join(", ");
            if !joined.is_empty() && joined != keep.tags {
                let _ = db.update_memory_by_prefix(&keep.id, None, None, Some(&joined));
            }
        }
        actions.push(serde_json::json!({
            "keep": keep_short,
            "keep_id": keep.id,
            "keep_content": display_fact(keep),
            "supersede": drop_ids.iter().map(|s| short_id(s)).collect::<Vec<_>>(),
            "applied": apply,
        }));
    }
    if apply && !actions.is_empty() {
        crate::refresh_mirror_if_configured(db);
    }
    if json {
        println!("{}", serde_json::json!({"project_id": id, "applied": apply, "clusters": actions}));
    } else if actions.is_empty() {
        println!("No duplicate clusters found (threshold={threshold:.2}).");
    } else {
        println!("Found {} duplicate cluster(s) (applied={apply}):", actions.len());
        for a in &actions {
            println!("  keep {} <- supersede {:?}", a["keep"].as_str().unwrap_or(""), a["supersede"]);
        }
    }
    Ok(())
}

fn memory_history(db: &Database, id: &str, prefix: &str, json: bool) -> Result<(), String> {
    let entry = db
        .get_memory_by_prefix(prefix)
        .map_err(|e| e.to_string())?
        .filter(|m| m.project_id == id)
        .ok_or("Unknown project memory")?;
    let all = db
        .list_memories(Some(id), i64::MAX as usize)
        .map_err(|e| e.to_string())?;
    let short = short_id(&entry.id).to_string();
    let mut supersedes = Vec::new();
    let mut superseded_by = Vec::new();
    let mut commits = Vec::new();
    let mut symbols = Vec::new();
    for tag in aimem_core::context::tags(&entry) {
        if let Some(s) = tag.strip_prefix("supersedes:") {
            supersedes.push(s.to_string());
        } else if let Some(s) = tag.strip_prefix("superseded_by:") {
            superseded_by.push(s.to_string());
        } else if let Some(c) = tag.strip_prefix("commit:") {
            commits.push(c.to_string());
        } else if let Some(sym) = tag.strip_prefix("symbol:") {
            symbols.push(sym.to_string());
        }
    }
    for other in &all {
        if other.id == entry.id {
            continue;
        }
        for tag in aimem_core::context::tags(other) {
            if let Some(s) = tag.strip_prefix("superseded_by:") {
                if s == short || entry.id.starts_with(s) {
                    let os = short_id(&other.id).to_string();
                    if !supersedes.contains(&os) {
                        supersedes.push(os);
                    }
                }
            }
        }
    }
    let votes = load_feedback_totals(id).get(&entry.id).copied().unwrap_or((0, 0));
    let payload = serde_json::json!({
        "id": short,
        "full_id": entry.id,
        "kind": entry.kind,
        "created_at": entry.created_at,
        "updated_at": entry.updated_at,
        "inactive": inactive(&entry),
        "content": entry.content,
        "tags": entry.tags,
        "supersedes": supersedes,
        "superseded_by": superseded_by,
        "commits": commits,
        "symbols": symbols,
        "votes": {"helpful": votes.0, "unhelpful": votes.1},
    });
    if json {
        println!("{payload}");
    } else {
        println!("[{}#{short}] {} (created {}, updated {})", entry.kind, entry.content, entry.created_at, entry.updated_at);
        if !supersedes.is_empty() {
            println!("  supersedes: {}", supersedes.join(", "));
        }
        if !superseded_by.is_empty() {
            println!("  superseded_by: {}", superseded_by.join(", "));
        }
        if !commits.is_empty() {
            println!("  commits: {}", commits.join(", "));
        }
        if !symbols.is_empty() {
            println!("  symbols: {}", symbols.join(", "));
        }
        println!("  votes: helpful={}, unhelpful={}", votes.0, votes.1);
    }
    Ok(())
}

fn suggest_memories(db: &Database, root: &Path, id: &str, base: Option<&str>, json: bool) -> Result<(), String> {
    let changed = aimem_core::project::changed_since(root, base, true).map_err(|e| e.to_string())?;
    let existing = db.list_memories(Some(id), i64::MAX as usize).unwrap_or_default();
    let existing_tokens: Vec<HashSet<String>> = existing
        .iter()
        .filter(|m| !inactive(m))
        .map(|m| aimem_core::db::content_tokens(&m.content))
        .collect();
    let mut suggestions = Vec::new();
    let covered = |text: &str| {
        let t = aimem_core::db::content_tokens(text);
        existing_tokens
            .iter()
            .any(|e| aimem_core::db::jaccard_similarity(&t, e) >= 0.50)
    };
    if !changed.is_empty() {
        let _ = graph::ensure_indexed(root, id);
        if let Ok(diff) = graph::diff_from(root, id, None, 10, base) {
            if !diff.external_callers.is_empty() {
                let sample_files: Vec<String> = diff.changed_files.iter().take(3).cloned().collect();
                let msg = format!(
                    "Changed {} affects external callers ({}); keep compatibility verified.",
                    sample_files.join(", "),
                    diff.external_callers.len()
                );
                if !covered(&msg) {
                    suggestions.push(serde_json::json!({"kind": "arch", "content": msg, "command": format!("aimem add \"{msg}\" --kind arch")}));
                }
            }
            if !diff.changed_files.is_empty() {
                let top_file = &diff.changed_files[0];
                let msg = format!("Recent update touched {} ({} changed files in batch).", top_file, diff.changed_files.len());
                if !covered(&msg) {
                    suggestions.push(serde_json::json!({"kind": "note", "content": msg, "command": format!("aimem add \"{msg}\" --kind note")}));
                }
            }
        }
    }
    if json {
        println!("{}", serde_json::json!({"project_id": id, "changed_files": changed.len(), "suggestions": suggestions}));
    } else if suggestions.is_empty() {
        println!("No new memory suggestions for current changes.");
    } else {
        println!("Suggested memories ({}):", suggestions.len());
        for s in &suggestions {
            println!("  [{}] {}", s["kind"].as_str().unwrap_or("note"), s["content"].as_str().unwrap_or(""));
        }
    }
    Ok(())
}

pub fn memory(action: Action) -> Result<(), String> {
    let project = detect_project(None);
    let pid = &project.id;
    let dir = local_dir(pid);
    let path = dir.join("feedback.jsonl");
    if matches!(action, Action::Utility) {
        return learning::report(pid);
    }
    if matches!(action, Action::Stats) {
        let mut totals = BTreeMap::<String, BTreeMap<String, [u64; 2]>>::new();
        for (id, agent, helpful) in load_feedback_records(&path) {
            totals.entry(id).or_default().entry(agent).or_default()[usize::from(!helpful)] += 1;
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
        Action::Verify { json } => return verify_memories(&db, &project.root_path, pid, *json),
        Action::Conflicts { json } => {
            let records = db.list_memories(Some(pid), i64::MAX as usize).map_err(|e| e.to_string())?;
            let found = find_conflicts_detailed(&records);
            if *json {
                println!("{}", serde_json::json!({"project_id": pid, "conflicts": found}));
            } else if found.is_empty() {
                println!("No contradictions detected.");
            } else {
                println!("Possible contradictions ({}):", found.len());
                for c in &found {
                    println!("  {} <-> {} [{}]: {} | {}", c["a"].as_str().unwrap_or(""), c["b"].as_str().unwrap_or(""), c["reason"].as_str().unwrap_or(""), c["a_content"].as_str().unwrap_or(""), c["b_content"].as_str().unwrap_or(""));
                }
            }
            return Ok(());
        }
        Action::Consolidate {
            apply,
            threshold,
            json,
        } => return consolidate(&db, &project.root_path, pid, *apply, *threshold, *json),
        Action::History { id, json } => return memory_history(&db, pid, id, *json),
        Action::Suggest { base, json } => return suggest_memories(&db, &project.root_path, pid, base.as_deref(), *json),
        Action::Bind { id, .. } | Action::LinkTest { id, .. } | Action::Feedback { id, .. } => id,
        Action::Utility | Action::Stats => unreachable!(),
    };
    let entry = db
        .get_memory_by_prefix(prefix)
        .map_err(|e| e.to_string())?
        .filter(|m| m.project_id == *pid)
        .ok_or("Unknown project memory")?;
    match action {
        Action::Bind { commit, symbol, .. } => {
            let mut added = Vec::new();
            let target_commit = match commit.as_deref() {
                Some(c) => Some(c.trim().to_string()),
                None if symbol.is_none() => aimem_core::project::git_head_rev(&project.root_path)
                    .map(|h| h.chars().take(12).collect()),
                None => None,
            };
            if let Some(sha) = target_commit {
                if !git_commit_exists_cached(&project.root_path, &sha, &mut HashMap::new()) {
                    return Err(format!("Git commit not found: {sha}"));
                }
                let tag = format!("commit:{sha}");
                db.append_tag_by_prefix(&entry.id, &tag).map_err(|e| e.to_string())?;
                added.push(tag);
            }
            if let Some(sym) = symbol.as_deref() {
                let sym = sym.trim();
                if sym.is_empty() {
                    return Err("Symbol cannot be empty".into());
                }
                let tag = format!("symbol:{sym}");
                db.append_tag_by_prefix(&entry.id, &tag).map_err(|e| e.to_string())?;
                added.push(tag);
            }
            crate::refresh_mirror_if_configured(&db);
            println!("Bound {} -> {}", short_id(&entry.id), added.join(", "));
        }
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
