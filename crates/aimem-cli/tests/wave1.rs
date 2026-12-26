use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "aimem-wave1-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let repo = path.join("repo");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::create_dir_all(path.join("data")).unwrap();
        fs::write(
            repo.join("src/lib.rs"),
            "/// Config for pricing.\npub struct PriceCfg { pub tax: i32 }\n\
             /// Compute final price.\npub fn calc_price(base: i32, cfg: &PriceCfg) -> i32 {\n    base + cfg.tax\n}\n\
             pub fn use_price(cfg: &PriceCfg) -> i32 {\n    calc_price(10, cfg)\n}\n",
        )
        .unwrap();
        let f = Self(path);
        f.git(&["init", "-q", "-b", "main"]);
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
            .env_remove("AIMEM_SESSION_ID")
            .env_remove("AIMEM_INBOX_DIR");
        cmd
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cli_and_mcp_expose_pack_check_diff_and_contradiction_warning() {
    let f = Fixture::new();

    // Contradiction warning on write.
    let a1 = f
        .cmd()
        .args(["add", "Always enable cache warmup for calc_price startup", "--kind", "decision", "--agent", "t"])
        .output()
        .unwrap();
    assert!(a1.status.success(), "{a1:?}");
    let a2 = f
        .cmd()
        .args(["add", "Never enable cache warmup for calc_price startup", "--kind", "decision", "--agent", "t"])
        .output()
        .unwrap();
    assert!(a2.status.success(), "{a2:?}");
    let a2_out = String::from_utf8_lossy(&a2.stdout);
    assert!(a2_out.contains("Conflict warning"), "{a2_out}");

    // CLI `code pack` includes target body, contract shape, and caller excerpt.
    let pack_out = f
        .cmd()
        .args(["code", "pack", "calc_price", "--budget", "1200"])
        .output()
        .unwrap();
    assert!(
        pack_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&pack_out.stderr)
    );
    let pack_text = String::from_utf8_lossy(&pack_out.stdout);
    assert!(pack_text.contains("Edit Capsule"), "{pack_text}");
    assert!(pack_text.contains("PriceCfg"), "{pack_text}");
    assert!(pack_text.contains("calc_price"), "{pack_text}");

    // Change arity without updating caller -> CLI `code check-diff` flags mismatch.
    fs::write(
        f.0.join("repo/src/lib.rs"),
        "/// Config for pricing.\npub struct PriceCfg { pub tax: i32 }\n\
         /// Compute final price.\npub fn calc_price(base: i32, cfg: &PriceCfg, fee: i32) -> i32 {\n    base + cfg.tax + fee\n}\n\
         pub fn use_price(cfg: &PriceCfg) -> i32 {\n    calc_price(10, cfg)\n}\n",
    )
    .unwrap();
    let cd = f
        .cmd()
        .args(["code", "check-diff", "--json"])
        .output()
        .unwrap();
    assert!(cd.status.success(), "{cd:?}");
    let rep: Value = serde_json::from_slice(&cd.stdout).unwrap();
    assert!(
        rep["arity_mismatches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str().unwrap_or("").contains("calc_price")),
        "{rep}"
    );

    // MCP `aimem_code_pack` and `aimem_code_check_diff`.
    let mut server = f
        .cmd()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    for (i, (name, args)) in [
        ("aimem_code_pack", json!({"target": "calc_price", "budget": 1000})),
        ("aimem_code_check_diff", json!({})),
    ]
    .iter()
    .enumerate()
    {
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
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["result"]["isError"], false, "{:?}", replies[0]);
    assert!(replies[0]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Edit Capsule"));
    assert_eq!(replies[1]["result"]["isError"], false, "{:?}", replies[1]);
    assert!(replies[1]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("[arity]"));
}
