use serde_json::Value;
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

struct Repo(PathBuf);

impl Repo {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "aimem-workflow-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap()
        ));
        fs::create_dir(&dir).unwrap();
        let repo = Self(dir);
        fs::create_dir(repo.root()).unwrap();
        repo.git(&["init", "-q", "-b", "main"]);
        repo.git(&[
            "remote",
            "add",
            "origin",
            "https://example.org/demo/workflow.git",
        ]);
        repo
    }
    fn root(&self) -> PathBuf {
        self.0.join("repo")
    }
    fn write(&self, file: &str, content: &str) {
        let path = self.root().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap()
    }
    fn git(&self, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(self.root())
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.org",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}")
    }
    fn commit(&self) {
        self.git(&["add", "."]);
        self.git(&["commit", "-qm", "fixture"]);
    }
    fn call(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_aimem"))
            .current_dir(self.root())
            .env("AIMEM_DATA_DIR", self.0.join("data"))
            .env_remove("AIMEM_INBOX_DIR")
            .args(args)
            .output()
            .unwrap()
    }
    fn ok(&self, args: &[&str]) -> String {
        let out = self.call(args);
        assert!(out.status.success(), "{args:?} {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }
    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args)).unwrap()
    }
}
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn head_and_dirty_files() {
    let repo = Repo::new();
    repo.write("old.py", "def old_search():\n    return 42\n");
    repo.write(
        "tests/test_search.py",
        "def test_search():\n    assert old_search()\n",
    );
    repo.commit();
    repo.ok(&["code", "index"]);
    repo.git(&["switch", "-qc", "feature"]);
    repo.git(&["mv", "old.py", "new name.py"]);
    repo.write("new name.py", "def new_search():\n    return 43\n");
    repo.commit();
    repo.write("локальный.py", "def local_edit():\n    return 1\n");
    assert!(!repo.call(&["code", "verify"]).status.success());
    assert!(repo
        .ok(&["code", "brief", "new_search"])
        .contains("new name.py"));
    assert!(repo
        .ok(&["code", "brief", "local_edit"])
        .contains("локальный.py"));
    assert_eq!(repo.json(&["code", "verify"])["fresh"], true);
    let diff = repo.json(&["code", "diff-impact", "--base", "main", "--json"]);
    assert_eq!(diff["changed_files"].as_array().unwrap().len(), 3);
    assert!(repo
        .ok(&["code", "tests", "--changed", "--base", "main"])
        .contains("test_search.py"));
    assert!(repo
        .ok(&["code", "broken-refs", "--base", "main"])
        .contains("old_search"));
    assert!(!repo
        .call(&["code", "diff-impact", "--base", "missing"])
        .status
        .success());
    fs::remove_file(repo.root().join("локальный.py")).unwrap();
    assert!(!repo
        .ok(&["code", "find", "local_edit", "--json"])
        .contains("локальный.py"));
    assert_eq!(repo.json(&["code", "verify"])["fresh"], true);
}

#[test]
fn review_and_task() {
    let repo = Repo::new();
    for file in ["search.py", "copy.py"] {
        repo.write(file,"def search_data(value):\n    if value is None:\n        return 'missing record'\n    return value.upper()\n");
    }
    repo.write(
        "tests/test_search.py",
        "def test_lookup():\n    assert search_data('test')\n    assert search_data('again')\n",
    );
    repo.commit();
    repo.ok(&[
        "add",
        "Search data rejected missing records",
        "--kind",
        "bug",
    ]);
    assert!(repo.ok(&["code", "duplicates"]).contains("search.py"));
    assert!(repo.ok(&["code", "hotspots"]).contains("copy.py"));
    assert!(!repo.ok(&["code", "unused"]).contains("search_data"));
    assert!(repo
        .ok(&["code", "tests", "search_data"])
        .contains("test_search.py"));
    assert_eq!(
        repo.json(&["code", "tests", "search_data", "--json"])
            .as_array()
            .unwrap()
            .len(),
        1
    );
    repo.ok(&["alias", "--set", "поиск=search"]);
    let task = repo.ok(&["task", "поиск search_data", "--budget", "1500"]);
    for key in [
        "search.py",
        "test_search.py",
        "missing records",
        "Dependencies",
        "test_lookup -> search_data",
        "[ambiguous]",
    ] {
        assert!(task.contains(key), "{task}")
    }
    let enc = tiktoken_rs::o200k_base_singleton();
    assert!(enc.count_ordinary(&task) <= 1500);
    let small = repo.ok(&["task", "поиск", "--budget", "37"]);
    assert!(enc.count_ordinary(&small) <= 37 && small.contains("search_data"));
}

#[test]
fn memory_and_mirror() {
    let repo = Repo::new();
    repo.write(
        "tests/test_cache.py",
        "def test_cache():\n    assert True\n",
    );
    repo.commit();
    repo.ok(&["add", "Cache enabled", "--kind", "decision"]);
    repo.ok(&["add", "Cache disabled", "--kind", "decision"]);
    repo.ok(&["add", "Cache regression", "--kind", "bug"]);
    let search = repo.json(&["search", "regression", "--json"]);
    let id = search["items"][0]["id"].as_str().unwrap();
    assert!(repo
        .ok(&["search", "Cache", "--mode", "index"])
        .contains("Cache"));
    repo.ok(&["resolve", id]);
    repo.ok(&["memory", "link-test", id, "tests/test_cache.py"]);
    repo.ok(&["memory", "feedback", id, "--agent", "codex", "--helpful"]);
    assert!(repo.ok(&["memory", "stats"]).contains("codex"));
    repo.git(&["mv", "tests/test_cache.py", "tests/test_new_cache.py"]);
    let audit = repo.json(&["memory", "audit"]);
    assert_eq!(audit["possible_conflicts"].as_array().unwrap().len(), 1);
    assert_eq!(audit["renamed"].as_array().unwrap().len(), 1);
    repo.ok(&["inbox", "setup"]);
    repo.ok(&["add", "Queued fixture", "--queue"]);
    assert!(repo.ok(&["inbox", "import"]).contains("1"));
    assert!(repo.ok(&["search", "Queued"]).contains("Queued fixture"));
    fs::rename(
        repo.0.join("data/memory.db"),
        repo.0.join("data/memory.offline"),
    )
    .unwrap();
    assert!(repo.ok(&["search", "Cache"]).contains("Cache enabled"));
    assert!(!repo.0.join("data/memory.db").exists());
    fs::write(repo.0.join("data/memory.db"), b"invalid sqlite header").unwrap();
    let result = repo.call(&["search", "Cache"]);
    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("mirror"));
    assert_eq!(
        fs::read(repo.0.join("data/memory.db")).unwrap(),
        b"invalid sqlite header"
    );
}

#[test]
fn checks_are_bound_to_state() {
    let repo = Repo::new();
    repo.write(
        "Cargo.toml",
        "[package]\nname=\"fixture\"\nversion=\"0.0.1\"\nedition=\"2021\"\n",
    );
    repo.write("src/lib.rs", "#[test] fn works(){ assert!(true); }\n");
    repo.write(".gitignore", "target/\nCargo.lock\n");
    repo.commit();
    assert!(!repo
        .call(&["release", "readiness", "--base", "main"])
        .status
        .success());
    repo.ok(&["checks", "run", "--affected"]);
    assert!(!repo
        .call(&["release", "readiness", "--base", "main"])
        .status
        .success());
    repo.ok(&["checks", "run", "--all"]);
    assert_eq!(
        repo.json(&["release", "readiness", "--base", "main"])["local_ready"],
        true
    );
    repo.write("src/lib.rs", "#[test] fn broken(){ assert!(false); }\n");
    assert!(!repo
        .call(&["release", "readiness", "--base", "main"])
        .status
        .success());
    assert!(!repo.call(&["checks", "run", "--all"]).status.success());
    assert!(repo.ok(&["checks", "failures"]).contains("test"));
    assert_eq!(
        repo.json(&["checks", "history"]).as_array().unwrap().len(),
        3
    );
}

#[test]
fn moved_python_module_catches_old_monkeypatch_targets() {
    let repo = Repo::new();
    let source="import subprocess\n\ndef _parse_line():\n    return 'ok'\n\ndef find_files():\n    return _parse_line()\n";
    repo.write("back/routers/fs_search.py", source);
    repo.write("tests/test_files.py","from back.routers import fs_search\n\ndef test_parse():\n    assert fs_search._parse_line()\n    assert fs_search.subprocess.Popen\n");
    repo.commit();
    repo.write("back/services/fs_search.py", source);
    repo.write(
        "back/routers/fs_search.py",
        "from back.services.fs_search import find_files\n",
    );
    let rows = repo.ok(&["code", "broken-refs"]);
    assert!(
        rows.contains("fs_search.subprocess") && rows.contains("fs_search._parse_line"),
        "{rows}"
    );
    repo.write("tests/test_files.py","from back.services import fs_search\n\ndef test_parse():\n    assert fs_search._parse_line()\n");
    assert_eq!(repo.ok(&["code", "broken-refs"]), "");
}

#[test]
fn failed_batch_preserves_previous_index() {
    let repo = Repo::new();
    repo.write("valid.py", "def valid_old():\n    pass\n");
    repo.write("invalid.py", "def invalid_old():\n    pass\n");
    repo.commit();
    repo.ok(&["code", "index"]);
    let old = repo.json(&["code", "verify"])["indexed_head"].clone();
    repo.write("valid.py", "def valid_new_name():\n    pass\n");
    repo.write("invalid.py", "\0\0");
    repo.commit();
    assert!(!repo.call(&["code", "index"]).status.success());
    let out = repo.call(&["code", "verify"]);
    assert!(!out.status.success());
    let state: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(state["indexed_head"], old);
    assert_eq!(state["changed"].as_array().unwrap().len(), 2);
}

#[test]
fn concepts_link_positive_fixture_to_generic_implementation() {
    let repo = Repo::new();
    repo.write(
        "app/services/reader.py",
        "def parse_document(url):\n    return url\n",
    );
    repo.write(
        "app/services/parsers/other.py",
        "def parse_other(url):\n    return url\n",
    );
    repo.write("tests/test_parser_sites.py","from app.services import reader\n@pytest.mark.parametrize('host', ['demo-shop.example'])\ndef test_site(host):\n    assert reader.parse_document(host)\n");
    repo.write("tests/test_parser_other.py","from app.services.parsers import other\ndef test_other():\n    assert not other.parse_other('demo-shop.example')\n");
    repo.write(
        "app/assistant/history.py",
        "def thread_history():\n    return []\n",
    );
    repo.commit();
    for mapping in [
        "парсер=parse",
        "переписка=history",
        "помощника=assistant",
        "история=history",
        "чата=conversation",
    ] {
        repo.ok(&["alias", "--set", mapping]);
    }
    let result = repo.ok(&["task", "проверить парсер demo", "--budget", "500"]);
    assert!(
        result.lines().nth(1).unwrap().contains("parse_document"),
        "{result}"
    );
    assert!(result.contains("test_parser_sites.py"));
    let result = repo.ok(&["task", "переписка помощника"]);
    assert!(result.contains("thread_history"), "{result}");
    repo.ok(&["add", "Store conversation history in assistant settings"]);
    assert!(repo
        .ok(&["search", "история чата", "--project-only"])
        .contains("conversation history"));
}

#[test]
fn context_reports_tokens_and_keeps_user_markdown_intact() {
    let repo = Repo::new();
    repo.write("app.py", "def find_records():\n    pass\n");
    repo.commit();
    repo.ok(&[
        "add",
        "Pinned rule\n## Nested heading\n- embedded list",
        "--pin",
    ]);
    for i in 0..5 {
        repo.ok(&[
            "add",
            &format!("Record {i} {}", "пример данных ".repeat(28)),
        ]);
    }
    let output = repo.call(&["context", "--budget", "110", "--tokens"]);
    let text = String::from_utf8(output.stdout).unwrap();
    let actual = tiktoken_rs::o200k_base_singleton().count_ordinary(&text);
    assert!(output.status.success() && actual <= 110 && actual > 0);
    assert!(
        text.contains("Pinned rule\n## Nested heading\n- embedded list"),
        "{text}"
    );
    assert!(String::from_utf8(output.stderr)
        .unwrap()
        .contains(&format!("{actual} tokens")));
    assert!(!repo.call(&["context", "--budget", "0"]).status.success());
}

#[test]
fn unrelated_domains_use_source_evidence_and_explicit_aliases() {
    let repo = Repo::new();
    repo.write(
        "sky.py",
        "def first():\n    pass\ndef second():\n    pass\ndef propagate():\n    # орбитальные возмущения\n    pass\ndef last():\n    pass\n",
    );
    repo.write("sound.py", "def oscillator():\n    pass\n");
    repo.commit();
    let task = repo.ok(&["task", "орбитальных возмущений"]);
    assert!(
        task.lines().nth(1).unwrap().contains("propagate") && !task.contains("oscillator"),
        "{task}"
    );
    repo.ok(&["add", "Oscillator tuning"]);
    repo.ok(&["add", "Генератор сигналов"]);
    assert!(!repo.ok(&["search", "генератор"]).contains("Oscillator"));
    repo.ok(&["alias", "--set", "генератор=oscillator"]);
    let found = repo.ok(&["search", "генератор"]);
    assert!(
        found.contains("Oscillator") && found.contains("Генератор"),
        "{found}"
    );
    assert!(repo
        .ok(&["code", "find", "генератор"])
        .contains("oscillator"));
    assert!(repo.ok(&["task", "генератор"]).contains("sound.py"));
}

#[test]
fn local_vectors_respect_filters_and_corrupt_model_falls_back() {
    let repo = Repo::new();
    repo.write(
        "lib.py",
        "def wheel():\n    pass\ndef garden():\n    pass\n",
    );
    repo.commit();
    repo.ok(&["add", "wheel", "--kind", "decision"]);
    repo.ok(&["add", "garden", "--kind", "note"]);
    repo.ok(&["add", "bike", "--kind", "bug"]);
    let dir = repo.0.join("vectors");
    fs::create_dir(&dir).unwrap();
    let vocab = serde_json::json!({"model":{"vocab":[["▁колесо",-1],["▁wheel",-1],["▁garden",-1],["▁bike",-1]]}});
    fs::write(dir.join("tokenizer.json"), vocab.to_string()).unwrap();
    let header =
        serde_json::json!({"embeddings":{"dtype":"F32","shape":[4,256],"data_offsets":[0,4096]}})
            .to_string();
    let mut data = (header.len() as u64).to_le_bytes().to_vec();
    data.extend(header.as_bytes());
    for index in [0, 0, 1, 0] {
        let mut row = [0f32; 256];
        row[index] = 1.;
        for value in row {
            data.extend(value.to_le_bytes());
        }
    }
    fs::write(dir.join("model.safetensors"), &data).unwrap();
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_aimem"))
            .current_dir(repo.root())
            .env("AIMEM_DATA_DIR", repo.0.join("data"))
            .env("AIMEM_MODEL_DIR", &dir)
            .env_remove("AIMEM_INBOX_DIR")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let found = run(&["search", "колесо", "--kind", "decision", "--project-only"]);
    assert!(
        found.contains("wheel") && !found.contains("bike") && !found.contains("garden"),
        "{found}"
    );
    assert!(run(&["task", "колесо"])
        .lines()
        .nth(1)
        .unwrap()
        .contains("wheel"));
    assert!(run(&["context", "--query", "колесо", "--strict"]).contains("wheel"));
    fs::write(dir.join("model.safetensors"), &data[..20]).unwrap();
    assert!(!run(&["search", "колесо"]).contains("wheel"));
    assert!(run(&["search", "garden"]).contains("garden"));
}

#[test]
fn discovery_follows_calls_in_other_languages_and_scopes_decorators() {
    let repo = Repo::new();
    repo.write("library.ts", "export function compress() { return 1; }\n");
    repo.write(
        "tests/codec.test.ts",
        "function exercise() { compress('quartzsample'); unrelated(); }\n",
    );
    repo.write("pkg/first.py", "def unrelated():\n    pass\n");
    repo.write("pkg/second.py", "def compute():\n    pass\n");
    repo.write("tests/test_bindings.py","from pkg import first, second as worker\ndef test_previous():\n    pass\n@cases('ambermarker')\n@option\ndef test_target():\n    worker.compute()\n");
    repo.commit();
    let task = repo.ok(&["task", "quartzsample"]);
    assert!(
        task.contains("library.ts") && task.contains("compress") && !task.contains("first.py"),
        "{task}"
    );
    let task = repo.ok(&["task", "ambermarker"]);
    assert!(
        task.contains("test_target -> compute")
            && !task.contains("unrelated")
            && !task.contains("codec.test.ts"),
        "{task}"
    );
}

#[test]
fn rare_literals_outrank_repeated_prefixes() {
    let repo = Repo::new();
    for index in 0..12 {
        repo.write(
            &format!("module{index}.py"),
            &format!("def operation{index}():\n    return 'pulsarfield'\n"),
        );
    }
    repo.write(
        "signal.py",
        "def first():\n    return 'pulsarfield'\ndef receive():\n    return 'pulsar'\n",
    );
    repo.commit();
    let result = repo.ok(&["task", "pulsar"]);
    assert!(
        result.lines().nth(1).unwrap().contains("receive"),
        "{result}"
    );
}

#[test]
fn telemetry_stats_task_json_and_opt_out() {
    let repo = Repo::new();
    repo.write(
        "src/ledger.py",
        "def reconcile_accounts(entries):\n    return sum(entries)\n",
    );
    repo.write(
        "tests/test_ledger.py",
        "from src.ledger import reconcile_accounts\n\ndef test_reconcile():\n    assert reconcile_accounts([1, 2]) == 3\n",
    );
    repo.commit();

    let added = repo.ok(&[
        "add",
        "Ledger reconciliation must remain idempotent.",
        "--kind",
        "arch",
    ]);
    let mem_id = added.split_whitespace().nth(2).unwrap_or("").to_string();
    repo.ok(&["code", "index"]);
    repo.ok(&["code", "tree"]);
    repo.ok(&["context"]);
    repo.ok(&["search", "ledger reconciliation", "--project-only"]);

    let task_json = repo.json(&[
        "task",
        "reconcile accounts",
        "--cwd",
        &repo.root().to_string_lossy(),
        "--json",
    ]);
    assert_eq!(task_json["query"], "reconcile accounts");
    assert!(task_json["tokens"].as_u64().unwrap() > 0);
    assert!(task_json["timings_ms"]["total"].is_u64());
    assert!(task_json["code"].as_array().unwrap().iter().any(|v| v.as_str().unwrap_or("").contains("reconcile_accounts")));
    assert!(task_json["rendered"].as_str().unwrap().contains("## Code"));

    if !mem_id.is_empty() {
        let short = mem_id.trim_matches(|c: char| !c.is_alphanumeric());
        if short.len() >= 6 {
            let _ = repo.call(&[
                "memory",
                "feedback",
                short,
                "--agent",
                "tester",
                "--helpful",
            ]);
        }
    }

    let tel_db = repo.0.join("data").join("telemetry.db");
    assert!(tel_db.is_file(), "telemetry.db should be created separately from memory.db");

    let stats_json = repo.json(&["stats", "--today", "--json"]);
    assert_eq!(stats_json["window"], "today");
    assert!(stats_json["total_calls"].as_u64().unwrap() >= 4);
    assert!(stats_json["total_cache_hits"].as_u64().unwrap() >= 1);
    let cmds = stats_json["commands"].as_array().unwrap();
    assert!(cmds.iter().any(|c| c["command"] == "task"));
    assert!(cmds.iter().any(|c| c["command"] == "context"));
    assert!(cmds.iter().any(|c| c["command"] == "search"));
    assert!(cmds.iter().any(|c| c["command"] == "code.tree"));

    let before_calls = stats_json["total_calls"].as_u64().unwrap();
    let suppressed = Command::new(env!("CARGO_BIN_EXE_aimem"))
        .current_dir(repo.root())
        .env("AIMEM_DATA_DIR", repo.0.join("data"))
        .env("AIMEM_NO_TELEMETRY", "1")
        .env_remove("AIMEM_INBOX_DIR")
        .args(["search", "ledger", "--project-only"])
        .output()
        .unwrap();
    assert!(suppressed.status.success());
    let stats_after = repo.json(&["stats", "--today", "--json"]);
    assert_eq!(stats_after["total_calls"].as_u64().unwrap(), before_calls);

    let text = repo.ok(&["stats", "--today"]);
    assert!(text.contains("AI Memory Stats (today"), "{text}");
}

#[test]
fn benchmark_auto_generate_suite_and_compare() {
    let repo = Repo::new();
    repo.write(
        "src/inventory.py",
        "def sync_warehouse_stock(items):\n    return len(items)\n\ndef calculate_reorder_point(rate, days):\n    return rate * days\n",
    );
    repo.write(
        "src/auth.py",
        "def refresh_session_token(tok):\n    return tok\n\ndef revoke_expired_sessions(xs):\n    return xs\n",
    );
    repo.write(
        "tests/test_inventory.py",
        "from src.inventory import sync_warehouse_stock\n\ndef test_sync():\n    assert sync_warehouse_stock([1]) == 1\n",
    );
    repo.commit();

    let suite_path = repo.0.join("suite.json");
    let baseline_path = repo.0.join("baseline.json");
    let regressed_path = repo.0.join("regressed.json");

    let run = repo.json(&[
        "benchmark",
        "--repo",
        &repo.root().to_string_lossy(),
        "--auto-generate",
        "10",
        "--export-suite",
        &suite_path.to_string_lossy(),
        "--out",
        &baseline_path.to_string_lossy(),
        "--warmup",
        "0",
        "--model",
        "off",
        "--json",
    ]);
    assert!(suite_path.is_file());
    assert!(baseline_path.is_file());
    assert!(run["summary"]["total_cases"].as_u64().unwrap() >= 6);
    assert!(run["summary"]["retrieval_cases"].as_u64().unwrap() >= 1);

    // Re-run from exported suite and compare against identical baseline.
    let cmp_ok = repo.json(&[
        "benchmark",
        "--suite",
        &suite_path.to_string_lossy(),
        "--compare",
        &baseline_path.to_string_lossy(),
        "--warmup",
        "0",
        "--model",
        "off",
        "--json",
    ]);
    assert!(cmp_ok["report"]["summary"]["total_cases"].as_u64().unwrap() >= 6);
    assert!(cmp_ok["comparison"]["deltas"].is_array());

    // Offline self-comparison must pass with zero regressions.
    let self_cmp = repo.json(&[
        "benchmark",
        "--compare",
        &baseline_path.to_string_lossy(),
        "--candidate",
        &baseline_path.to_string_lossy(),
        "--fail-on-regression",
        "--json",
    ]);
    assert_eq!(self_cmp["has_regression"], false);

    // Synthetic regressed report must fail with --fail-on-regression.
    let mut regressed: Value = serde_json::from_str(&fs::read_to_string(&baseline_path).unwrap()).unwrap();
    regressed["summary"]["hit_at_1"] = serde_json::json!(0.0);
    regressed["summary"]["mrr"] = serde_json::json!(0.0);
    regressed["summary"]["task_tokens_avg"] = serde_json::json!(9999.0);
    fs::write(&regressed_path, serde_json::to_string_pretty(&regressed).unwrap()).unwrap();

    let fail_out = repo.call(&[
        "benchmark",
        "--compare",
        &baseline_path.to_string_lossy(),
        "--candidate",
        &regressed_path.to_string_lossy(),
        "--fail-on-regression",
    ]);
    assert!(!fail_out.status.success(), "expected regression exit error: {fail_out:?}");
}

#[test]
fn typo_tolerance_doc_search_and_negative_rejection() {
    let repo = Repo::new();
    repo.write(
        "src/billing.py",
        "\"\"\"Handle invoice reconciliation and settlement rollbacks.\"\"\"\ndef execute_batch(rows):\n    return len(rows)\n",
    );
    repo.write(
        "src/scheduler.ts",
        "// Calendar recurrence exception handling for deleted occurrences\nexport function expandSeries(items: string[]) { return items; }\n",
    );
    repo.commit();
    repo.ok(&[
        "add",
        "Recurring calendar events store a single parent row and handle exceptions separately.",
        "--kind",
        "arch",
    ]);
    repo.ok(&["code", "index"]);

    // Typo recovery in both code task and memory search (no hardcoding).
    let typo_task = repo.ok(&["task", "reconciliaton settlement"]);
    assert!(
        typo_task.contains("billing.py"),
        "expected billing.py from docstring + typo: {typo_task}"
    );
    let typo_mem = repo.json(&["search", "calender recurrense", "--project-only", "--json"]);
    assert!(
        !typo_mem["items"].as_array().unwrap().is_empty(),
        "expected typo-recovered memory: {typo_mem}"
    );

    // Generic function name found strictly via its comment/docstring.
    let doc_task = repo.ok(&["task", "settlement rollbacks invoice"]);
    assert!(doc_task.contains("billing.py"), "{doc_task}");

    // Negative/gibberish queries with digits & generic suffix must return zero false positives.
    let neg = repo.json(&[
        "search",
        "zzqqxx_nonexistent_token_0_0_flux",
        "--project-only",
        "--json",
    ]);
    assert!(
        neg["items"].as_array().unwrap().is_empty(),
        "expected 0 false positives on gibberish query, got: {neg}"
    );
}

#[test]
fn swappable_64dim_model_works_with_preindexed_vectors() {
    let repo = Repo::new();
    repo.write(
        "src/archive.py",
        "def compress_stream(data):\n    return data\n\ndef paint_canvas(x):\n    return x\n",
    );
    repo.commit();

    let model_dir = repo.0.join("model64");
    fs::create_dir_all(&model_dir).unwrap();
    let vocab = serde_json::json!({
        "model": {
            "vocab": [
                ["▁архив", -1.0],
                ["▁compress", -1.0],
                ["▁stream", -1.0],
                ["▁paint", -1.0],
                ["▁canvas", -1.0]
            ]
        }
    });
    fs::write(model_dir.join("tokenizer.json"), vocab.to_string()).unwrap();
    let header = serde_json::json!({
        "embeddings": {"dtype": "F32", "shape": [5, 64], "data_offsets": [0, 1280]}
    })
    .to_string();
    let mut data = (header.len() as u64).to_le_bytes().to_vec();
    data.extend(header.as_bytes());
    for axis in [0usize, 0, 0, 1, 1] {
        let mut row = vec![0.0f32; 64];
        row[axis] = 1.0;
        for v in row {
            data.extend(v.to_le_bytes());
        }
    }
    fs::write(model_dir.join("model.safetensors"), &data).unwrap();

    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_aimem"))
            .current_dir(repo.root())
            .env("AIMEM_DATA_DIR", repo.0.join("data"))
            .env("AIMEM_MODEL_DIR", &model_dir)
            .env_remove("AIMEM_INBOX_DIR")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };

    run(&[
        "add",
        "First unrelated startup paragraph. Second note explains archive compression pipeline. Third note about UI icons.",
        "--kind",
        "arch",
    ]);
    run(&["code", "index"]);
    let task = run(&["task", "архив"]);
    assert!(
        task.contains("compress_stream"),
        "expected 64-dim pre-indexed vector hit: {task}"
    );
    let mem = run(&["search", "архив", "--project-only"]);
    assert!(
        mem.contains("compression pipeline"),
        "expected chunked cross-lingual memory hit: {mem}"
    );
}

#[test]
fn smart_context_delta_and_tight_task_budget() {
    let repo = Repo::new();
    repo.write(
        "src/orders.py",
        "def process_order(order_id):\n    return order_id\n",
    );
    repo.write(
        "tests/test_orders.py",
        "from src.orders import process_order\n\ndef test_order():\n    assert process_order(1) == 1\n",
    );
    repo.commit();
    repo.ok(&[
        "add",
        "Always validate order permissions before writing state to SQLite.",
        "--pin",
    ]);
    for i in 0..8 {
        repo.ok(&[
            "add",
            &format!(
                "Project architecture note {i} explaining background sync retry policies and storage limits. Additional detail {i} repeated for budgeting."
            ),
            "--kind",
            "arch",
        ]);
    }
    // Near-duplicate of note 0 should be removed in --smart mode.
    repo.ok(&[
        "add",
        "Project architecture note 0 explaining background sync retry policies and storage limits.",
        "--kind",
        "note",
    ]);

    let smart_out = repo.call(&["context", "--smart", "--tokens"]);
    assert!(smart_out.status.success(), "{smart_out:?}");
    let smart_text = String::from_utf8(smart_out.stdout).unwrap();
    let smart_tok = tiktoken_rs::o200k_base_singleton().count_ordinary(&smart_text);
    assert!(smart_tok <= 500, "expected <=500 tokens, got {smart_tok}:\n{smart_text}");
    assert!(smart_text.contains("## Core Context"), "{smart_text}");

    // Delta workflow: call 1 delivers, call 2 reports no changes, call 3 delivers only new memory.
    let d1 = repo.ok(&["context", "--smart", "--delta", "--session", "s-test"]);
    assert!(d1.contains("validate order permissions"), "{d1}");
    let d2 = repo.ok(&["context", "--smart", "--delta", "--session", "s-test"]);
    assert!(d2.contains("No context changes"), "{d2}");
    repo.ok(&[
        "add",
        "Brand new decision about idempotent order cancellation tokens.",
        "--kind",
        "decision",
    ]);
    let d3 = repo.ok(&["context", "--smart", "--delta", "--session", "s-test"]);
    assert!(d3.contains("order cancellation"), "{d3}");
    assert!(!d3.contains("validate order permissions"), "{d3}");

    // Reset session restores full smart context.
    let d4 = repo.ok(&[
        "context",
        "--smart",
        "--delta",
        "--reset-session",
        "--session",
        "s-test",
    ]);
    assert!(d4.contains("validate order permissions"), "{d4}");

    // Tight task budget <= 250 tokens keeps Code & Memory.
    let task_out = repo.call(&["task", "process order permissions", "--budget", "250", "--tokens"]);
    assert!(task_out.status.success(), "{task_out:?}");
    let task_text = String::from_utf8(task_out.stdout).unwrap();
    let task_tok = tiktoken_rs::o200k_base_singleton().count_ordinary(&task_text);
    assert!(task_tok <= 250, "expected <=250 tokens, got {task_tok}:\n{task_text}");
    assert!(task_text.contains("## Code"), "{task_text}");
    assert!(task_text.contains("## Memory"), "{task_text}");
}

#[test]
fn daemon_lifecycle_cache_invalidation_and_fallback() {
    struct StopGuard(PathBuf);
    impl Drop for StopGuard {
        fn drop(&mut self) {
            let _ = Command::new(env!("CARGO_BIN_EXE_aimem"))
                .env("AIMEM_DATA_DIR", &self.0)
                .env_remove("AIMEM_INBOX_DIR")
                .args(["daemon", "stop"])
                .output();
        }
    }

    let repo = Repo::new();
    repo.write(
        "src/payments.py",
        "def charge_invoice(amount):\n    return amount\n",
    );
    repo.commit();
    repo.ok(&[
        "add",
        "Payments must verify idempotency keys before charging invoices.",
        "--kind",
        "arch",
    ]);
    repo.ok(&["code", "index"]);

    let _stop = StopGuard(repo.0.join("data"));
    let started = repo.ok(&["daemon", "start"]);
    assert!(started.contains("Daemon started") || started.contains("already running"), "{started}");

    let status = repo.json(&["daemon", "status", "--json"]);
    assert_eq!(status["running"], true, "{status}");

    // Warm up and hit query cache on repeated queries.
    let t1 = repo.json(&[
        "task",
        "charge invoice",
        "--cwd",
        &repo.root().to_string_lossy(),
        "--json",
    ]);
    assert!(t1["code"].as_array().unwrap().iter().any(|v| v.as_str().unwrap_or("").contains("charge_invoice")));

    let t2 = repo.json(&[
        "task",
        "charge invoice",
        "--cwd",
        &repo.root().to_string_lossy(),
        "--json",
    ]);
    assert_eq!(t1["rendered"], t2["rendered"]);

    let callers = ["code", "callers", "charge_invoice", "--json"];
    assert_eq!(repo.json(&callers), repo.json(&callers));
    let compact = repo.json(&["task", "charge invoice", "--code-only", "--json"]);
    assert_eq!(compact["code"], t1["code"]);
    for key in ["tests", "dependencies", "memories", "bugs", "git"] {
        assert_eq!(compact[key], serde_json::json!([]));
    }
    let status_after = repo.json(&["daemon", "status", "--json"]);
    assert!(status_after["query_cache_hits"].as_u64().unwrap() >= 1, "{status_after}");

    // Smart context, search, tree, and brief work through daemon.
    let ctx = repo.ok(&["context", "--smart"]);
    assert!(ctx.contains("idempotency keys"), "{ctx}");
    let srch = repo.ok(&["search", "idempotency keys", "--project-only"]);
    assert!(srch.contains("idempotency keys"), "{srch}");
    let tree = repo.ok(&["code", "tree"]);
    assert!(tree.contains("Project tree:"), "{tree}");
    let brief = repo.ok(&["code", "brief", "charge_invoice"]);
    assert!(brief.contains("charge_invoice"), "{brief}");

    // Adding a memory invalidates query cache immediately (memory.db / wal stamp).
    repo.ok(&[
        "add",
        "New refund policy note for partial invoice refunds.",
        "--kind",
        "decision",
    ]);
    let srch_new = repo.ok(&["search", "partial invoice refunds", "--project-only"]);
    assert!(srch_new.contains("partial invoice refunds"), "{srch_new}");

    // Stop daemon and verify transparent fallback works identically.
    let stopped = repo.ok(&["daemon", "stop"]);
    assert!(stopped.contains("stopped") || stopped.contains("not running"), "{stopped}");
    let fallback = repo.json(&["daemon", "status", "--json"]);
    assert_eq!(fallback["running"], false, "{fallback}");
    let direct = repo.ok(&["search", "partial invoice refunds", "--project-only"]);
    assert!(direct.contains("partial invoice refunds"), "{direct}");
}

#[test]
fn stage5_architecture_trace_impact_explain_and_dependencies_cli() {
    let repo = Repo::new();
    repo.write(".env.example", "SYNC_ENDPOINT=https://example.invalid\n");
    repo.write(
        "backend/service.py",
        "def compute_total():\n    return 42\n",
    );
    repo.write(
        "backend/api.py",
        "import os\nfrom backend.service import compute_total\n@router.get('/api/orders/{id}')\ndef get_order(id):\n    _ = os.getenv('SYNC_ENDPOINT')\n    return compute_total()\n",
    );
    repo.write(
        "frontend/orders.ts",
        "export async function fetchOrder(id: string) {\n  return fetch(`/api/orders/${id}`);\n}\n",
    );
    repo.commit();

    let arch = repo.json(&["code", "architecture", "--json"]);
    assert!(arch["resolved_imports"].as_u64().unwrap() >= 1, "{arch}");
    assert!(
        arch["api_links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["route"] == "/api/orders/{}"),
        "{arch}"
    );

    let exp = repo.ok(&["code", "explain", "backend/api.py"]);
    assert!(exp.contains("api/handler") && exp.contains("SYNC_ENDPOINT"), "{exp}");

    let tr = repo.json(&["code", "trace", "compute_total", "--json"]);
    assert!(
        tr["upstream"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["file"] == "backend/api.py"),
        "{tr}"
    );

    let imp = repo.json(&["code", "impact", "compute_total", "--json"]);
    assert!(
        imp["reached_endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e.as_str().unwrap_or("").contains("/api/orders/{}")),
        "{imp}"
    );

    let deps = repo.json(&["code", "dependencies", "frontend/orders.ts", "--json"]);
    assert!(!deps["api_links"].as_array().unwrap().is_empty(), "{deps}");
}

#[test]
fn stage6_memory_verify_conflicts_consolidate_history_bind_and_suggest() {
    let repo = Repo::new();
    repo.write("app.py", "def calculate_tax():\n    return 1\n");
    repo.commit();

    // Conflicts (near-overlap opposite polarity)
    let _ = repo.ok(&["add", "Always enable automatic cache invalidation on writes", "--kind", "decision"]);
    let _ = repo.ok(&["add", "Never enable automatic cache invalidation on writes", "--kind", "decision"]);
    let conf = repo.json(&["memory", "conflicts", "--json"]);
    assert!(!conf["conflicts"].as_array().unwrap().is_empty(), "{conf}");

    // Consolidate dry-run and apply
    let _ = repo.ok(&["add", "Database migrations must run idempotently during server startup", "--kind", "arch"]);
    let _ = repo.ok(&["add", "Database migrations must always run idempotently during server startup", "--kind", "arch"]);
    let dry = repo.json(&["memory", "consolidate", "--json"]);
    assert!(!dry["clusters"].as_array().unwrap().is_empty(), "{dry}");
    let applied = repo.json(&["memory", "consolidate", "--apply", "--json"]);
    assert_eq!(applied["applied"], true, "{applied}");
    let keep_id = applied["clusters"][0]["keep"].as_str().unwrap().to_string();
    let hist = repo.json(&["memory", "history", &keep_id, "--json"]);
    assert!(!hist["supersedes"].as_array().unwrap().is_empty(), "{hist}");

    // Bind & verify
    let _ = repo.ok(&["memory", "bind", &keep_id, "--symbol", "app.py::calculate_tax"]);
    let ver = repo.json(&["memory", "verify", "--json"]);
    assert!(ver["checked"].as_u64().unwrap() >= 1, "{ver}");

    // Suggest after change
    repo.write("app.py", "def calculate_tax():\n    return 2\n");
    let sug = repo.json(&["memory", "suggest", "--json"]);
    assert!(!sug["suggestions"].as_array().unwrap().is_empty(), "{sug}");
}

#[test]
fn stage7_checks_detect_diagnose_diff_and_enriched_readiness() {
    let repo = Repo::new();
    repo.write("pyproject.toml", "[tool.pytest.ini_options]\ntestpaths = [\"tests\"]\n[tool.mypy]\nstrict = true\n");
    repo.write("go.mod", "module example.com/demo\n\ngo 1.22\n");
    repo.write("src/handler.py", "def handle():\n    return 1\n");
    repo.write("tests/test_handler.py", "def test_handle():\n    assert True\n");
    repo.commit();

    let det = repo.json(&["checks", "detect", "--json"]);
    let cmds: Vec<&str> = det["suites"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["command"].as_str())
        .collect();
    assert!(cmds.iter().any(|c| c.contains("pytest")), "{det}");
    assert!(cmds.iter().any(|c| c.contains("mypy")), "{det}");
    assert!(cmds.iter().any(|c| c.contains("go test")), "{det}");

    let _ = repo.ok(&[
        "add",
        "TypeError in src/handler.py caused by missing None guard before handle()",
        "--kind",
        "bug",
    ]);
    let log = repo.0.join("fail.log");
    fs::write(
        &log,
        "src/handler.py:12: error: TypeError missing None guard in handle()\n",
    )
    .unwrap();
    let diag = repo.json(&["checks", "diagnose", "--log", &log.to_string_lossy(), "--json"]);
    assert!(diag["categories"]["type"].as_u64().unwrap_or(0) >= 1, "{diag}");
    assert!(
        diag["locations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l.as_str().unwrap_or("").contains("src/handler.py:12")),
        "{diag}"
    );
    assert!(!diag["known_causes"].as_array().unwrap().is_empty(), "{diag}");

    let ready = repo.json(&["release", "readiness", "--advisory"]);
    assert!(ready.get("risk").is_some(), "{ready}");
    assert!(ready.get("affected_modules").is_some(), "{ready}");
    assert!(ready.get("manual_review_files").is_some(), "{ready}");
    assert_eq!(ready["local_ready"], false, "{ready}");
}

#[test]
fn stage8_mcp_server_handoff_session_reads_and_dedup() {
    use std::io::Write;
    use std::process::Stdio;
    let repo = Repo::new();
    repo.write("src/app.py", "def run_job():\n    return 1\n");
    repo.commit();

    // CLI handoff lifecycle
    let saved_h = repo.json(&[
        "handoff",
        "save",
        "Finish retry logic",
        "--summary",
        "Added backoff stub",
        "--next-steps",
        "Wire unit tests",
        "--files",
        "src/app.py",
        "--symbols", "src/app.py#run_job",
        "--fact", "Queue drains serially",
        "--decision", "Bound retries",
        "--attempt", "Busy wait failed",
        "--test", "test_queue",
        "--agent", "cursor",
    ]);
    let hid = saved_h["id"].as_str().unwrap().to_string();
    let listed = repo.json(&["handoff", "list", "--json"]);
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
    let report = repo.json(&["handoff", "claim", &hid, "--agent", "claude"]);
    assert_eq!(report["verified_targets"], 2);
    assert_eq!(report["notes"]["facts"][0], "Queue drains serially");
    assert_eq!(report["notes"]["decisions"][0], "Bound retries");
    assert_eq!(report["notes"]["attempts"][0], "Busy wait failed");
    assert_eq!(report["notes"]["tests"][0], "test_queue");
    assert!(!repo.call(&["handoff", "claim", &hid, "--agent", "other"]).status.success());
    assert!(!repo.call(&["handoff", "done", &hid, "--agent", "other"]).status.success());
    let other = repo.json(&["handoff", "save", "Overlap", "--symbols", "src/app.py#run_job"]);
    assert_eq!(other["conflicts"][0]["id"], hid);
    assert_eq!(other["conflicts"][0]["symbols"][0], "src/app.py#run_job");
    let other_id = other["id"].as_str().unwrap();
    repo.write("src/app.py", "def run_job():\n    return 2\n");
    let review = repo.json(&["handoff", "inspect", other_id]);
    assert_eq!(review["changes"][0]["preview"][0], "    return 2");
    assert_eq!(review["status"], "open");
    let claimed = repo.json(&["handoff", "claim", other_id, "--agent", "reviewer"]);
    assert_eq!(claimed["changes"], review["changes"]);
    repo.ok(&["handoff", "done", other_id, "--agent", "reviewer"]);
    repo.write("src/app.py", "def run_job():\n    return 1\n");
    let _ = repo.ok(&["handoff", "done", &hid, "--agent", "claude"]);
    assert!(repo.json(&["handoff", "list", "--json"]).as_array().unwrap().is_empty());

    // CLI session read tracking
    let _ = repo.ok(&["session", "mark-read", "src/app.py", "--session", "s8"]);
    let reads = repo.json(&["session", "reads", "--session", "s8", "--json"]);
    assert!(reads["files"].get("src/app.py").is_some(), "{reads}");
    let _ = repo.ok(&["session", "reset", "--session", "s8"]);
    let reads_after = repo.json(&["session", "reads", "--session", "s8", "--json"]);
    assert!(reads_after["files"].as_object().unwrap().is_empty(), "{reads_after}");

    // Stdio MCP server round-trip + repeat-query dedup
    let mut child = Command::new(env!("CARGO_BIN_EXE_aimem"))
        .current_dir(repo.root())
        .env("AIMEM_DATA_DIR", repo.0.join("data"))
        .env_remove("AIMEM_INBOX_DIR")
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let cwd = repo.root().to_string_lossy().to_string();
    let msgs = [
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}),
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"aimem_add","arguments":{"content":"MCP smoke fact alpha","kind":"decision","cwd":cwd}}}),
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"aimem_search","arguments":{"query":"MCP smoke fact alpha","project_only":true,"cwd":cwd}}}),
        serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"aimem_search","arguments":{"query":"MCP smoke fact alpha","project_only":true,"cwd":cwd}}}),
        serde_json::json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"aimem_handoff","arguments":{"action":"save","title":"MCP handoff","agent":"codex","cwd":cwd}}}),
        serde_json::json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"aimem_code_architecture","arguments":{"cwd":cwd}}}),
        serde_json::json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"aimem_context","arguments":{"query":"MCP smoke fact alpha","cwd":cwd}}}),
        serde_json::json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"aimem_add","arguments":{"content":"MCP global pref beta","kind":"pref","global":true,"cwd":cwd}}}),
    ];
    for m in msgs {
        writeln!(stdin, "{m}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{:?}", String::from_utf8_lossy(&out.stderr));
    let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).expect(l))
        .collect();
    assert_eq!(lines.len(), 9, "expected 9 responses (notification skipped): {lines:?}");
    let tool_names: Vec<&str> = lines[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(tool_names.contains(&"aimem_task") && tool_names.contains(&"aimem_handoff") && tool_names.contains(&"aimem_code_architecture"));
    assert!(lines[3]["result"]["content"][0]["text"].as_str().unwrap().contains("MCP smoke fact alpha"));
    assert!(lines[4]["result"]["content"][0]["text"].as_str().unwrap().contains("[dedup:"));
    assert!(lines[6]["result"]["content"][0]["text"].as_str().unwrap().contains("Architecture:"));
    let ctx_text = lines[7]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(ctx_text.contains("MCP smoke fact alpha"), "MCP aimem_context must return saved memories: {ctx_text}");
    assert!(lines[8]["result"]["content"][0]["text"].as_str().unwrap().contains("-> global"));
}

#[test]
fn code_inspect_cli_and_mcp_work() {
    use std::io::Write;
    use std::process::Stdio;
    let repo = Repo::new();
    repo.write(
        "src/alpha.py",
        "def compute_alpha(items):\n    total = 0\n    for item in items:\n        if item > 10:\n            total += item * 2\n        else:\n            total += item + 1\n    return total\n",
    );
    repo.write(
        "src/beta.py",
        "def compute_beta(values):\n    acc = 1\n    for val in values:\n        if val > 99:\n            acc += val * 3\n        else:\n            acc += val + 5\n    return acc\n",
    );
    repo.git(&["add", "."]);
    repo.git(&["commit", "-q", "-m", "init"]);

    let _ = repo.ok(&["code", "index"]);

    let out_file = repo.ok(&["code", "outline", "src/alpha.py"]);
    assert!(out_file.contains("compute_alpha") && out_file.contains("L1-L"), "{out_file}");

    let out_repo = repo.ok(&["code", "outline", "--min-lines", "5"]);
    assert!(out_repo.contains("compute_alpha") && out_repo.contains("compute_beta"), "{out_repo}");

    let srch = repo.ok(&["code", "search", "total", "acc", "--mode", "count"]);
    assert!(srch.contains("src/alpha.py") && srch.contains("src/beta.py"), "{srch}");

    let srch_glob = repo.ok(&["code", "search", "compute", "--glob", "*.py", "--exclude", "*beta.py", "--mode", "files"]);
    assert!(srch_glob.contains("src/alpha.py") && !srch_glob.contains("src/beta.py"), "{srch_glob}");

    let dup_ast = repo.ok(&["code", "duplicates", "--tier", "ast", "--limit", "10"]);
    assert!(dup_ast.contains("[ast-clone]"), "{dup_ast}");

    let sl1 = repo.ok(&["code", "slice", "src/alpha.py:1-3", "--session", "insp1"]);
    assert!(sl1.contains("def compute_alpha"), "{sl1}");
    let sl2 = repo.ok(&["code", "slice", "src/alpha.py:1-3", "--session", "insp1"]);
    assert!(sl2.contains("[already read in session (unchanged)]"), "{sl2}");
    let sl_other = repo.ok(&["code", "slice", "src/alpha.py:4-8", "--session", "insp1"]);
    assert!(
        sl_other.contains("if item > 10") && !sl_other.contains("[already read"),
        "different range should not be deduped: {sl_other}"
    );
    let sl3 = repo.ok(&["code", "slice", "src/alpha.py:1-3", "--session", "insp1", "--force"]);
    assert!(sl3.contains("def compute_alpha"), "{sl3}");

    // MCP round-trip for the 4 new tools
    let mut child = Command::new(env!("CARGO_BIN_EXE_aimem"))
        .current_dir(repo.root())
        .env("AIMEM_DATA_DIR", repo.0.join("data"))
        .env_remove("AIMEM_INBOX_DIR")
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let cwd = repo.root().to_string_lossy().to_string();
    let msgs = [
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}),
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"aimem_code_outline","arguments":{"files":["src/alpha.py"],"cwd":cwd}}}),
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"aimem_code_search","arguments":{"queries":[{"pattern":"compute_alpha","mode":"count"},{"pattern":"compute_beta","mode":"files"}],"cwd":cwd}}}),
        serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"aimem_code_slice","arguments":{"specs":["src/alpha.py:1-4"],"session":"mcp-s1","cwd":cwd}}}),
        serde_json::json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"aimem_code_slice","arguments":{"specs":["src/alpha.py:1-4"],"session":"mcp-s1","cwd":cwd}}}),
        serde_json::json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"aimem_code_duplicates","arguments":{"tier":"ast","threshold":0.72,"limit":10,"cwd":cwd}}}),
    ];
    for m in msgs {
        writeln!(stdin, "{m}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{:?}", String::from_utf8_lossy(&out.stderr));
    let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).expect(l))
        .collect();
    assert_eq!(lines.len(), 7, "{lines:?}");
    let tools: Vec<&str> = lines[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for expected in [
        "aimem_code_outline",
        "aimem_code_search",
        "aimem_code_slice",
        "aimem_code_duplicates",
    ] {
        assert!(tools.contains(&expected), "missing MCP tool {expected}: {tools:?}");
    }
    assert!(lines[2]["result"]["content"][0]["text"].as_str().unwrap().contains("compute_alpha"));
    let srch_txt = lines[3]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(srch_txt.contains("src/alpha.py") && srch_txt.contains("src/beta.py"), "{srch_txt}");
    assert!(lines[4]["result"]["content"][0]["text"].as_str().unwrap().contains("def compute_alpha"));
    assert!(lines[5]["result"]["content"][0]["text"].as_str().unwrap().contains("[already read in session (unchanged)]"));
    let dup_txt = lines[6]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(dup_txt.contains("[ast-clone]"), "expected [ast-clone] in MCP duplicates: {dup_txt}");
}

#[test]
fn task_output_modes_and_macro_callers() {
    let repo = Repo::new();
    repo.write("src/lib.rs", "fn fetch_metric() -> i32 { 4 }\n");
    repo.write("src/client.rs", "\nfn report() { check!(fetch_metric()); }\n");
    repo.commit();
    repo.ok(&["add", "Fetch metric only after validating the sensor"]);
    repo.ok(&["add", "Metric dashboard unrelated examples"]);
    let only = repo.ok(&["task", "fetch_metric", "--code-only"]);
    assert!(only.contains("fetch_metric") && only.matches("## ").count() == 1, "{only}");
    assert!(!repo.call(&["task", "fetch_metric", "--code-only", "--full"]).status.success());
    let full = repo.json(&["task", "fetch_metric", "--full", "--json"]);
    assert!(full["dependencies"].as_array().unwrap().iter().any(|e| e.as_str().unwrap().contains("report")));
    let filtered = repo.json(&["task", "fetch metric sensor validation", "--json"]);
    let facts = filtered["memories"].to_string();
    assert!(facts.contains("sensor") && !facts.contains("dashboard"), "{facts}");
    let calls = repo.json(&["code", "callers", "fetch_metric", "--json"]);
    assert_eq!(calls["total"], 1);
    assert_eq!(calls["items"][0]["line"], 2);
}
