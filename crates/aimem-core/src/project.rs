use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
pub struct DetectedProject {
    pub id: String,
    pub name: String,
    pub git_remote: Option<String>,
    pub root_path: PathBuf,
}

fn find_git_root_and_dir(start: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut cur = if start.is_file() {
        start.parent()?.to_path_buf()
    } else {
        start.to_path_buf()
    };
    loop {
        let dot_git = cur.join(".git");
        if dot_git.is_dir() {
            return Some((cur, dot_git));
        }
        if dot_git.is_file() {
            if let Ok(raw) = std::fs::read_to_string(&dot_git) {
                if let Some(rel) = raw.trim().strip_prefix("gitdir:") {
                    let target = PathBuf::from(rel.trim());
                    let resolved = if target.is_absolute() {
                        target
                    } else {
                        cur.join(target)
                    };
                    if resolved.is_dir() {
                        return Some((cur, resolved));
                    }
                }
            }
        }
        if !cur.pop() {
            return None;
        }
    }
}

fn read_origin_url(git_dir: &Path) -> Option<String> {
    let mut configs = vec![git_dir.join("config")];
    if let Ok(common) = std::fs::read_to_string(git_dir.join("commondir")) {
        let common_path = PathBuf::from(common.trim());
        let resolved = if common_path.is_absolute() {
            common_path
        } else {
            git_dir.join(common_path)
        };
        configs.push(resolved.join("config"));
    }
    for cfg in configs {
        let Ok(raw) = std::fs::read_to_string(cfg) else {
            continue;
        };
        let mut in_origin = false;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                let sec = trimmed[1..trimmed.len() - 1].trim();
                in_origin = sec.eq_ignore_ascii_case(r#"remote "origin""#);
                continue;
            }
            if in_origin {
                if let Some((k, v)) = trimmed.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("url") {
                        let url = v.trim();
                        if !url.is_empty() {
                            return Some(url.to_string());
                        }
                    }
                }
            }
        }
    }
    None
}

fn read_head_branch(git_dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("ref: refs/heads/")
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "HEAD")
        .map(ToOwned::to_owned)
}

pub fn detect_project(start_dir: Option<&Path>) -> DetectedProject {
    let cwd = start_dir
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    let (root_path, git_dir) = match find_git_root_and_dir(&cwd) {
        Some((root, dir)) => (root, Some(dir)),
        None => {
            let git_root = run_git(&cwd, &["rev-parse", "--show-toplevel"]).map(PathBuf::from);
            (git_root.unwrap_or_else(|| cwd.clone()), None)
        }
    };

    let name = root_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("workspace")
        .to_string();

    let raw_remote = git_dir
        .as_deref()
        .and_then(read_origin_url)
        .or_else(|| run_git(&root_path, &["config", "--get", "remote.origin.url"]));
    let sanitized_remote = raw_remote.as_deref().and_then(sanitize_git_remote);
    if let Some(ref remote) = raw_remote {
        if let Some(norm) = normalize_git_remote(remote) {
            return DetectedProject {
                id: norm,
                name,
                git_remote: sanitized_remote,
                root_path,
            };
        }
    }

    DetectedProject {
        id: format!("local/{}", name.to_lowercase()),
        name,
        git_remote: sanitized_remote,
        root_path,
    }
}

pub fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

fn run_git(cwd: &Path, args: &[&str]) -> Option<String> {
    let mut git = Command::new("git");
    no_window(&mut git);
    let output = git.args(args).current_dir(cwd).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

pub fn git_context_hints(root: &Path) -> (Option<String>, Vec<String>) {
    let Some((_, git_dir)) = find_git_root_and_dir(root) else {
        return (None, Vec::new());
    };
    let branch = read_head_branch(&git_dir);
    let mut hints = Vec::new();
    if let Some(status) = run_git(root, &["status", "--porcelain"]) {
        for line in status.lines().take(16) {
            let path = line.get(3..).unwrap_or("").trim();
            let path = path.rsplit(" -> ").next().unwrap_or(path).trim_matches('"');
            if !path.is_empty() {
                hints.push(path.to_lowercase());
                if let Some(stem) = Path::new(path).file_stem().and_then(|s| s.to_str()) {
                    let s = stem.to_lowercase();
                    if s.len() >= 3 && !hints.contains(&s) {
                        hints.push(s);
                    }
                }
            }
            if hints.len() >= 20 {
                break;
            }
        }
    }
    (branch, hints)
}

pub fn git_head_rev(root: &Path) -> Option<String> {
    if let Some((_, git_dir)) = find_git_root_and_dir(root) {
        if let Ok(head) = std::fs::read_to_string(git_dir.join("HEAD")) {
            let trimmed = head.trim();
            if let Some(ref_path) = trimmed.strip_prefix("ref: ") {
                let ref_file = git_dir.join(ref_path.trim());
                if let Ok(hash) = std::fs::read_to_string(ref_file) {
                    let h = hash.trim();
                    if !h.is_empty() {
                        return Some(h.to_string());
                    }
                }
            } else if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    run_git(root, &["rev-parse", "HEAD"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Return both sides of renames, including staged, unstaged and untracked paths.
pub fn changed_since(
    root: &Path,
    base: Option<&str>,
    fallback: bool,
) -> std::io::Result<Vec<String>> {
    use std::collections::BTreeSet;
    let git = |args: &[&str]| -> std::io::Result<Vec<String>> {
        let mut cmd = Command::new("git");
        no_window(&mut cmd);
        let out = cmd.current_dir(root).args(args).output()?;
        if !out.status.success() {
            return Err(std::io::Error::other(
                String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect())
    };
    if !root.join(".git").exists() && base.is_none() {
        return Ok(vec![]);
    }
    let mut files = BTreeSet::new();
    if let Some(base) = base {
        if base.starts_with('-') || base.is_empty() {
            return Err(std::io::Error::other("Invalid base ref"));
        }
        files.extend(git(&[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            &format!("{base}...HEAD"),
            "--",
        ])?);
    }
    files.extend(git(&[
        "status",
        "--porcelain=v1",
        "-z",
        "-uall",
    ])?
    .into_iter()
    .collect::<Vec<_>>()
    .into_iter()
    .scan(false, |expect_orig, rec| {
        if *expect_orig {
            *expect_orig = false;
            return Some(Some(rec));
        }
        if rec.len() < 4 {
            return Some(None);
        }
        let xy = rec.as_bytes();
        if matches!(xy[0], b'R' | b'C') || matches!(xy[1], b'R' | b'C') {
            *expect_orig = true;
        }
        Some(Some(rec[3..].to_string()))
    })
    .flatten());
    if files.is_empty() && fallback && base.is_none() && git_head_rev(root).is_some() {
        files.extend(git(&[
            "diff-tree",
            "--root",
            "--no-commit-id",
            "-r",
            "-m",
            "--name-only",
            "--no-renames",
            "-z",
            "HEAD",
            "--",
        ])?);
    }
    Ok(files.into_iter().collect())
}

pub fn git_changed_files(root: &Path, include_last_commit_fallback: bool) -> Vec<String> {
    changed_since(root, None, include_last_commit_fallback).unwrap_or_default()
}

pub fn sanitize_git_remote(remote: &str) -> Option<String> {
    let trimmed = remote.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(idx) = trimmed.find("://") {
        let scheme = &trimmed[..idx];
        let after_scheme = &trimmed[idx + 3..];
        let (authority, path_rest) = match after_scheme.find('/') {
            Some(pos) => (&after_scheme[..pos], &after_scheme[pos..]),
            None => (after_scheme, ""),
        };
        let host = authority
            .rsplit_once('@')
            .map(|(_, h)| h)
            .unwrap_or(authority);
        return Some(format!("{scheme}://{host}{path_rest}"));
    }
    // SCP-style remote: strip user:pass@ if userinfo contains ':'
    if let Some(colon_pos) = trimmed.find(':') {
        if let Some(at_pos) = trimmed.find('@') {
            if at_pos > colon_pos {
                if let Some((userinfo, rest)) = trimmed.rsplit_once('@') {
                    if userinfo.contains(':') {
                        return Some(rest.to_string());
                    }
                }
            }
        }
    }
    Some(trimmed.to_string())
}

pub fn normalize_git_remote(remote: &str) -> Option<String> {
    let trimmed = remote.trim().trim_end_matches('/').trim_end_matches(".git");
    if trimmed.is_empty() {
        return None;
    }

    // Handle SSH style: git@github.com:user/repo
    if let Some(rest) = trimmed.strip_prefix("git@") {
        let normalized = rest.replacen(':', "/", 1).to_lowercase();
        return Some(normalized);
    }

    // Handle https://user:p@ss@github.com/user/repo or https://example.com/@org/repo
    if let Some(idx) = trimmed.find("://") {
        let after_scheme = &trimmed[idx + 3..];
        let (authority, path_rest) = match after_scheme.find('/') {
            Some(pos) => (&after_scheme[..pos], &after_scheme[pos..]),
            None => (after_scheme, ""),
        };
        let host = authority
            .rsplit_once('@')
            .map(|(_, h)| h)
            .unwrap_or(authority);
        return Some(format!("{host}{path_rest}").to_lowercase());
    }

    Some(trimmed.to_lowercase())
}

pub fn env_flag_enabled(var: &str) -> bool {
    std::env::var(var).ok().is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_ssh_and_https_remotes_identically() {
        assert_eq!(
            normalize_git_remote("https://github.com/User/MyRepo.git").as_deref(),
            Some("github.com/user/myrepo")
        );
        assert_eq!(
            normalize_git_remote("git@github.com:User/MyRepo.git").as_deref(),
            Some("github.com/user/myrepo")
        );
        assert_eq!(
            normalize_git_remote("https://user:p@ss@github.com/Org/Repo.git").as_deref(),
            Some("github.com/org/repo")
        );
        assert_eq!(
            normalize_git_remote("https://example.com/@org/repo.git").as_deref(),
            Some("example.com/@org/repo")
        );
    }

    #[test]
    fn sanitizes_embedded_credentials_in_git_remote() {
        assert_eq!(
            sanitize_git_remote("https://user:secret@github.com/org/repo.git").as_deref(),
            Some("https://github.com/org/repo.git")
        );
        assert_eq!(
            sanitize_git_remote("https://user:p@ss@github.com/org/repo.git").as_deref(),
            Some("https://github.com/org/repo.git")
        );
        assert_eq!(
            sanitize_git_remote("https://example.com/@org/repo.git").as_deref(),
            Some("https://example.com/@org/repo.git")
        );
        assert_eq!(
            sanitize_git_remote("git@github.com:org/repo.git").as_deref(),
            Some("git@github.com:org/repo.git")
        );
        assert_eq!(
            sanitize_git_remote("user:pass@example.com:org/repo.git").as_deref(),
            Some("example.com:org/repo.git")
        );

        let dir = std::env::temp_dir().join(format!("aimem_cred_test_{}", uuid::Uuid::new_v4()));
        let git_dir = dir.join(".git");
        std::fs::create_dir_all(&git_dir).unwrap();
        std::fs::write(
            git_dir.join("config"),
            "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = https://alice:tok@en@github.com/pirat786/demo.git\n",
        )
        .unwrap();
        let detected = detect_project(Some(&dir));
        assert_eq!(detected.id, "github.com/pirat786/demo");
        assert_eq!(
            detected.git_remote.as_deref(),
            Some("https://github.com/pirat786/demo.git")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_git_origin_and_head_without_spawning_git() {
        let dir = std::env::temp_dir().join(format!("aimem_git_test_{}", uuid::Uuid::new_v4()));
        let git_dir = dir.join(".git");
        std::fs::create_dir_all(&git_dir).unwrap();
        std::fs::write(
            git_dir.join("config"),
            "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = https://github.com/pirat786/demo.git\n",
        )
        .unwrap();
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/feat/fast-context\n").unwrap();

        let detected = detect_project(Some(&dir));
        assert_eq!(detected.id, "github.com/pirat786/demo");
        assert_eq!(read_head_branch(&git_dir).as_deref(), Some("feat/fast-context"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn changed_since_reports_untracked_modified_and_renamed() {
        let dir = std::env::temp_dir().join(format!("aimem_status_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let mut cmd = Command::new("git");
            no_window(&mut cmd);
            let out = cmd
                .current_dir(&dir)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("old.txt"), "hello world\n").unwrap();
        run(&["add", "old.txt"]);
        run(&["commit", "-qm", "init"]);
        run(&["mv", "old.txt", "new.txt"]);
        std::fs::write(dir.join("untracked.txt"), "x\n").unwrap();
        let changed = changed_since(&dir, None, false).unwrap();
        assert!(changed.contains(&"old.txt".to_string()), "{changed:?}");
        assert!(changed.contains(&"new.txt".to_string()), "{changed:?}");
        assert!(changed.contains(&"untracked.txt".to_string()), "{changed:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
