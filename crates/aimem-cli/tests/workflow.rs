use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

struct Repo(PathBuf);

impl Repo {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "aimem-workflow-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap()
        ));
        let _ = fs::remove_dir_all(&dir);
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

    fn data(&self) -> PathBuf {
        self.0.join("data")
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
        assert!(out.status.success(), "{out:?}");
    }

    fn call(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_aimem"))
            .current_dir(self.root())
            .env("AIMEM_DATA_DIR", self.data())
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

    fn mcp_session(&self, requests: &[Value]) -> Vec<Value> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_aimem"))
            .current_dir(self.root())
            .env("AIMEM_DATA_DIR", self.data())
            .env_remove("AIMEM_INBOX_DIR")
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            let stdin = child.stdin.as_mut().unwrap();
            for req in requests {
                writeln!(stdin, "{}", serde_json::to_string(req).unwrap()).unwrap();
            }
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "mcp failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn memory_crud_inbox_and_mirror_fallback() {
    let repo = Repo::new();
    repo.ok(&["add", "Cache enabled by default", "--kind", "decision"]);
    repo.ok(&["add", "Cache disabled in tests", "--kind", "decision"]);
    repo.ok(&["add", "Cache regression fixed", "--kind", "bug"]);

    let search = repo.json(&["search", "regression", "--json"]);
    let id = search["items"][0]["id"].as_str().unwrap().to_string();
    assert!(repo
        .ok(&["search", "Cache", "--mode", "index"])
        .contains("Cache"));

    repo.ok(&["resolve", &id]);
    assert!(repo.ok(&["show", &id]).contains("status:resolved"));
    repo.ok(&["edit", &id, "--content", "Cache regression verified fixed"]);
    assert!(repo.ok(&["show", &id]).contains("verified fixed"));

    repo.ok(&["inbox", "setup"]);
    repo.ok(&["add", "Queued fixture", "--queue"]);
    assert!(repo.ok(&["inbox", "import"]).contains("1"));
    assert!(repo.ok(&["search", "Queued"]).contains("Queued fixture"));

    // Simulate missing DB -> mirror fallback
    fs::rename(
        repo.data().join("memory.db"),
        repo.data().join("memory.offline"),
    )
    .unwrap();
    assert!(repo.ok(&["search", "Cache"]).contains("Cache enabled"));
    assert!(!repo.data().join("memory.db").exists());

    // Simulate corrupt DB -> mirror fallback without touching the corrupt file
    fs::write(repo.data().join("memory.db"), b"invalid sqlite header").unwrap();
    let result = repo.call(&["search", "Cache"]);
    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("mirror"));
    assert_eq!(
        fs::read(repo.data().join("memory.db")).unwrap(),
        b"invalid sqlite header"
    );
}

#[test]
fn context_keeps_user_markdown_and_modes_work() {
    let repo = Repo::new();
    let md = "Important note.\n## Custom Heading\n- bullet item";
    repo.ok(&["add", md, "--kind", "arch", "--pin"]);

    for mode in ["compact", "index", "full", "smart"] {
        let out = repo.ok(&["context", "--mode", mode]);
        assert!(out.contains("Important note."), "mode={mode}: {out}");
    }
    let full = repo.ok(&["context", "--mode", "full"]);
    assert!(full.contains("## Custom Heading"), "full: {full}");
    assert!(full.contains("- bullet item"), "full: {full}");
}

#[test]
fn mcp_stdio_roundtrip_and_dedup() {
    let repo = Repo::new();
    let reqs = vec![
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"ping"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"aimem_add","arguments":{"content":"Use SQLite FTS5 for search","kind":"arch"}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"aimem_context","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"aimem_context","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"aimem_search","arguments":{"query":"FTS5"}}}),
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"aimem_list","arguments":{"limit":10}}}),
    ];
    let resps = repo.mcp_session(&reqs);
    // Notification receives no response: 8 responses expected.
    assert_eq!(resps.len(), 8, "resps={resps:?}");
    assert_eq!(resps[0]["result"]["serverInfo"]["name"], "aimem");
    let tools: Vec<&str> = resps[2]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        tools,
        vec![
            "aimem_context",
            "aimem_search",
            "aimem_add",
            "aimem_edit",
            "aimem_resolve",
            "aimem_list",
            "aimem_show",
            "aimem_delete",
            "aimem_sync",
        ]
    );
    let add_text = resps[3]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(add_text.contains("Saved [arch#"), "add={add_text}");
    let id = add_text
        .split('#')
        .nth(1)
        .unwrap()
        .split(']')
        .next()
        .unwrap()
        .to_string();

    let ctx1 = resps[4]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(ctx1.contains("SQLite FTS5"), "ctx1={ctx1}");
    let ctx2 = resps[5]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(ctx2.starts_with("[dedup:"), "ctx2={ctx2}");
    let search_text = resps[6]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(search_text.contains("SQLite FTS5"), "search={search_text}");
    let list_text = resps[7]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(list_text.contains("SQLite FTS5"), "list={list_text}");

    // Exercise edit, show, resolve, delete, and verify write invalidates dedup cache.
    let resps2 = repo.mcp_session(&[
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"aimem_edit","arguments":{"id":id,"content":"Use SQLite FTS5 with WAL"}}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"aimem_resolve","arguments":{"id":id}}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"aimem_show","arguments":{"id":id}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"aimem_context","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"aimem_delete","arguments":{"id":id}}}),
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"aimem_context","arguments":{}}}),
    ]);
    assert!(resps2[0]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("with WAL"));
    assert!(resps2[1]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("status:resolved"));
    let shown = resps2[2]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(shown.contains("with WAL") && shown.contains("status:resolved"));
    assert!(resps2[4]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .starts_with("Deleted "));
    let ctx_after_del = resps2[5]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!ctx_after_del.contains("with WAL"));
}

#[test]
fn hook_claude_emits_memory_and_filters_prompt() {
    let repo = Repo::new();
    repo.ok(&["add", "Deployment uses blue-green rollout", "--kind", "arch"]);

    let run_hook = |payload: Value| -> Value {
        let mut child = Command::new(env!("CARGO_BIN_EXE_aimem"))
            .current_dir(repo.root())
            .env("AIMEM_DATA_DIR", repo.data())
            .args(["hook", "claude"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(
            child.stdin.as_mut().unwrap(),
            "{}",
            serde_json::to_string(&payload).unwrap()
        )
        .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        serde_json::from_slice(&out.stdout).unwrap()
    };

    let start = run_hook(json!({"hook_event_name":"SessionStart"}));
    assert!(start["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .contains("blue-green"));

    let hit = run_hook(json!({"hook_event_name":"UserPromptSubmit","prompt":"blue-green"}));
    assert!(hit["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .contains("blue-green"));

    let miss = run_hook(json!({"hook_event_name":"UserPromptSubmit","prompt":"unrelated_xyz"}));
    assert_eq!(miss, json!({}));
}
