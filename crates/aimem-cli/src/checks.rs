use aimem_core::{
    db::data_dir,
    graph,
    project::{changed_since, detect_project, git_head_rev},
};
use clap::Subcommand;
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

fn fingerprint(root: &Path) -> Result<String, String> {
    let mut hash = Sha256::new();
    hash.update(git_head_rev(root).ok_or("Checks require a Git commit")?);
    let paths = changed_since(root, None, false).map_err(|e| e.to_string())?;
    for path in paths {
        hash.update((path.len() as u64).to_le_bytes());
        hash.update(path.as_bytes());
        let target = root.join(&path);
        if !target.try_exists().map_err(|e| e.to_string())? {
            hash.update([0]);
            continue;
        }
        hash.update([1]);
        let resolved = target.canonicalize().map_err(|e| e.to_string())?;
        if !resolved.starts_with(root) || !resolved.is_file() {
            return Err(format!("Unsupported changed path: {path}"));
        }
        let mut file = fs::File::open(resolved).map_err(|e| e.to_string())?;
        hash.update(
            file.metadata()
                .map_err(|e| e.to_string())?
                .len()
                .to_le_bytes(),
        );
        let mut buffer = vec![0; 65536];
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
            add("cargo", &["test", "--workspace"]);
            add("cargo", &["clippy", "--workspace", "--all-targets"]);
            add("cargo", &["build", "--workspace"]);
        }
        let package = here.join("package.json");
        if package.is_file() {
            let manifest: serde_json::Value =
                serde_json::from_slice(&fs::read(package).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            for script in ["lint", "typecheck", "test", "build"] {
                let Some(command) = manifest["scripts"][script].as_str() else {
                    continue;
                };
                let mut args = vec!["run", script];
                if script == "test" && command.contains("vitest") && !command.contains(" run") {
                    args.extend(["--", "--run"])
                }
                add(if cfg!(windows) { "npm.cmd" } else { "npm" }, &args);
            }
        }
        let pyproject = fs::read_to_string(here.join("pyproject.toml")).unwrap_or_default();
        if here.join("uv.lock").is_file() {
            add("uv", &["lock", "--check", "--offline"]);
        }
        if pyproject.contains("[tool.ruff") || here.join("ruff.toml").exists() {
            let ruff = root.join(if cfg!(windows) {
                ".venv/Scripts/ruff.exe"
            } else {
                ".venv/bin/ruff"
            });
            add(
                ruff.to_str().filter(|_| ruff.is_file()).unwrap_or("ruff"),
                &["check", "."],
            );
        }
        if here.join("pytest.ini").exists()
            || pyproject.contains("[tool.pytest")
            || here.join("tests").is_dir() && here.join("pyproject.toml").exists()
        {
            let python = root.join(if cfg!(windows) {
                ".venv/Scripts/python.exe"
            } else {
                ".venv/bin/python"
            });
            let program = if python.is_file() {
                python.to_str().ok_or("Invalid venv path")?
            } else {
                "python"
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
        return Err("No matching Cargo, npm or pytest suites".into());
    }
    Ok(plans)
}

fn execute(root: &Path, suite: &Suite) -> Outcome {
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
    let result = cmd
        .args(&suite.args)
        .current_dir(root.join(&suite.dir))
        .env("CI", "true")
        .output();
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
                let lower = line.to_lowercase();
                if ["token", "password", "secret", "authorization", "api_key"]
                    .iter()
                    .any(|key| lower.contains(key))
                {
                    continue;
                }
                let summary: String = line.chars().take(240).collect();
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
    Outcome { name, ok, errors }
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

pub fn run(action: Action) -> Result<(), String> {
    let project = detect_project(None);
    let root = project
        .root_path
        .canonicalize()
        .map_err(|e| e.to_string())?;
    match action {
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
        } => {
            let head = git_head_rev(&root).ok_or("No HEAD")?;
            let before = fingerprint(&root)?;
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
            let mut results = vec![];
            for chunk in plans.chunks(jobs.clamp(1, 8)) {
                std::thread::scope(|scope| {
                    let handles: Vec<_> = chunk
                        .iter()
                        .map(|plan| scope.spawn(|| execute(&root, plan)))
                        .collect();
                    for handle in handles {
                        results.push(handle.join().expect("check worker failed"))
                    }
                });
            }
            let stable = before == fingerprint(&root)?;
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
            println!("{}", serde_json::json!(report));
            if !stable || report.results.iter().any(|r| !r.ok) {
                return Err("Checks failed or worktree changed".into());
            }
        }
    }
    Ok(())
}

pub fn readiness(Release::Readiness { base }: Release) -> Result<(), String> {
    let project = detect_project(None);
    let id = &project.id;
    let root = &project
        .root_path
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let state = fingerprint(root)?;
    let history = history(id)?;
    let dirty = !changed_since(root, None, false)
        .map_err(|e| e.to_string())?
        .is_empty();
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
    let ready = !dirty && passed && fresh && findings.is_empty();
    println!(
        "{}",
        serde_json::json!({"local_ready":ready,"clean":!dirty,"full_checks":passed,"fresh":fresh,"changed_sources":diff.changed_files.len(),"affected_tests":diff.tests,"possible_broken_refs":findings})
    );
    if !ready {
        return Err("Local release checks incomplete".into());
    }
    Ok(())
}
