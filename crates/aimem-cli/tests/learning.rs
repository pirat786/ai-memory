use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "aimem-learning-{name}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let repo = path.join("repo");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::create_dir_all(path.join("data")).unwrap();
        fs::write(repo.join(".gitignore"), "Cargo.lock\ntarget/\n").unwrap();
        fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname=\"sample\"\nversion=\"0.0.1\"\nedition=\"2021\"\n",
        )
        .unwrap();
        fs::write(
            repo.join("src/lib.rs"),
            "pub fn calibrate(x: i32) -> i32 { x + 1 }\n#[test]\nfn cal_ok() { assert_eq!(calibrate(1), 2); }\n",
        )
        .unwrap();
        let f = Self(path);
        f.git(&["init", "-q"]);
        f.git(&["add", "."]);
        f.git(&["commit", "-qm", "init"]);
        f
    }

    fn git(&self, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(self.0.join("repo"))
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aimem"));
        cmd.current_dir(self.0.join("repo"))
            .env("AIMEM_DATA_DIR", self.0.join("data"))
            .env("AIMEM_NO_DAEMON", "1")
            .env("CARGO_TARGET_DIR", self.0.join("build"))
            .env_remove("AIMEM_SESSION_ID")
            .env_remove("AIMEM_INBOX_DIR")
            .env_remove("AIMEM_NO_TELEMETRY")
            .env_remove("AIMEM_TRIAL_MODEL");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn trial_works_on_dirty_worktree_links_check_evidence_and_guards_duplicates() {
    let f = Fixture::new("trial");
    // Fresh project utility report does not create utility.sqlite.
    let empty_out = f.run(&["memory", "utility"]);
    assert!(empty_out.status.success(), "{empty_out:?}");
    let empty_json: Value = serde_json::from_slice(&empty_out.stdout).unwrap();
    assert_eq!(empty_json, json!({"memories": []}));
    assert!(!f.0.join("data/reports").exists());

    // Add a durable project memory referencing `calibrate`.
    let added = f.run(&[
        "add",
        "Always calibrate sensor offset before scaling.",
        "--kind",
        "decision",
        "--agent",
        "fixture",
    ]);
    assert!(added.status.success(), "{added:?}");
    let added_text = String::from_utf8_lossy(&added.stdout);
    let mem_id = added_text
        .split('#')
        .nth(1)
        .unwrap()
        .split(']')
        .next()
        .unwrap()
        .to_string();

    // Dirty the worktree to exercise the canonicalized root fingerprint fix.
    fs::write(f.0.join("repo/notes.txt"), "dirty worktree\n").unwrap();

    // Trials are rejected when telemetry is disabled.
    let disabled = f
        .cmd()
        .env("AIMEM_NO_TELEMETRY", "1")
        .env("AIMEM_TRIAL_MODEL", "fixture-m1")
        .args([
            "task",
            "calibrate",
            "--budget",
            "400",
            "--session",
            "s-off",
            "--trial",
            "exp-off",
        ])
        .output()
        .unwrap();
    assert!(!disabled.status.success());

    // Treatment arm on dirty worktree succeeds.
    let treat = f
        .cmd()
        .env("AIMEM_TRIAL_MODEL", "fixture-m1")
        .args([
            "task",
            "calibrate",
            "--budget",
            "400",
            "--session",
            "s-a",
            "--trial",
            "exp1",
        ])
        .output()
        .unwrap();
    assert!(
        treat.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&treat.stderr)
    );
    let treat_out = String::from_utf8_lossy(&treat.stdout);
    assert!(treat_out.contains("calibrate"), "{treat_out}");

    // Duplicate treatment arm is rejected cleanly (not raw SQLite error).
    let dup = f
        .cmd()
        .env("AIMEM_TRIAL_MODEL", "fixture-m1")
        .args([
            "task",
            "calibrate",
            "--budget",
            "400",
            "--session",
            "s-dup",
            "--trial",
            "exp1",
        ])
        .output()
        .unwrap();
    assert!(!dup.status.success());
    let dup_err = String::from_utf8_lossy(&dup.stderr);
    assert!(dup_err.contains("duplicate arm"), "{dup_err}");

    // Control arm omits the memory and strips the orphaned `## Memory` heading.
    let ctrl = f
        .cmd()
        .env("AIMEM_TRIAL_MODEL", "fixture-m1")
        .args([
            "task",
            "calibrate",
            "--budget",
            "400",
            "--session",
            "s-b",
            "--trial",
            "exp1",
            "--omit-memory",
            &mem_id,
        ])
        .output()
        .unwrap();
    assert!(
        ctrl.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ctrl.stderr)
    );
    let ctrl_out = String::from_utf8_lossy(&ctrl.stdout);
    assert!(!ctrl_out.contains("Always calibrate sensor offset"), "{ctrl_out}");
    assert!(!ctrl_out.contains("## Memory"), "{ctrl_out}");

    // Link check evidence using explicit --session flag on `checks run`.
    for sess in ["s-a", "s-b"] {
        let chk = f.run(&["checks", "run", "--all", "--jobs", "1", "--session", sess]);
        assert!(
            chk.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&chk.stderr)
        );
    }

    let report_out = f.run(&["memory", "utility"]);
    assert!(report_out.status.success(), "{report_out:?}");
    let report: Value = serde_json::from_slice(&report_out.stdout).unwrap();
    let rows = report["memories"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{report}");
    assert_eq!(rows[0]["checked"], 1, "{report}");
    assert_eq!(rows[0]["passed"], 1, "{report}");
    assert_eq!(rows[0]["ties"], 1, "{report}");
}

#[test]
fn mcp_handles_null_handoff_notes_regressions_and_utility() {
    let f = Fixture::new("mcp");
    let mut server = f
        .cmd()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let calls = [
        (
            "aimem_handoff",
            json!({
                "action": "save",
                "title": "null notes test",
                "files": ["src/lib.rs"],
                "symbols": null,
                "facts": null,
                "decisions": null,
                "attempts": null,
                "tests": null,
                "agent": "mcp-test"
            }),
        ),
        ("aimem_checks_regressions", json!({})),
        ("aimem_memory_utility", json!({})),
    ];
    for (i, (name, args)) in calls.iter().enumerate() {
        let req = json!({
            "jsonrpc": "2.0",
            "id": i + 1,
            "method": "tools/call",
            "params": {"name": name, "arguments": args}
        });
        writeln!(stdin, "{req}").unwrap();
    }
    drop(stdin);
    let out = server.wait_with_output().unwrap();
    assert!(out.status.success());
    let replies: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(replies.len(), 3);
    for r in &replies {
        assert_eq!(r["result"]["isError"], false, "{r}");
    }
    let reg: Value =
        serde_json::from_str(replies[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(reg, json!([]));
    let util: Value =
        serde_json::from_str(replies[2]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(util, json!({"memories": []}));
}
