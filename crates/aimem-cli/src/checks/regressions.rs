//! Regression evidence is local to this checkout and branch. No commands from
//! a saved record are ever executed.
use super::*;
use serde_json::{json, Value};

#[derive(clap::Args)]
pub struct Options {
    /// Exact test ID as printed by the runner. Omit to inspect existing watches.
    #[arg(long, requires_all = ["file", "symbol"])]
    test: Option<String>,
    /// Project-relative source file containing the implementation
    #[arg(long, requires = "test")]
    file: Option<String>,
    #[arg(long, requires = "test")]
    symbol: Option<String>,
    /// Separate test file. If omitted the named test must be in the source file.
    #[arg(long, requires = "test")]
    test_file: Option<String>,
    /// Restrict to a particular checks suite name
    #[arg(long, requires = "test")]
    suite: Option<String>,
    /// Existing project bug memory ID or unambiguous prefix
    #[arg(long, requires = "test")]
    bug: Option<String>,
    #[arg(long, requires = "test")]
    cause: Option<String>,
    #[arg(long, requires = "test")]
    fix: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Spec {
    key: String,
    test: String,
    file: String,
    symbol: String,
    test_file: Option<String>,
    suite: Option<String>,
    bug: Option<String>,
    cause: Option<String>,
    fix: Option<String>,
}

pub(super) struct Watch {
    spec: Spec,
    environment: String,
    source: String,
    test_hash: String,
}

#[derive(Serialize, Deserialize, Debug)]
pub(super) struct Observation {
    key: String,
    environment: String,
    source: String,
    test_hash: String,
    failure: Option<String>,
}

fn hash(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new("git");
    aimem_core::project::no_window(&mut cmd);
    let output = cmd.current_dir(root).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn scope(root: &Path) -> String {
    let branch = git(root, &["symbolic-ref", "-q", "HEAD"])
        .or_else(|| git_head_rev(root))
        .unwrap_or_default();
    hash(format!("{}\0{branch}", root.display()))
}

fn path(root: &Path, id: &str) -> PathBuf {
    local_dir(id)
        .join("regressions")
        .join(format!("{}.jsonl", scope(root)))
}

fn specs(root: &Path, id: &str) -> Result<BTreeMap<String, Spec>, String> {
    if !local_dir(id).join("regressions").exists() {
        return Ok(BTreeMap::new());
    }
    let file = path(root, id);
    if !file.exists() {
        return Ok(BTreeMap::new());
    }
    let mut records = BTreeMap::new();
    for line in fs::read_to_string(file).map_err(|e| e.to_string())?.lines() {
        let spec: Spec = serde_json::from_str(line).map_err(|e| e.to_string())?;
        records.insert(spec.key.clone(), spec);
    }
    Ok(records)
}

fn environment(root: &Path, label: Option<&str>) -> String {
    let mut digest = Sha256::new();
    digest.update(format!(
        "{}:{}:{:?}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        label
    ));
    for name in [
        "Cargo.lock",
        "package-lock.json",
        "pnpm-lock.yaml",
        "go.sum",
        "uv.lock",
        "poetry.lock",
        "yarn.lock",
    ] {
        let file = root.join(name);
        if file.is_file() && !file.is_symlink() {
            if let Ok(bytes) = fs::read(file) {
                digest.update(name);
                digest.update(bytes);
            }
        }
    }
    format!("{:x}", digest.finalize())
}

fn source_hash(root: &Path, id: &str, file: &str, symbol: Option<&str>) -> Result<String, String> {
    let rows = graph::outline(root, id, &[file.to_owned()], 1, 200).map_err(|e| e.to_string())?;
    let row = rows
        .first()
        .filter(|r| r.path == file)
        .ok_or_else(|| format!("Expected exact project-relative file: {file}"))?;
    let content = fs::read_to_string(root.join(file)).map_err(|e| e.to_string())?;
    let Some(symbol) = symbol else {
        return Ok(hash(content));
    };
    let mut matches = row
        .symbols
        .iter()
        .filter(|s| s.label == symbol || s.name == symbol);
    let item = matches
        .next()
        .filter(|_| matches.next().is_none())
        .ok_or_else(|| format!("Missing or ambiguous symbol {symbol} in {file}"))?;
    Ok(hash(
        content
            .lines()
            .skip(item.line.saturating_sub(1) as usize)
            .take(item.lines as usize)
            .collect::<Vec<_>>()
            .join("\n"),
    ))
}

fn snapshot(root: &Path, id: &str, spec: Spec, environment: String) -> Result<Watch, String> {
    let source = source_hash(root, id, &spec.file, Some(&spec.symbol))?;
    let test_hash = match &spec.test_file {
        Some(file) if file != &spec.file => source_hash(root, id, file, None)?,
        _ => source_hash(root, id, &spec.file, spec.test.rsplit("::").next())?,
    };
    Ok(Watch {
        spec,
        environment,
        source,
        test_hash,
    })
}

pub(super) fn prepare(root: &Path, id: &str, label: Option<&str>) -> Result<Vec<Watch>, String> {
    let watches = specs(root, id)?;
    if watches.is_empty() {
        return Ok(vec![]);
    }
    graph::ensure_indexed(root, id).map_err(|e| e.to_string())?;
    let env = environment(root, label);
    let mut result = Vec::new();
    for spec in watches.into_values() {
        match snapshot(root, id, spec, env.clone()) {
            Ok(watch) => result.push(watch),
            Err(error) => eprintln!("Skipping stale regression watch: {error}"),
        }
    }
    Ok(result)
}

// A passing process alone does not establish that this test ran. Require
// exactly one result, and a diagnostic fingerprint for any failure.
fn test_result(text: &str, test: &str, ok: bool) -> Option<Option<String>> {
    let pass = format!("test {test} ... ok");
    let fail = format!("test {test} ... FAILED");
    let header = format!("---- {test} stdout ----");
    let pytest_failed = format!("FAILED {test} - ");
    let pytest_passed = format!("{test} PASSED");
    let mut matches = vec![];
    for line in text.lines().map(str::trim) {
        if line == pass
            || line == pytest_passed
            || line
                .strip_prefix(&pytest_passed)
                .is_some_and(|s| s.starts_with(' '))
        {
            matches.push(None);
        } else if line == fail {
            let block = text
                .lines()
                .skip_while(|s| s.trim() != header)
                .skip(1)
                .take_while(|s| !s.starts_with("---- ") && !s.starts_with("failures:"));
            let detail = block
                .skip_while(|s| !s.contains("panicked at"))
                .skip(1)
                .map(str::trim)
                .take_while(|s| {
                    !s.is_empty() && !s.starts_with("note:") && !s.starts_with("stack backtrace:")
                })
                .take(4)
                .collect::<Vec<_>>()
                .join("\n");
            if detail.is_empty() {
                return None;
            }
            matches.push(Some(hash(detail)));
        } else if let Some(message) = line.strip_prefix(&pytest_failed).filter(|s| !s.is_empty()) {
            matches.push(Some(hash(message)));
        }
    }
    if matches.len() != 1 {
        return None;
    }
    let value = matches.pop()?;
    if ok == value.is_some() {
        return None;
    }
    Some(value)
}

pub(super) fn observe(watches: &[Watch], suite: &str, text: &str, ok: bool) -> Vec<Observation> {
    watches
        .iter()
        .filter(|w| w.spec.suite.as_deref().is_none_or(|s| s == suite))
        .filter_map(|w| {
            Some(Observation {
                key: w.spec.key.clone(),
                environment: w.environment.clone(),
                source: w.source.clone(),
                test_hash: w.test_hash.clone(),
                failure: test_result(text, &w.spec.test, ok)?,
            })
        })
        .collect()
}

struct Evidence<'a> {
    run: &'a Run,
    suite: &'a str,
    obs: &'a Observation,
}

fn evidence<'a>(runs: &'a [Run], spec: &Spec) -> Vec<Evidence<'a>> {
    runs.iter()
        .filter(|r| r.stable)
        .flat_map(|run| {
            run.results.iter().flat_map(move |result| {
                result.observations.iter().map(move |obs| Evidence {
                    run,
                    suite: &result.name,
                    obs,
                })
            })
        })
        .filter(|e| e.obs.key == spec.key)
        .collect()
}

fn diagnosis(root: &Path, spec: &Spec, runs: &[Run]) -> Value {
    let events = evidence(runs, spec);
    let mut result = json!({"watch":spec,"status":"unobserved"});
    let Some((latest, previous)) = events.split_first() else {
        return result;
    };
    result["latest"] = json!({"date":latest.run.date,"head":latest.run.head,
        "worktree": latest.run.fingerprint, "suite":latest.suite, "evidence":latest.obs});
    let compatible = |e: &&Evidence| {
        e.suite == latest.suite
            && e.obs.test_hash == latest.obs.test_hash
            && e.obs.environment == latest.obs.environment
    };
    let Some(signature) = &latest.obs.failure else {
        result["status"] = json!("passed");
        return result;
    };
    result["status"] = json!("failed");
    let Some(pass) = previous
        .iter()
        .filter(compatible)
        .find(|e| e.obs.failure.is_none())
    else {
        if previous.iter().any(|e| e.obs.failure.is_none()) {
            result["status"] = json!("environment_or_test_changed");
        }
        return result;
    };
    let Some(fail) = previous
        .iter()
        .filter(compatible)
        .find(|e| e.run.date < pass.run.date && e.obs.failure.is_some())
    else {
        return result;
    };
    if fail.obs.failure.as_ref() != Some(signature) {
        result["status"] = json!("different_failure");
        return result;
    }
    if fail.obs.source == pass.obs.source || pass.obs.source == latest.obs.source {
        result["status"] = json!("unconfirmed_source_or_flaky");
        return result;
    }
    result["status"] = json!("regression");
    result["failed"] =
        json!({"date":fail.run.date,"head":fail.run.head,"worktree":fail.run.fingerprint});
    result["fixed"] =
        json!({"date":pass.run.date,"head":pass.run.head,"worktree":pass.run.fingerprint});
    // A commit diff is meaningful only if both observations were clean.
    if [fail, pass].iter().all(|e| {
        e.run.fingerprint == hash(&e.run.head)
            && matches!(e.run.head.len(), 40 | 64)
            && e.run.head.bytes().all(|b| b.is_ascii_hexdigit())
    }) {
        if let Some(diff) = git(
            root,
            &[
                "--literal-pathspecs",
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "-U1",
                &fail.run.head,
                &pass.run.head,
                "--",
                &spec.file,
            ],
        ) {
            result["fix_diff"] = json!(diff
                .lines()
                .filter_map(redact_and_clip_line)
                .take(40)
                .collect::<Vec<_>>()
                .join("\n"));
        }
    }
    result
}

pub(super) fn notify(root: &Path, id: &str, watches: &[Watch], run: &Run) -> Result<(), String> {
    if !run.results.iter().any(|r| !r.observations.is_empty()) {
        return Ok(());
    }
    let history = history(id)?;
    for w in watches {
        let diag = diagnosis(root, &w.spec, &history);
        if diag["latest"]["date"] == run.date && diag["status"] == "regression" {
            eprintln!(
                "Regression: {} ({} / {}). Cause: {}. Fix: {}. See checks regressions --json",
                w.spec.test,
                w.spec.file,
                w.spec.symbol,
                w.spec.cause.as_deref().unwrap_or("unknown"),
                w.spec.fix.as_deref().unwrap_or("see diff")
            );
        }
    }
    Ok(())
}

pub(super) fn command(root: &Path, id: &str, options: Options) -> Result<(), String> {
    if let Some(test) = options.test {
        if test.trim().is_empty() {
            return Err("Empty test ID".into());
        }
        let file = options
            .file
            .ok_or("Missing source file")?
            .replace('\\', "/");
        let symbol = options.symbol.ok_or("Missing symbol")?;
        let test_file = options.test_file.map(|s| s.replace('\\', "/"));
        let key = hash(
            serde_json::to_vec(&(
                scope(root),
                &test,
                &file,
                &symbol,
                &test_file,
                &options.suite,
            ))
            .map_err(|e| e.to_string())?,
        );
        let mut spec = Spec {
            key,
            test,
            file,
            symbol,
            test_file,
            suite: options.suite,
            bug: options.bug,
            cause: options.cause,
            fix: options.fix,
        };
        if let Some(bug) = &spec.bug {
            let memory = aimem_core::db::Database::open_read_only_default()
                .and_then(|db| db.get_memory_by_prefix(bug))
                .map_err(|e| e.to_string())?
                .filter(|m| m.project_id == id && m.kind == "bug")
                .ok_or("Expected a bug in the current project")?;
            spec.bug = Some(memory.id);
            spec.cause
                .get_or_insert_with(|| aimem_core::text::truncate_chars(&memory.content, 240));
        }
        graph::ensure_indexed(root, id).map_err(|e| e.to_string())?;
        snapshot(root, id, spec.clone(), environment(root, None))?;
        let file = path(root, id);
        fs::create_dir_all(file.parent().unwrap()).map_err(|e| e.to_string())?;
        append_event(&file, &spec)?;
    }
    let runs = history(id)?;
    let reports: Vec<_> = specs(root, id)?
        .values()
        .map(|spec| diagnosis(root, spec, &runs))
        .collect();
    if options.json {
        println!("{}", json!(reports));
    } else {
        for report in &reports {
            let watch = &report["watch"];
            println!(
                "{}: {} ({} / {})",
                report["status"], watch["test"], watch["file"], watch["symbol"]
            );
            if report["status"] == "regression" {
                println!(
                    "Cause: {}\nFix: {}\n{}",
                    watch["cause"],
                    watch["fix"],
                    report["fix_diff"]
                        .as_str()
                        .unwrap_or("Fix contains uncommitted changes or no diff is available.")
                );
            }
        }
        if reports.is_empty() {
            println!("No regression watches for this checkout and branch.");
        }
    }
    Ok(())
}
