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
