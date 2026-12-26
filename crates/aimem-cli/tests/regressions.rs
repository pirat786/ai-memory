use serde_json::Value;
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

struct Fixture(PathBuf);
impl Fixture {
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
    fn check(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_aimem"))
            .current_dir(self.0.join("repo"))
            .env("AIMEM_DATA_DIR", self.0.join("data"))
            .env("AIMEM_NO_DAEMON", "1")
            .env("CARGO_TARGET_DIR", self.0.join("build"))
            .env_remove("AIMEM_SESSION_ID")
            .env_remove("AIMEM_INBOX_DIR")
            .arg("checks")
            .args(args)
            .output()
            .unwrap()
    }
    fn report(&self) -> Value {
        let out = self.check(&["regressions", "--json"]);
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn revision(&self, n: i32) {
        fs::write(self.0.join("repo/src/lib.rs"), format!(
            "fn increment(value: i32) -> i32 {{ value + {n} }}\n#[test]\nfn boundary() {{ assert_eq!(increment(4), 5); }}\n"
        )).unwrap();
        self.git(&["add", "."]);
        self.git(&["commit", "-qm", "test change"]);
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn observed_regression_is_bound_to_actual_test_environment_and_branch() {
    let path = std::env::temp_dir().join(format!(
        "aimem-regression-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    fs::create_dir(&path).unwrap();
    let fixture = Fixture(path);
    let root = fixture.0.join("repo");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join(".gitignore"), "Cargo.lock\ntarget/\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"meter\"\nversion=\"0.0.1\"\nedition=\"2021\"\n",
    )
    .unwrap();
    fixture.git(&["init", "-q"]);
    fixture.revision(0);
    Command::new("cargo")
        .current_dir(&root)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    let out = fixture.check(&[
        "regressions",
        "--test",
        "boundary",
        "--file",
        "src/lib.rs",
        "--symbol",
        "increment",
        "--cause",
        "off by one",
        "--fix",
        "restore increment",
        "--json",
    ]);
    assert!(out.status.success(), "{out:?}");
    let failed = fixture.check(&["run", "--all", "--jobs", "1"]);
    assert!(!failed.status.success());
    assert_eq!(fixture.report()[0]["status"], "failed", "{failed:?}");
    fixture.revision(1);
    let green = fixture.check(&["run", "--all", "--jobs", "1"]);
    assert!(green.status.success(), "{green:?}");
    assert_eq!(fixture.report()[0]["status"], "passed");
    fixture.revision(0);
    assert!(!fixture
        .check(&["run", "--all", "--environment", "other", "--jobs", "1"])
        .status
        .success());
    assert_eq!(fixture.report()[0]["status"], "environment_or_test_changed");
    let returned = fixture.check(&["run", "--all", "--jobs", "1"]);
    assert!(!returned.status.success());
    let report = fixture.report();
    assert_eq!(report[0]["status"], "regression", "{report:?}");
    assert!(report[0]["fix_diff"]
        .as_str()
        .unwrap()
        .contains("value + 1"));
    assert!(String::from_utf8_lossy(&returned.stderr).contains("off by one"));
    fixture.git(&["checkout", "-qb", "alternate"]);
    assert_eq!(fixture.report(), serde_json::json!([]));
}

#[test]
fn passing_watch_survives_unrelated_failure_result_error_diagnose_readiness_and_remove() {
    let path = std::env::temp_dir().join(format!(
        "aimem-regression-extra-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    fs::create_dir(&path).unwrap();
    let fixture = Fixture(path);
    let root = fixture.0.join("repo");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join(".gitignore"), "Cargo.lock\ntarget/\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"meter2\"\nversion=\"0.0.1\"\nedition=\"2021\"\n",
    )
    .unwrap();
    let write_src = |res_expr: &str, other_ok: bool| {
        fs::write(
            root.join("src/lib.rs"),
            format!(
                "fn check_val() -> Result<(), &'static str> {{ {res_expr} }}\n\
                 fn ok_helper() -> i32 {{ 7 }}\n\
                 #[test]\nfn watched_ok() {{ assert_eq!(ok_helper(), 7); }}\n\
                 #[test]\nfn other_test() {{ assert!({other_ok}); }}\n\
                 #[test]\nfn result_bug() -> Result<(), &'static str> {{ check_val() }}\n"
            ),
        )
        .unwrap();
        fixture.git(&["add", "."]);
        fixture.git(&["commit", "-qm", "rev"]);
    };
    fixture.git(&["init", "-q"]);
    write_src("Err(\"boom\")", false);
    Command::new("cargo")
        .current_dir(&root)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();

    for (test, sym) in [("watched_ok", "ok_helper"), ("result_bug", "check_val")] {
        let out = fixture.check(&[
            "regressions",
            "--test",
            test,
            "--file",
            "src/lib.rs",
            "--symbol",
            sym,
            "--cause",
            "result error",
            "--fix",
            "return Ok",
            "--json",
        ]);
        assert!(out.status.success(), "{out:?}");
    }

    // Suite fails because other_test and result_bug fail, but watched_ok MUST still record passed.
    let run1 = fixture.check(&["run", "--all", "--jobs", "1"]);
    assert!(!run1.status.success());
    let rep1 = fixture.report();
    let find_status = |rep: &Value, name: &str| {
        rep.as_array()
            .unwrap()
            .iter()
            .find(|r| r["watch"]["test"] == name)
            .unwrap()["status"]
            .clone()
    };
    assert_eq!(find_status(&rep1, "watched_ok"), "passed", "{rep1:?}");
    assert_eq!(find_status(&rep1, "result_bug"), "failed", "{rep1:?}");

    // Fix both -> green run.
    write_src("Ok(())", true);
    let run2 = fixture.check(&["run", "--all", "--jobs", "1"]);
    assert!(run2.status.success(), "{run2:?}");
    assert_eq!(find_status(&fixture.report(), "result_bug"), "passed");

    // Reintroduce Err("boom") -> verified regression!
    write_src("Err(\"boom\")", true);
    let run3 = fixture.check(&["run", "--all", "--jobs", "1"]);
    assert!(!run3.status.success());
    let rep3 = fixture.report();
    assert_eq!(find_status(&rep3, "result_bug"), "regression", "{rep3:?}");

    // Diagnose and release readiness both surface the active regression.
    let diag_out = fixture.check(&["diagnose", "--json"]);
    assert!(diag_out.status.success(), "{diag_out:?}");
    let diag: Value = serde_json::from_slice(&diag_out.stdout).unwrap();
    assert_eq!(diag["regressions"].as_array().unwrap().len(), 1, "{diag}");

    let rel_out = Command::new(env!("CARGO_BIN_EXE_aimem"))
        .current_dir(&root)
        .env("AIMEM_DATA_DIR", fixture.0.join("data"))
        .env("AIMEM_NO_DAEMON", "1")
        .env("CARGO_TARGET_DIR", fixture.0.join("build"))
        .args(["release", "readiness", "--advisory"])
        .output()
        .unwrap();
    assert!(rel_out.status.success(), "{rel_out:?}");
    let rel: Value = serde_json::from_slice(&rel_out.stdout).unwrap();
    assert_eq!(rel["risk"], "high", "{rel}");
    assert!(
        rel["risk_reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "active_regression"),
        "{rel}"
    );
    assert_eq!(rel["regressions"].as_array().unwrap().len(), 1, "{rel}");

    // Remove watch by key prefix.
    let key = rep3
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["watch"]["test"] == "result_bug")
        .unwrap()["watch"]["key"]
        .as_str()
        .unwrap()
        .to_string();
    let rm_out = fixture.check(&["regressions", "--remove", &key[..12], "--json"]);
    assert!(rm_out.status.success(), "{rm_out:?}");
    let after: Value = serde_json::from_slice(&rm_out.stdout).unwrap();
    assert_eq!(after.as_array().unwrap().len(), 1, "{after}");
    assert_eq!(after[0]["watch"]["test"], "watched_ok");
}
