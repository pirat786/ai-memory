use std::{
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn capture(mut cmd: Command, input: Option<Vec<u8>>) -> Option<String> {
    let timeout = if input.is_some() { 30 } else { 10 };
    crate::project::no_window(&mut cmd);
    let mut child = cmd
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    if let Some(data) = input {
        let mut stdin = child.stdin.take()?;
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        });
    }
    let pipe = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        pipe.take(32 * 1024 * 1024 + 1).read_to_end(&mut buf).ok()?;
        if buf.len() > 32 * 1024 * 1024 {
            return None;
        }
        String::from_utf8(buf).ok()
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    reader.join().ok()?
                } else {
                    None
                }
            }
            Ok(None) if start.elapsed() < Duration::from_secs(timeout) => {
                let sleep_ms = if start.elapsed() < Duration::from_millis(80) {
                    2
                } else {
                    10
                };
                std::thread::sleep(Duration::from_millis(sleep_ms));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

// Invoke only the extraction modules from the installed package. The SpannerCG
// CLI itself initializes a Spanner connection even for read-only graph queries.
pub(super) fn extractor() -> Option<Command> {
    let dirs: Vec<_> = std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .collect();
    let node = dirs
        .iter()
        .map(|dir| dir.join(if cfg!(windows) { "node.exe" } else { "node" }))
        .find(|path| path.is_file())?;
    for dir in dirs {
        let shim = dir.join("spannercg").canonicalize().ok();
        let package = shim
            .as_deref()
            .and_then(|path| path.parent()?.parent())
            .map(|p| p.join("extraction"));
        let modules = "@google-cloud/spannercg/dist/extraction";
        for base in [
            Some(dir.join("node_modules").join(modules)),
            dir.parent()
                .map(|p| p.join("lib/node_modules").join(modules)),
            package,
        ]
        .into_iter()
        .flatten()
        {
            if base.join("tree-sitter.js").is_file() && base.join("grammars.js").is_file() {
                let mut cmd = Command::new(node);
                cmd.env_remove("NODE_OPTIONS")
                    .env_remove("NODE_PATH")
                    .args(["-e", include_str!("extract.cjs"), "--"])
                    .arg(base);
                return Some(cmd);
            }
        }
    }
    None
}

pub(super) fn checkout(root: &Path, repo: &str) -> Option<std::path::PathBuf> {
    let parts: Vec<_> = repo.split('/').collect();
    if parts.len() > 3
        || repo.len() > 200
        || parts.iter().any(|p| {
            p.is_empty()
                || p.starts_with(['.', '-'])
                || !p
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        })
    {
        return None;
    }
    let name = *parts.last()?;
    let parent = root.parent()?.canonicalize().ok()?;
    let target = parent.join(name).canonicalize().ok()?;
    if target.parent() != Some(&parent) || !target.join(".git").exists() {
        return None;
    }
    let project = crate::project::detect_project(Some(&target));
    if parts.len() > 1
        && !(project.id.eq_ignore_ascii_case(repo)
            || project
                .id
                .to_lowercase()
                .ends_with(&format!("/{}", repo.to_lowercase())))
    {
        return None;
    }
    Some(target)
}

use super::{fail, Result};
use serde::Deserialize;

#[derive(Deserialize, Debug)]
pub(super) struct Parsed {
    pub file: String,
    pub nodes: Vec<(String, String, String, u32)>,
    #[serde(default)]
    pub node_ends: Vec<u32>,
    pub edges: Vec<(String, String, String, u32)>,
    #[serde(skip)]
    pub source: Option<String>,
}

pub(super) fn parse(root: &Path, files: &[String]) -> Result<Vec<Parsed>> {
    let mut native = Vec::new();
    let mut fallback = Vec::new();
    for f in files {
        if super::parser::supports(f) {
            native.push(f.clone());
        } else {
            fallback.push(f.clone());
        }
    }
    let mut out = if native.is_empty() {
        Vec::new()
    } else {
        super::parser::parse_files(root, &native)
    };
    if !fallback.is_empty() {
        if let Some(mut cmd) = extractor() {
            cmd.current_dir(root);
            let raw = capture(cmd, Some(serde_json::to_vec(&fallback)?))
                .ok_or_else(|| fail("SpannerCG parser failed or timed out"))?;
            let extra: Vec<Parsed> = serde_json::from_str(&raw)?;
            out.extend(extra);
        } else if native.is_empty() {
            return Err(fail(
                "No built-in parser for these file types; optional SpannerCG and Node.js are required for Swift/Kotlin/Dart/Scala/Lua",
            ));
        }
    }
    Ok(out)
}

pub(super) const SOURCE_EXTENSIONS: &[&str] = &[
    "rs", "py", "ts", "tsx", "js", "go", "c", "cpp", "h", "java", "cs", "vue", "swift", "kt",
    "jsx", "mjs", "cjs", "hpp", "cc", "rb", "php", "dart", "scala", "lua", "svelte",
];

const SEARCH_EXTRA_EXTENSIONS: &[&str] = &[
    "toml", "json", "md", "mdx", "html", "htm", "css", "scss", "less", "yaml", "yml", "xml",
    "svg", "sql", "sh", "bash", "zsh", "ps1", "bat", "cmd", "ini", "cfg", "conf", "txt", "proto",
    "graphql", "gql", "tf", "hcl", "nix", "prisma", "cmake", "gradle",
];

const SEARCH_SPECIAL_FILENAMES: &[&str] = &[
    "dockerfile",
    "makefile",
    "justfile",
    "procfile",
    "cmakelists.txt",
];

const IGNORED_DIRS: &[&str] = &[
    "secrets",
    "node_modules",
    "target",
    "vendor",
    ".venv",
    "dist",
    "build",
    "coverage",
    "__pycache__",
];

fn is_safe_repo_rel(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    !path.chars().any(char::is_control)
        && !path.contains('\\')
        && !path.contains(':')
        && !lower
            .split('/')
            .any(|p| matches!(p, "" | ".." | "." | ".git") || IGNORED_DIRS.contains(&p))
        && ![
            ".min.js",
            ".min.mjs",
            ".bundle.js",
            ".generated.ts",
            ".d.ts",
        ]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}

pub(super) fn eligible(path: &str) -> bool {
    if !is_safe_repo_rel(path) {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    lower
        .rsplit('.')
        .next()
        .is_some_and(|ext| SOURCE_EXTENSIONS.contains(&ext))
}

pub(super) fn searchable(path: &str) -> bool {
    if !is_safe_repo_rel(path) {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    let basename = lower.rsplit('/').next().unwrap_or(&lower);
    if matches!(
        basename,
        "package-lock.json" | "pnpm-lock.yaml" | "yarn.lock" | "cargo.lock"
    ) {
        return false;
    }
    if SEARCH_SPECIAL_FILENAMES.contains(&basename) {
        return true;
    }
    basename.rsplit_once('.').is_some_and(|(_, ext)| {
        SOURCE_EXTENSIONS.contains(&ext) || SEARCH_EXTRA_EXTENSIONS.contains(&ext)
    })
}

fn walk_filtered(root: &Path, accept: fn(&str) -> bool) -> Vec<String> {
    let mut stack = vec![root.to_path_buf()];
    let mut paths = Vec::new();
    let max_files = 10_000usize;
    while let Some(dir) = stack.pop() {
        if paths.len() >= max_files {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            let full = entry.path();
            if ft.is_dir() {
                let lower = name_str.to_ascii_lowercase();
                if lower.starts_with('.') || IGNORED_DIRS.contains(&lower.as_str()) {
                    continue;
                }
                stack.push(full);
            } else if ft.is_file() {
                if let Ok(rel) = full.strip_prefix(root) {
                    let norm = rel.to_string_lossy().replace('\\', "/");
                    if accept(&norm) {
                        paths.push(norm);
                        if paths.len() >= max_files {
                            break;
                        }
                    }
                }
            }
        }
    }
    paths.sort_unstable();
    paths.dedup();
    paths
}

fn enumerate_files(root: &Path, accept: fn(&str) -> bool) -> Result<Vec<String>> {
    if root.join(".git").exists() {
        let mut git = Command::new("git");
        git.current_dir(root).args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ]);
        if let Some(out) = capture(git, None) {
            let mut paths: Vec<_> = out
                .split('\0')
                .filter(|p| accept(p))
                .map(str::to_owned)
                .collect();
            paths.sort_unstable();
            paths.dedup();
            return Ok(paths);
        }
        return Err(fail(
            "Git source enumeration failed or timed out. Index retained.",
        ));
    }
    Ok(walk_filtered(root, accept))
}

pub(super) fn sources(root: &Path) -> Result<Vec<String>> {
    enumerate_files(root, eligible)
}

pub(super) fn searchable_files(root: &Path) -> Result<Vec<String>> {
    enumerate_files(root, searchable)
}

// Git returns only names. A single minified line used to exceed the capture budget.
pub(super) fn matching(root: &Path, query: &str) -> Vec<String> {
    matching_any(root, &[query])
}

pub(super) fn matching_any(root: &Path, queries: &[&str]) -> Vec<String> {
    if queries.is_empty() {
        return Vec::new();
    }
    if root.join(".git").exists() {
        let mut git = Command::new("git");
        git.current_dir(root).args([
            "--no-pager",
            "grep",
            "--untracked",
            "--exclude-standard",
            "-I",
            "-l",
            "-z",
            "-i",
            "-F",
        ]);
        for query in queries {
            git.args(["-e", query]);
        }
        git.arg("--");
        for ext in SOURCE_EXTENSIONS {
            git.arg(format!("*.{ext}"));
        }
        git.args([
            ":(exclude)*.min.js",
            ":(exclude)*.bundle.js",
            ":(exclude)**/secrets/**",
        ]);
        if let Some(out) = capture(git, None) {
            return out
                .split('\0')
                .filter(|p| eligible(p))
                .map(str::to_owned)
                .collect();
        }
    }
    let needles: Vec<_> = queries.iter().map(|term| term.to_lowercase()).collect();
    let mut hits = Vec::new();
    for rel in walk_filtered(root, eligible) {
        let full = root.join(&rel);
        let Ok(meta) = std::fs::metadata(&full) else {
            continue;
        };
        if !meta.is_file() || meta.len() > 1024 * 1024 {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&full) else {
            continue;
        };
        let lower = content.to_lowercase();
        if needles.iter().any(|needle| lower.contains(needle)) {
            hits.push(rel);
            if hits.len() >= 200 {
                break;
            }
        }
    }
    hits
}
