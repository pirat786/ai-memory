use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "aimem-slice-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap()
        ));
        fs::create_dir(&path).unwrap();
        for dir in ["one", "two"] {
            let root = path.join(dir);
            fs::create_dir(&root).unwrap();
            for args in [
                vec!["init", "-q"],
                vec![
                    "remote",
                    "add",
                    "origin",
                    "https://example.org/shared/fixture.git",
                ],
            ] {
                assert!(Command::new("git")
                    .current_dir(&root)
                    .args(args)
                    .status()
                    .unwrap()
                    .success());
            }
            let source: String = (1..=100)
                .map(|i| format!("def sample_{i:03}(): return '{i:03}'\n"))
                .collect();
            fs::write(root.join("alpha.py"), source).unwrap();
            fs::write(root.join("beta.py"), "def other(): return 'β'\n").unwrap();
        }
        Self(path)
    }

    fn cmd(&self, dir: &str) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aimem"));
        cmd.current_dir(self.0.join(dir))
            .env("AIMEM_DATA_DIR", self.0.join("data"))
            .env("AIMEM_NO_DAEMON", "1")
            .env_remove("AIMEM_INBOX_DIR")
            .env_remove("AIMEM_SESSION_ID");
        cmd
    }

    fn run(&self, dir: &str, args: &[&str]) -> String {
        let out = self.cmd(dir).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn page(&self, dir: &str, session: &str, spec: &str) -> Value {
        serde_json::from_str(&self.run(
            dir,
            &["code", "slice", spec, "--session", session, "--json"],
        ))
        .unwrap()
    }

    fn mcp(&self, calls: &[(&str, Value)]) -> Vec<String> {
        let mut server = self
            .cmd("one")
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = server.stdin.take().unwrap();
        for (i, (tool, args)) in calls.iter().enumerate() {
            let request = json!({"jsonrpc":"2.0","id":i+1,"method":"tools/call","params":{"name":tool,"arguments":args}});
            writeln!(stdin, "{request}").unwrap();
        }
        drop(stdin);
        let out = server.wait_with_output().unwrap();
        assert!(out.status.success());
        let replies: Vec<_> = String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(|line| {
                let r: Value = serde_json::from_str(line).unwrap();
                assert_eq!(r["result"]["isError"], false, "{line}");
                r["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(replies.len(), calls.len());
        replies
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn truncated_text_delivers_every_line_once_across_cli_and_json() {
    let f = Fixture::new();
    let first = f.run(
        "one",
        &[
            "code",
            "slice",
            "alpha.py:1-100",
            "beta.py:1",
            "--session",
            "short",
            "--max-chars",
            "240",
        ],
    );
    assert!(
        first.contains("[continue: alpha.py:") && first.contains("[continue: beta.py:1-1]"),
        "{first}"
    );
    let count = first.matches("def sample_").count();
    assert!(count > 0 && count < 100);
    let next = f.page("one", "short", "alpha.py:1-100");
    assert_eq!(next["slices"][0]["chunks"][0]["start"], count + 1);
    assert_eq!(next["delivered_lines"], 100 - count);
    assert_eq!(next["remaining"], json!([]));
    assert_eq!(f.page("one", "short", "beta.py:1")["delivered_lines"], 1);
    assert_eq!(
        f.page("one", "short", "alpha.py:1-100")["delivered_lines"],
        0
    );
}

#[test]
fn coverage_survives_force_and_is_scoped_to_session_worktree_and_contents() {
    let f = Fixture::new();
    let a = f.page("one", "s", "alpha.py:2-4,9-10");
    assert_eq!(a["delivered_lines"], 5);
    let b = f.page("one", "s", "alpha.py:1-12");
    assert_eq!(b["delivered_lines"], 7);
    assert_eq!(b["slices"][0]["chunks"].as_array().unwrap().len(), 3);
    assert_eq!(f.page("two", "s", "alpha.py:1-12")["delivered_lines"], 12);
    assert_eq!(f.page("one", "t", "alpha.py:1-12")["delivered_lines"], 12);
    assert!(f
        .run(
            "one",
            &["code", "slice", "alpha.py:4-5", "--session", "s", "--force"]
        )
        .contains("sample_004"));
    assert_eq!(f.page("one", "s", "alpha.py:1-12")["delivered_lines"], 0);
    f.run("one", &["session", "reset", "--session", "s"]);
    assert_eq!(f.page("one", "s", "alpha.py:1-12")["delivered_lines"], 12);
    assert_eq!(f.page("two", "s", "alpha.py:1-12")["delivered_lines"], 0);
    let path = f.0.join("one/alpha.py");
    fs::write(
        &path,
        fs::read_to_string(&path)
            .unwrap()
            .replace("sample_001", "sample_xyz"),
    )
    .unwrap();
    assert_eq!(f.page("one", "s", "alpha.py:1-12")["delivered_lines"], 12);
    f.run(
        "one",
        &["session", "mark-read", "alpha.py", "--session", "s"],
    );
    assert_eq!(f.page("one", "s", "alpha.py:13-20")["delivered_lines"], 0);
}

#[test]
fn mcp_explanation_is_not_a_read_and_implicit_sessions_are_independent() {
    let f = Fixture::new();
    let call = ("aimem_code_slice", json!({"specs":["alpha.py:1-2"]}));
    let responses = f.mcp(&[
        ("aimem_code_explain", json!({"file":"alpha.py"})),
        call.clone(),
        call.clone(),
        ("aimem_session_read", json!({"action":"reset"})),
        call.clone(),
    ]);
    assert!(responses[1].contains("def sample_001"));
    assert!(responses[2].contains("already read"));
    assert!(responses[4].contains("def sample_001"));
    assert!(f.mcp(&[call])[0].contains("def sample_001"));
}

#[test]
fn long_single_line_is_not_marked_and_explicit_remainder_is_replayable() {
    let f = Fixture::new();
    fs::write(f.0.join("one/long.py"), format!("# {}\n", "λ".repeat(300))).unwrap();
    let response: Value = serde_json::from_str(&f.run(
        "one",
        &[
            "code",
            "slice",
            "long.py:1",
            "--session",
            "u",
            "--max-chars",
            "200",
            "--json",
        ],
    ))
    .unwrap();
    assert_eq!(response["delivered_lines"], 0);
    assert_eq!(response["remaining"], json!(["long.py:1-1"]));
    let more = f.page("one", "u", response["remaining"][0].as_str().unwrap());
    assert_eq!(more["delivered_lines"], 1);
}
