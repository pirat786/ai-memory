//! Regression evidence is local to this checkout and branch. No commands from
//! a saved record are ever executed.
use super::*;
use serde_json::{json, Value};

#[derive(clap::Args)]
pub struct Options {
    /// Exact test ID as printed by the runner. Omit to inspect existing watches.
    #[arg(long, requires_all = ["file", "symbol"])]
    pub(super) test: Option<String>,
    /// Project-relative source file containing the implementation
    #[arg(long, requires = "test")]
    pub(super) file: Option<String>,
    #[arg(long, requires = "test")]
    pub(super) symbol: Option<String>,
    /// Separate test file. If omitted the named test must be in the source file.
    #[arg(long, requires = "test")]
    pub(super) test_file: Option<String>,
    /// Restrict to a particular checks suite name
    #[arg(long, requires = "test")]
    pub(super) suite: Option<String>,
    /// Existing project bug memory ID or unambiguous prefix
    #[arg(long, requires = "test")]
    pub(super) bug: Option<String>,
    #[arg(long, requires = "test")]
    pub(super) cause: Option<String>,
    #[arg(long, requires = "test")]
    pub(super) fix: Option<String>,
    /// Remove an existing regression watch by unambiguous key prefix
    #[arg(long, conflicts_with = "test")]
    pub(super) remove: Option<String>,
    #[arg(long)]
    pub(super) json: bool,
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

fn source_hash(root: &Path, file: &str, symbol: Option<&str>) -> Result<String, String> {
    let (rel_path, content) = graph::read_guarded_source(root, file).map_err(|e| e.to_string())?;
    let Some(symbol) = symbol else {
        return Ok(hash(content));
    };
    let symbols = graph::source_symbols(&rel_path, &content);
    let exact: Vec<_> = symbols.iter().filter(|s| s.label == symbol).collect();
    let matched: Vec<_> = if !exact.is_empty() {
        exact
    } else {
        symbols.iter().filter(|s| s.name == symbol).collect()
    };
    if matched.len() != 1 {
        return Err(format!("Missing or ambiguous symbol {symbol} in {rel_path}"));
    }
    let item = matched[0];
    Ok(hash(
        content
            .lines()
            .skip(item.line.saturating_sub(1) as usize)
            .take(item.lines as usize)
            .collect::<Vec<_>>()
            .join("\n"),
    ))
}

fn snapshot(root: &Path, spec: Spec, environment: String) -> Result<Watch, String> {
    let source = source_hash(root, &spec.file, Some(&spec.symbol))?;
    let test_hash = match &spec.test_file {
        Some(file) if file != &spec.file => source_hash(root, file, None)?,
        _ => {
            let base = spec.test.split('[').next().unwrap_or(&spec.test);
            source_hash(root, &spec.file, Some(base)).or_else(|_| {
                let tail = base.rsplit("::").next();
                source_hash(root, &spec.file, tail)
            })?
        }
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
    let env = environment(root, label);
    let mut result = Vec::new();
    for spec in watches.into_values() {
        match snapshot(root, spec, env.clone()) {
            Ok(watch) => result.push(watch),
            Err(error) => eprintln!("Skipping stale regression watch: {error}"),
        }
    }
    Ok(result)
}

fn is_detail_line(s: &str) -> bool {
    !s.is_empty() && !s.starts_with("note:") && !s.starts_with("stack backtrace:")
}

fn collect_detail_lines<'a>(iter: impl Iterator<Item = &'a str>) -> String {
    iter.map(str::trim)
        .take_while(|s| is_detail_line(s))
        .take(4)
        .collect::<Vec<_>>()
        .join("\n")
}

fn cargo_failure_detail<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    let collected: Vec<&str> = lines.collect();
    let panic_detail = collect_detail_lines(
        collected
            .iter()
            .copied()
            .skip_while(|s| !s.contains("panicked at"))
            .skip(1),
    );
    if !panic_detail.is_empty() {
        return panic_detail;
    }
    // Support Rust Result-returning tests (`Error: ...`) without a panic line.
    let err_detail = collect_detail_lines(
        collected
            .iter()
            .copied()
            .skip_while(|s| !s.trim().starts_with("Error:")),
    );
    if !err_detail.is_empty() {
        return err_detail;
    }
    collected
        .iter()
        .map(|s| s.trim())
        .filter(|s| is_detail_line(s))
        .take(4)
        .collect::<Vec<_>>()
        .join("\n")
}

enum TestOutcome {
    Passed,
    Failed(String),
}

// A passing process alone does not establish that this test ran. Require
// exactly one result, and a diagnostic fingerprint for any failure.
fn test_result(text: &str, test: &str, ok: bool) -> Option<TestOutcome> {
    let pass = format!("test {test} ... ok");
    let fail = format!("test {test} ... FAILED");
    let header = format!("---- {test} stdout ----");
    let pytest_failed = format!("FAILED {test} - ");
    let pytest_passed = format!("{test} PASSED");
    let go_pass = format!("--- PASS: {test} (");
    let go_fail = format!("--- FAIL: {test} (");
    let all_lines: Vec<&str> = text.lines().collect();
    let mut matches = vec![];
    for (idx, raw_line) in all_lines.iter().enumerate() {
        let line = raw_line.trim();
        if line == pass
            || line == pytest_passed
            || line
                .strip_prefix(&pytest_passed)
                .is_some_and(|s| s.starts_with(' '))
            || line.starts_with(&go_pass)
        {
            matches.push(TestOutcome::Passed);
        } else if line == fail {
            let block = all_lines
                .iter()
                .copied()
                .skip_while(|s| s.trim() != header)
                .skip(1)
                .take_while(|s| !s.starts_with("---- ") && !s.starts_with("failures:"));
            let detail = cargo_failure_detail(block);
            if detail.is_empty() {
                return None;
            }
            matches.push(TestOutcome::Failed(hash(detail)));
        } else if let Some(message) = line.strip_prefix(&pytest_failed).filter(|s| !s.is_empty()) {
            matches.push(TestOutcome::Failed(hash(message)));
        } else if line.starts_with(&go_fail) {
            let detail = all_lines[..idx]
                .iter()
                .rev()
                .take_while(|s| {
                    let t = s.trim();
                    !t.starts_with("=== RUN") && !t.starts_with("--- ")
                })
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .take(4)
                .collect::<Vec<_>>()
                .join("\n");
            if detail.is_empty() {
                return None;
            }
            matches.push(TestOutcome::Failed(hash(detail)));
        }
    }
    if matches.len() != 1 {
        return None;
    }
    let outcome = matches.pop()?;
    if ok && matches!(outcome, TestOutcome::Failed(_)) {
        return None;
    }
    Some(outcome)
}

pub(super) fn observe(watches: &[Watch], suite: &str, text: &str, ok: bool) -> Vec<Observation> {
    watches
        .iter()
        .filter(|w| w.spec.suite.as_deref().is_none_or(|s| s == suite))
        .filter_map(|w| {
            let failure = match test_result(text, &w.spec.test, ok)? {
                TestOutcome::Passed => None,
                TestOutcome::Failed(sig) => Some(sig),
            };
            Some(Observation {
                key: w.spec.key.clone(),
                environment: w.environment.clone(),
                source: w.source.clone(),
                test_hash: w.test_hash.clone(),
                failure,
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
    let Some(pass_idx) = previous
        .iter()
        .position(|e| compatible(&e) && e.obs.failure.is_none())
    else {
        if previous.iter().any(|e| e.obs.failure.is_none()) {
            result["status"] = json!("environment_or_test_changed");
        }
        return result;
    };
    let pass = &previous[pass_idx];
    let older_failures: Vec<_> = previous[pass_idx + 1..]
        .iter()
        .filter(|e| compatible(e) && e.obs.failure.is_some())
        .collect();
    let Some(fail) = older_failures
        .iter()
        .copied()
        .find(|e| e.obs.failure.as_ref() == Some(signature))
    else {
        if !older_failures.is_empty() {
            result["status"] = json!("different_failure");
        }
        return result;
    };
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
            result["fix_diff"] = json!(clean_fix_diff(&diff));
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

pub(super) fn reports(root: &Path, id: &str) -> Result<Vec<Value>, String> {
    let watches = specs(root, id)?;
    if watches.is_empty() {
        return Ok(vec![]);
    }
    let runs = history(id)?;
    Ok(watches
        .values()
        .map(|spec| diagnosis(root, spec, &runs))
        .collect())
}

fn clean_fix_diff(diff: &str) -> String {
    diff.lines()
        .filter_map(redact_and_clip_line)
        .take(40)
        .collect::<Vec<_>>()
        .join("\n")
}

fn remove_watch(root: &Path, id: &str, prefix: &str) -> Result<(), String> {
    let prefix = prefix.trim();
    if prefix.is_empty() {
        return Err("Empty watch key prefix".into());
    }
    let mut records = specs(root, id)?;
    let matches: Vec<String> = records
        .keys()
        .filter(|k| k.starts_with(prefix))
        .cloned()
        .collect();
    if matches.len() != 1 {
        return Err(format!(
            "Expected one regression watch matching {prefix}, found {}",
            matches.len()
        ));
    }
    records.remove(&matches[0]);
    let file = path(root, id);
    if records.is_empty() {
        if file.exists() {
            fs::remove_file(&file).map_err(|e| e.to_string())?;
        }
        return Ok(());
    }
    let mut body = String::new();
    for spec in records.values() {
        body.push_str(&serde_json::to_string(spec).map_err(|e| e.to_string())?);
        body.push('\n');
    }
    aimem_core::inbox::write_atomic(&file, body.as_bytes()).map_err(|e| e.to_string())
}

fn add_watch(root: &Path, id: &str, test: String, options: Options) -> Result<(), String> {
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
    snapshot(root, spec.clone(), environment(root, None))?;
    let file = path(root, id);
    fs::create_dir_all(file.parent().unwrap()).map_err(|e| e.to_string())?;
    append_event(&file, &spec)
}

pub(super) fn command_value(root: &Path, id: &str, mut options: Options) -> Result<Value, String> {
    if let Some(prefix) = options.remove.take() {
        remove_watch(root, id, &prefix)?;
    } else if let Some(test) = options.test.take() {
        add_watch(root, id, test, options)?;
    }
    Ok(json!(reports(root, id)?))
}

pub(super) fn command(root: &Path, id: &str, options: Options) -> Result<(), String> {
    let as_json = options.json;
    let list = command_value(root, id, options)?;
    if as_json {
        println!("{list}");
    } else {
        let empty = vec![];
        let items = list.as_array().unwrap_or(&empty);
        for report in items {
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
        if items.is_empty() {
            println!("No regression watches for this checkout and branch.");
        }
    }
    Ok(())
}
