use aimem_core::{
    db::data_dir,
    graph,
    project::{changed_since, detect_project, git_head_rev},
};
use clap::Subcommand;
mod regressions;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Subcommand)]
pub enum Action {
    /// Detect project stacks and runnable verification commands without executing them
    Detect {
        #[arg(long)]
        json: bool,
    },
    /// Execute supported project suites in parallel
    Run {
        #[arg(
            long,
            required_unless_present = "affected",
            conflicts_with = "affected"
        )]
        all: bool,
        #[arg(long)]
        affected: bool,
        #[arg(long, requires = "affected")]
        base: Option<String>,
        #[arg(long, default_value_t = 2)]
        jobs: usize,
        /// Separate regression evidence for different runtimes or CI configurations
        #[arg(long)]
        environment: Option<String>,
        /// Link this run as check evidence for the given task briefing session
        #[arg(long)]
        session: Option<String>,
    },
    /// Watch an exact test case and detect a verified failure returning after a fix
    Regressions {
        #[command(flatten)]
        options: regressions::Options,
    },
    /// Diagnose failures from the latest check run or a log file against project memory
    Diagnose {
        #[arg(long)]
        log: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Compare latest check run against the previous run (newly failing / newly fixed)
    Diff {
        #[arg(long)]
        json: bool,
    },
    History {
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    Failures,
}

#[derive(Subcommand)]
pub enum Release {
    /// Require a successful full run against this exact clean working tree
    Readiness {
        #[arg(long)]
        base: Option<String>,
        /// Print full readiness report and exit 0 even if local_ready is false
        #[arg(long)]
        advisory: bool,
    },
}

#[derive(Clone, Debug)]
struct Suite {
    dir: PathBuf,
    program: String,
    args: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug)]
struct Outcome {
    name: String,
    ok: bool,
    errors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    observations: Vec<regressions::Observation>,
}

#[derive(Serialize, Deserialize, Debug)]
struct Run {
    date: String,
    head: String,
    fingerprint: String,
    all: bool,
    stable: bool,
    results: Vec<Outcome>,
}

pub(crate) fn local_dir(id: &str) -> PathBuf {
    data_dir()
        .join("reports")
        .join(format!("{:x}", Sha256::digest(id.as_bytes())))
}

pub(crate) fn append_event(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    file.lock().map_err(|e| e.to_string())?;
    let line = serde_json::to_string(value).map_err(|e| e.to_string())?;
    writeln!(file, "{line}").map_err(|e| e.to_string())
}

pub(crate) fn fingerprint(root: &Path) -> Result<(String, Vec<String>), String> {
    let paths = changed_since(root, None, false).map_err(|e| e.to_string())?;
    let fp = fingerprint_paths(root, &paths)?;
    Ok((fp, paths))
}

fn fingerprint_paths(root: &Path, paths: &[String]) -> Result<String, String> {
    let canonical_root = root.canonicalize().map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    hash.update(git_head_rev(&canonical_root).ok_or("Checks require a Git commit")?);
    let mut buffer = vec![0u8; 65_536];
    for path in paths {
        hash.update((path.len() as u64).to_le_bytes());
        hash.update(path.as_bytes());
        let target = canonical_root.join(path);
        if !target.try_exists().map_err(|e| e.to_string())? {
            hash.update([0]);
            continue;
        }
        hash.update([1]);
        let resolved = target.canonicalize().map_err(|e| e.to_string())?;
        if !resolved.starts_with(&canonical_root) || !resolved.is_file() {
            return Err(format!("Unsupported changed path: {path}"));
        }
        let mut file = fs::File::open(resolved).map_err(|e| e.to_string())?;
        hash.update(
            file.metadata()
                .map_err(|e| e.to_string())?
                .len()
                .to_le_bytes(),
        );
        loop {
            let count = file.read(&mut buffer).map_err(|e| e.to_string())?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn venv_tool(root: &Path, name: &str) -> Option<PathBuf> {
    let rel = if cfg!(windows) {
        format!(".venv/Scripts/{name}.exe")
    } else {
        format!(".venv/bin/{name}")
    };
    let p = root.join(rel);
    p.is_file().then_some(p)
}

fn redact_and_clip_line(line: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    if ["token", "password", "secret", "authorization", "api_key"]
        .iter()
        .any(|key| lower.contains(key))
    {
        return None;
    }
    Some(aimem_core::text::truncate_chars(line, 240))
}

fn suites(root: &Path, changed: Option<&[String]>) -> Result<Vec<Suite>, String> {
    let mut plans = Vec::new();
    let mut dirs = vec![PathBuf::new()];
    for entry in fs::read_dir(root).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.')
            || matches!(
                name.to_str(),
                Some("target" | "node_modules" | "dist" | "vendor")
            )
        {
            continue;
        }
        if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            dirs.push(name.into())
        }
    }
    dirs.sort();
    let workspace = root.join("Cargo.toml").is_file()
        && fs::read_to_string(root.join("Cargo.toml"))
            .unwrap_or_default()
            .lines()
            .any(|l| l.trim() == "[workspace]");
    for dir in dirs {
        let here = root.join(&dir);
        let mut add = |program: &str, args: &[&str]| {
            plans.push(Suite {
                dir: dir.clone(),
                program: program.into(),
                args: args.iter().map(|s| s.to_string()).collect(),
            })
        };
        if here.join("Cargo.toml").is_file() && (dir.as_os_str().is_empty() || !workspace) {
            let scoped_crates: Option<Vec<String>> = changed.and_then(|paths| {
                if !workspace || paths.is_empty() {
                    return None;
                }
                let mut crates = std::collections::BTreeSet::new();
                for p in paths {
                    let norm = p.replace('\\', "/");
                    if !norm.ends_with(".rs") {
                        return None;
                    }
                    let rest = norm.strip_prefix("crates/")?;
                    let crate_dir = rest.split('/').next()?;
                    let manifest = root.join("crates").join(crate_dir).join("Cargo.toml");
                    if !manifest.is_file() {
                        return None;
                    }
                    let text = fs::read_to_string(manifest).unwrap_or_default();
                    let name = text
                        .lines()
                        .find_map(|l| {
                            let t = l.trim();
                            t.strip_prefix("name = ")
                                .map(|v| v.trim().trim_matches('"').to_string())
                        })?;
                    crates.insert(name);
                }
                (!crates.is_empty()).then(|| crates.into_iter().collect())
            });
            if let Some(crates) = scoped_crates {
                for pkg in &crates {
                    add("cargo", &["test", "-p", pkg.as_str()]);
                }
            } else {
                add("cargo", &["test", "--workspace"]);
                add("cargo", &["clippy", "--workspace", "--all-targets"]);
                add("cargo", &["build", "--workspace"]);
            }
        }
        if here.join("go.mod").is_file() {
            add("go", &["test", "./..."]);
        }
        let package = here.join("package.json");
        if package.is_file() {
            let manifest: serde_json::Value =
                serde_json::from_slice(&fs::read(package).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            let pm = if here.join("pnpm-lock.yaml").is_file() || root.join("pnpm-lock.yaml").is_file() {
                if cfg!(windows) { "pnpm.cmd" } else { "pnpm" }
            } else if here.join("yarn.lock").is_file() || root.join("yarn.lock").is_file() {
                if cfg!(windows) { "yarn.cmd" } else { "yarn" }
            } else if cfg!(windows) {
                "npm.cmd"
            } else {
                "npm"
            };
            for script in ["lint", "typecheck", "test", "build"] {
                let Some(command) = manifest["scripts"][script].as_str() else {
                    continue;
                };
                let mut args = vec!["run", script];
                if script == "test" && command.contains("vitest") && !command.contains(" run") {
                    args.extend(["--", "--run"])
                }
                add(pm, &args);
            }
        }
        let pyproject = fs::read_to_string(here.join("pyproject.toml")).unwrap_or_default();
        if here.join("uv.lock").is_file() {
            add("uv", &["lock", "--check", "--offline"]);
        }
        if pyproject.contains("[tool.ruff") || here.join("ruff.toml").exists() {
            let ruff = venv_tool(root, "ruff");
            add(
                ruff.as_deref().and_then(|p| p.to_str()).unwrap_or("ruff"),
                &["check", "."],
            );
        }
        if pyproject.contains("[tool.mypy") || here.join("mypy.ini").exists() {
            let mypy = venv_tool(root, "mypy");
            add(
                mypy.as_deref().and_then(|p| p.to_str()).unwrap_or("mypy"),
                &["."],
            );
        }
        if here.join("pytest.ini").exists()
            || pyproject.contains("[tool.pytest")
            || here.join("tests").is_dir() && here.join("pyproject.toml").exists()
        {
            let python = venv_tool(root, "python");
            let program = match python {
                Some(ref p) => p.to_str().ok_or("Invalid venv path")?,
                None => "python",
            };
            add(program, &["-m", "pytest", "-q"])
        }
    }
    if let Some(paths) = changed {
        // A shared or unclassified file can affect any suite.
        if !paths.is_empty()
            && paths.iter().all(|p| {
                plans
                    .iter()
                    .any(|s| !s.dir.as_os_str().is_empty() && Path::new(p).starts_with(&s.dir))
            })
        {
            plans.retain(|s| {
                s.dir.as_os_str().is_empty()
                    || paths.iter().any(|p| Path::new(p).starts_with(&s.dir))
            });
        }
    }
    if plans.is_empty() {
        return Err("No matching Cargo, npm, Go or pytest suites".into());
    }
    Ok(plans)
}

fn execute(root: &Path, suite: &Suite, watches: &[regressions::Watch]) -> Outcome {
    let program = Path::new(&suite.program)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let name = format!("{} {program} {}", suite.dir.display(), suite.args.join(" "))
        .trim()
        .to_owned();
    eprintln!("Running {name}");
    let mut cmd = Command::new(&suite.program);
    aimem_core::project::no_window(&mut cmd);
    cmd.args(&suite.args);
    if !watches.is_empty() && suite.args.starts_with(&["-m".into(), "pytest".into()]) {
        cmd.args(["-vv", "--no-header", "--color=no"]);
    }
    let result = cmd
        .current_dir(root.join(&suite.dir))
        .env("CI", "true")
        .output();
    let observations = result.as_ref().map(|output| {
        if watches.is_empty() { return Vec::new(); }
        regressions::observe(watches, &name, &String::from_utf8_lossy(&output.stdout), output.status.success())
    }).unwrap_or_default();
    let mut errors = Vec::new();
    let ok = match result {
        Err(e) => {
            errors.push(e.to_string());
            false
        }
        Ok(output) if output.status.success() => true,
        Ok(output) => {
            let text = format!(
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            for line in text.lines().map(str::trim).filter(|s| {
                s.starts_with("FAILED ")
                    || s.starts_with("error")
                    || s.starts_with("FAIL ")
                    || s.contains("Error:")
                    || s.contains("error TS")
            }) {
                let Some(summary) = redact_and_clip_line(line) else {
                    continue;
                };
                if !errors.contains(&summary) {
                    errors.push(summary)
                }
                if errors.len() >= 12 {
                    break;
                }
            }
            if errors.is_empty() {
                errors.push(format!("Exit {}", output.status))
            }
            false
        }
    };
    Outcome { name, ok, errors, observations }
}

fn history(id: &str) -> Result<Vec<Run>, String> {
    let path = local_dir(id).join("checks.jsonl");
    if !path.exists() {
        return Ok(vec![]);
    }
    fs::read_to_string(path)
        .map_err(|e| e.to_string())?
        .lines()
        .rev()
        .map(|line| serde_json::from_str(line).map_err(|e| e.to_string()))
        .collect()
}

fn failures(run: &Run) {
    let mut groups = BTreeMap::new();
    for result in &run.results {
        for message in &result.errors {
            groups
                .entry(message)
                .or_insert_with(Vec::new)
                .push(&result.name)
        }
    }
    println!(
        "{}",
        serde_json::json!({"failures":groups,"stable":run.stable})
    );
}

fn classify_error_line(line: &str) -> &'static str {
    let lower = line.to_ascii_lowercase();
    if lower.contains("error[e") || lower.contains("syntaxerror") || lower.contains("cannot compile") || lower.contains("could not compile") {
        "compile"
    } else if lower.contains("error ts") || lower.contains("typeerror") || lower.contains("incompatible types") || lower.contains("mypy") {
        "type"
    } else if lower.contains("ruff") || lower.contains("eslint") || lower.contains("clippy") || lower.contains("lint") {
        "lint"
    } else if lower.contains("modulenotfounderror") || lower.contains("cannot find module") || lower.contains("unresolved import") || lower.contains("missing dependency") {
        "dependency"
    } else if lower.contains("failed ") || lower.contains("assertionerror") || lower.contains("panicked at") || lower.contains("fail ") {
        "test"
    } else {
        "runtime"
    }
}

fn extract_file_locs(text: &str) -> Vec<String> {
    let mut locs = Vec::new();
    for tok in text.split_whitespace() {
        let clean = tok.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | ';' | '\'' | '"' | '[' | ']'));
        if clean.contains("://") {
            continue;
        }
        let mut parts = clean.split(':');
        let Some(file) = parts.next() else { continue };
        let Some(line) = parts.next() else { continue };
        if line.chars().all(|c| c.is_ascii_digit())
            && !line.is_empty()
            && (file.contains('/') || file.contains('\\') || file.ends_with(".rs") || file.ends_with(".py") || file.ends_with(".ts") || file.ends_with(".tsx") || file.ends_with(".js") || file.ends_with(".go"))
        {
            let loc = format!("{}:{line}", file.replace('\\', "/"));
            if !locs.contains(&loc) {
                locs.push(loc);
                if locs.len() >= 12 {
                    break;
                }
            }
        }
    }
    locs
}

fn module_of_path(path: &str) -> String {
    aimem_core::graph::module_key(path)
}

fn run_diagnose(root: &Path, id: &str, log_path: Option<&Path>, json: bool) -> Result<(), String> {
    let error_lines: Vec<String> = if let Some(lp) = log_path {
        let raw = fs::read_to_string(lp).map_err(|e| format!("Failed to read log: {e}"))?;
        raw.lines()
            .map(str::trim)
            .filter(|s| {
                let l = s.to_ascii_lowercase();
                l.contains("error") || l.contains("failed") || l.contains("panicked") || l.contains("exception") || l.contains("traceback")
            })
            .filter_map(redact_and_clip_line)
            .take(25)
            .collect()
    } else {
        let hist = history(id)?;
        let Some(latest) = hist.first() else {
            return Err("No check history found. Pass --log <file> or run `aimem checks run` first.".into());
        };
        latest
            .results
            .iter()
            .filter(|r| !r.ok)
            .flat_map(|r| r.errors.clone())
            .take(25)
            .collect()
    };

    let joined = error_lines.join("\n");
    let mut categories = BTreeMap::<String, usize>::new();
    for line in &error_lines {
        *categories.entry(classify_error_line(line).to_string()).or_default() += 1;
    }
    let locations = extract_file_locs(&joined);
    let query_text: String = error_lines.iter().take(4).cloned().collect::<Vec<_>>().join(" ");
    let mut known_causes = Vec::new();
    if !query_text.is_empty() {
        if let Ok(db) = aimem_core::db::Database::open_read_only_default() {
            if let Ok(res) = db.search_memories_with_options(
                &query_text,
                Some(id),
                5,
                &aimem_core::db::SearchOptions {
                    include_inactive: true,
                    ..Default::default()
                },
            ) {
                for m in res.memories {
                    known_causes.push(serde_json::json!({
                        "id": aimem_core::text::short_id(&m.id),
                        "kind": m.kind,
                        "content": aimem_core::text::truncate_chars(&m.content, 180),
                    }));
                }
            }
        }
    }
    let _ = graph::ensure_indexed(root, id);
    let broken_refs = graph::review(root, id, "broken-refs", None, 10).unwrap_or_default();
    let active_regressions: Vec<serde_json::Value> = regressions::reports(root, id)
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r["status"] == "regression")
        .collect();
    let payload = serde_json::json!({
        "project_id": id,
        "error_count": error_lines.len(),
        "categories": categories,
        "locations": locations,
        "errors": error_lines,
        "known_causes": known_causes,
        "possible_broken_refs": broken_refs,
        "regressions": active_regressions,
    });
    if json {
        println!("{payload}");
    } else {
        println!("Diagnosis ({} error lines):", error_lines.len());
        if !categories.is_empty() {
            println!("  Categories: {categories:?}");
        }
        if !locations.is_empty() {
            println!("  Locations: {}", locations.join(", "));
        }
        if !known_causes.is_empty() {
            println!("  Known past causes:");
            for k in &known_causes {
                println!("    [{}#{}] {}", k["kind"].as_str().unwrap_or(""), k["id"].as_str().unwrap_or(""), k["content"].as_str().unwrap_or(""));
            }
        }
        if !broken_refs.is_empty() {
            println!("  Possible broken refs: {}", broken_refs.join("; "));
        }
        if !active_regressions.is_empty() {
            println!("  Active regressions:");
            for r in &active_regressions {
                let w = &r["watch"];
                println!(
                    "    {} ({} / {}) — cause: {}, fix: {}",
                    w["test"].as_str().unwrap_or(""),
                    w["file"].as_str().unwrap_or(""),
                    w["symbol"].as_str().unwrap_or(""),
                    w["cause"].as_str().unwrap_or("unknown"),
                    w["fix"].as_str().unwrap_or("see diff")
                );
            }
        }
    }
    Ok(())
}

fn run_diff(id: &str, json: bool) -> Result<(), String> {
    let hist = history(id)?;
    if hist.len() < 2 {
        return Err("Need at least two recorded check runs to diff.".into());
    }
    let latest = &hist[0];
    let prev = &hist[1];
    let prev_map: BTreeMap<&str, bool> = prev.results.iter().map(|r| (r.name.as_str(), r.ok)).collect();
    let mut newly_failing = Vec::new();
    let mut newly_fixed = Vec::new();
    let mut persistent_failures = Vec::new();
    for r in &latest.results {
        match (prev_map.get(r.name.as_str()).copied(), r.ok) {
            (Some(true), false) | (None, false) => newly_failing.push(r.name.clone()),
            (Some(false), true) => newly_fixed.push(r.name.clone()),
            (Some(false), false) => persistent_failures.push(r.name.clone()),
            _ => {}
        }
    }
    let payload = serde_json::json!({
        "project_id": id,
        "head_before": prev.head,
        "head_after": latest.head,
        "fingerprint_changed": prev.fingerprint != latest.fingerprint,
        "newly_failing": newly_failing,
        "newly_fixed": newly_fixed,
        "persistent_failures": persistent_failures,
    });
    if json {
        println!("{payload}");
    } else {
        println!("Checks diff ({} -> {}):", prev.head.get(..8).unwrap_or(&prev.head), latest.head.get(..8).unwrap_or(&latest.head));
        println!("  newly_failing: {newly_failing:?}");
        println!("  newly_fixed: {newly_fixed:?}");
        println!("  persistent_failures: {persistent_failures:?}");
    }
    Ok(())
}

pub fn run(action: Action) -> Result<(), String> {
    let project = detect_project(None);
    let root = project
        .root_path
        .canonicalize()
        .map_err(|e| e.to_string())?;
    match action {
        Action::Regressions { options } => return regressions::command(&root, &project.id, options),
        Action::Detect { json } => {
            let plans = suites(&root, None)?;
            let items: Vec<serde_json::Value> = plans
                .iter()
                .map(|s| {
                    let dir = if s.dir.as_os_str().is_empty() {
                        ".".to_string()
                    } else {
                        s.dir.to_string_lossy().replace('\\', "/")
                    };
                    let cmd = format!("{} {}", s.program, s.args.join(" "));
                    serde_json::json!({"dir": dir, "program": s.program, "args": s.args, "command": cmd})
                })
                .collect();
            if json {
                println!("{}", serde_json::json!({"project_id": project.id, "suites": items}));
            } else {
                println!("Detected {} check suite(s) for {}:", items.len(), project.id);
                for it in &items {
                    println!("  [{}] {}", it["dir"].as_str().unwrap_or("."), it["command"].as_str().unwrap_or(""));
                }
            }
        }
        Action::Diagnose { log, json } => return run_diagnose(&root, &project.id, log.as_deref(), json),
        Action::Diff { json } => return run_diff(&project.id, json),
        Action::History { limit } => println!(
            "{}",
            serde_json::json!(history(&project.id)?
                .into_iter()
                .take(limit)
                .collect::<Vec<_>>())
        ),
        Action::Failures => failures(history(&project.id)?.first().ok_or("No check history")?),
        Action::Run {
            all,
            affected,
            base,
            jobs,
            environment,
            session,
        } => {
            let head = git_head_rev(&root).ok_or("No HEAD")?;
            let (before, _) = fingerprint(&root)?;
            let changed = if affected {
                let mut paths =
                    changed_since(&root, base.as_deref(), true).map_err(|e| e.to_string())?;
                if !paths.is_empty() {
                    graph::ensure_indexed(&root, &project.id).map_err(|e| e.to_string())?;
                    let impact = graph::diff_from(&root, &project.id, None, 200, base.as_deref())
                        .map_err(|e| e.to_string())?;
                    let tree = graph::tree(&project.id).map_err(|e| e.to_string())?;
                    paths.extend(
                        tree.files
                            .into_iter()
                            .filter(|file| impact.tests.iter().any(|row| row.contains(&file.path)))
                            .map(|file| file.path),
                    );
                }
                Some(paths)
            } else {
                None
            };
            let plans = suites(&root, changed.as_deref())?;
            let watches = regressions::prepare(&root, &project.id, environment.as_deref())?;
            let worker_count = jobs.clamp(1, 8).min(plans.len());
            let queue = std::sync::Mutex::new(std::collections::VecDeque::from(plans));
            let outcomes = std::sync::Mutex::new(Vec::new());
            std::thread::scope(|scope| {
                let handles: Vec<_> = (0..worker_count)
                    .map(|_| {
                        scope.spawn(|| loop {
                            let next = queue.lock().ok().and_then(|mut q| q.pop_front());
                            let Some(plan) = next else { break };
                            let outcome = execute(&root, &plan, &watches);
                            if let Ok(mut out) = outcomes.lock() {
                                out.push(outcome);
                            }
                        })
                    })
                    .collect();
                for handle in handles {
                    handle.join().expect("check worker failed");
                }
            });
            let results = outcomes.into_inner().unwrap_or_default();
            let stable = before == fingerprint(&root)?.0;
            let report = Run {
                date: chrono::Utc::now().to_rfc3339(),
                head,
                fingerprint: before,
                all,
                stable,
                results,
            };
            let dir = local_dir(&project.id);
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            append_event(&dir.join("checks.jsonl"), &report)?;
            crate::assistant::record_check_evidence(
                &project.id,
                &root,
                session.as_deref(),
                &report.date,
                &report.fingerprint,
                report.stable,
                &report.results.iter().map(|r| (r.name.clone(), r.ok)).collect::<Vec<_>>(),
            );
            if stable && !watches.is_empty() {
                regressions::notify(&root, &project.id, &watches, &report)?;
            }
            println!("{}", serde_json::json!(report));
            if !stable || report.results.iter().any(|r| !r.ok) {
                return Err("Checks failed or worktree changed".into());
            }
        }
    }
    Ok(())
}

pub fn readiness(Release::Readiness { base, advisory }: Release) -> Result<(), String> {
    let project = detect_project(None);
    let id = &project.id;
    let root = &project
        .root_path
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let (state, dirty_paths) = fingerprint(root)?;
    let history = history(id)?;
    let dirty = !dirty_paths.is_empty();
    let relevant: Vec<_> = history.iter().filter(|r| r.fingerprint == state).collect();
    let passed = relevant
        .iter()
        .take_while(|r| !r.all)
        .all(|r| r.stable && r.results.iter().all(|s| s.ok))
        && relevant
            .iter()
            .find(|r| r.all)
            .is_some_and(|r| r.stable && !r.results.is_empty() && r.results.iter().all(|s| s.ok));
    graph::ensure_indexed(root, id).map_err(|e| e.to_string())?;
    let fresh = graph::verify(root, id).map_err(|e| e.to_string())?.fresh;
    let diff = graph::diff_from(root, id, None, 20, base.as_deref()).map_err(|e| e.to_string())?;
    let findings =
        graph::review(root, id, "broken-refs", base.as_deref(), 20).map_err(|e| e.to_string())?;
    let active_regressions: Vec<serde_json::Value> = regressions::reports(root, id)
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r["status"] == "regression")
        .collect();
    let ready = !dirty && passed && fresh && findings.is_empty() && active_regressions.is_empty();

    let mut affected_modules = std::collections::BTreeSet::new();
    for f in &diff.changed_files {
        affected_modules.insert(module_of_path(f));
    }
    let mut affected_endpoints = std::collections::BTreeSet::new();
    for sym in diff.symbols.iter().take(6) {
        if let Ok(imp) = graph::impact_analysis(id, &format!("{}::{}", sym.file, sym.name), 2, 10) {
            for m in imp.affected_modules {
                affected_modules.insert(m);
            }
            for ep in imp.reached_endpoints {
                affected_endpoints.insert(ep);
            }
        }
    }
    let related_bugs: Vec<serde_json::Value> = aimem_core::db::Database::open_read_only_default()
        .ok()
        .and_then(|db| db.memories_for_code(id, "", &diff.changed_files, 5).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|(m, _)| m.kind == "bug")
        .map(|(m, via)| {
            serde_json::json!({
                "id": aimem_core::text::short_id(&m.id),
                "via": via,
                "content": aimem_core::text::truncate_chars(&m.content, 160),
            })
        })
        .collect();
    let manual_review_files: Vec<String> = diff
        .changed_files
        .iter()
        .filter(|f| !f.contains("test") && !f.contains("spec"))
        .filter(|f| !diff.tests.iter().any(|t| t.contains(f.as_str())))
        .take(10)
        .cloned()
        .collect();
    let mut risk_reasons = Vec::new();
    if dirty {
        risk_reasons.push("dirty_worktree");
    }
    if !passed {
        risk_reasons.push("missing_full_check_pass");
    }
    if !findings.is_empty() {
        risk_reasons.push("possible_broken_refs");
    }
    if !affected_endpoints.is_empty() {
        risk_reasons.push("touches_endpoints");
    }
    if !related_bugs.is_empty() {
        risk_reasons.push("touches_known_bug_area");
    }
    if !active_regressions.is_empty() {
        risk_reasons.push("active_regression");
    }
    let risk = if !active_regressions.is_empty()
        || !findings.is_empty()
        || (!passed && !affected_endpoints.is_empty())
        || related_bugs.len() >= 2
    {
        "high"
    } else if !passed || dirty || !manual_review_files.is_empty() || !related_bugs.is_empty() {
        "medium"
    } else {
        "low"
    };
    let latest_check = history.first().map(|r| {
        let passed_suites = r.results.iter().filter(|s| s.ok).count();
        let failed_suites = r.results.iter().filter(|s| !s.ok).count();
        serde_json::json!({
            "date": r.date,
            "all": r.all,
            "ok": r.stable && failed_suites == 0,
            "passed_suites": passed_suites,
            "failed_suites": failed_suites,
        })
    });

    println!(
        "{}",
        serde_json::json!({
            "local_ready": ready,
            "clean": !dirty,
            "full_checks": passed,
            "fresh": fresh,
            "changed_sources": diff.changed_files.len(),
            "affected_tests": diff.tests,
            "possible_broken_refs": findings,
            "affected_modules": affected_modules,
            "affected_endpoints": affected_endpoints,
            "related_bugs": related_bugs,
            "regressions": active_regressions,
            "risk": risk,
            "risk_reasons": risk_reasons,
            "manual_review_files": manual_review_files,
            "latest_check": latest_check,
        })
    );
    if !ready && !advisory {
        return Err("Local release checks incomplete".into());
    }
    Ok(())
}

pub(crate) fn mcp_regressions(cwd: Option<&Path>, args: &serde_json::Value) -> Result<String, String> {
    let project = detect_project(cwd);
    let root = project
        .root_path
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let opt = |k: &str| {
        args.get(k)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let options = regressions::Options {
        test: opt("test"),
        file: opt("file"),
        symbol: opt("symbol"),
        test_file: opt("test_file"),
        suite: opt("suite"),
        bug: opt("bug"),
        cause: opt("cause"),
        fix: opt("fix"),
        remove: opt("remove"),
        json: true,
    };
    let val = regressions::command_value(&root, &project.id, options)?;
    Ok(val.to_string())
}
