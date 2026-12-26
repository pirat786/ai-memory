use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

#[derive(Serialize, Debug)]
pub struct Verification {
    pub fresh: bool,
    pub head: Option<String>,
    pub indexed_head: Option<String>,
    pub changed: Vec<String>,
    pub skipped: usize,
}

/// Compare the complete source manifest, including reverted and untracked files.
pub fn verify(root: &Path, id: &str) -> Result<Verification> {
    let root = validate(root, id)?;
    let head = crate::project::git_head_rev(&root);
    let mut existing = HashMap::<String, String>::new();
    let mut indexed_head = None;
    let mut skipped = 0;
    let matches = status(id)?.is_some_and(|s| Path::new(&s.root) == root);
    if matches {
        let c = read(&storage::path(id))?;
        existing = c
            .prepare("SELECT path,stamp FROM files")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        if c.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta_kv')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            use rusqlite::OptionalExtension;
            indexed_head = c
                .query_row("SELECT value FROM meta_kv WHERE key='head'", [], |r| {
                    r.get(0)
                })
                .optional()?;
        }
    }
    let mut changed = Vec::new();
    for file in engine::sources(&root)? {
        match stamp(&root, &file) {
            Some((tag, _)) => {
                if existing.remove(&file).as_ref() != Some(&tag) {
                    changed.push(file)
                }
            }
            None if root.join(&file).exists() => skipped += 1,
            _ => {}
        }
    }
    changed.extend(existing.into_keys());
    changed.sort();
    Ok(Verification {
        fresh: matches && head == indexed_head && changed.is_empty() && skipped == 0,
        head,
        indexed_head,
        changed,
        skipped,
    })
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new("git");
    crate::project::no_window(&mut cmd);
    let out = cmd.current_dir(root).args(args).output()?;
    if !out.status.success() {
        return Err(fail(String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn baseline(root: &Path, base: Option<&str>) -> Result<String> {
    match base {
        Some(reference) if !reference.starts_with('-') && !reference.is_empty() => {
            Ok(git(root, &["merge-base", reference, "HEAD"])?
                .trim()
                .to_owned())
        }
        Some(_) => Err(fail("Invalid base ref")),
        None if crate::project::changed_since(root, None, false)?.is_empty() => Ok("HEAD~1".into()),
        None => Ok("HEAD".into()),
    }
}

#[derive(Default)]
pub(super) struct Previous {
    pub names: BTreeSet<String>,
    missing_exports: BTreeMap<String, BTreeSet<String>>,
}

fn python_exports(source: &str) -> BTreeSet<String> {
    let mut exports = BTreeSet::new();
    for line in source.lines() {
        let line = line.strip_prefix("async ").unwrap_or(line);
        if let Some(def) = line
            .strip_prefix("def ")
            .or_else(|| line.strip_prefix("class "))
        {
            exports.insert(def.split(['(', ':', ' ']).next().unwrap_or("").to_string());
        }
        let imports = line.strip_prefix("import ").or_else(|| {
            line.strip_prefix("from ")?
                .split_once(" import ")
                .map(|(_, names)| names)
        });
        if let Some(names) = imports {
            for item in names
                .split('#')
                .next()
                .unwrap_or("")
                .trim_matches(['(', ')'])
                .split(',')
            {
                let name = item
                    .trim()
                    .rsplit(" as ")
                    .next()
                    .unwrap_or("")
                    .split('.')
                    .next()
                    .unwrap_or("");
                if !name.is_empty() && name != "*" {
                    exports.insert(name.to_owned());
                }
            }
        }
    }
    exports
}

/// Read old definitions once per Git blob, even for deleted files.
pub(super) fn removed(root: &Path, base: Option<&str>, files: &[String]) -> Result<Previous> {
    let mut previous = Previous::default();
    if files.is_empty() || crate::project::git_head_rev(root).is_none() {
        return Ok(previous);
    }
    let rev = baseline(root, base)?;
    if rev == "HEAD~1" && git(root, &["rev-parse", "--verify", "HEAD~1"]).is_err() {
        return Ok(previous);
    }
    let selected: BTreeSet<_> = files.iter().map(String::as_str).collect();
    let entries = git(root, &["ls-tree", "-rlz", &rev])?;
    let mut blobs = Vec::new();
    for entry in entries.split('\0') {
        let Some((meta, path)) = entry.split_once('\t') else {
            continue;
        };
        if !selected.contains(path) || !parser::supports(path) {
            continue;
        }
        let parts: Vec<_> = meta.split_whitespace().collect();
        if parts.len() == 4 && parts[3].parse::<usize>().unwrap_or(usize::MAX) <= 1024 * 1024 {
            blobs.push((path, parts[2]));
        }
    }
    for chunk in blobs.chunks(256) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::process::Stdio;
        let mut cmd = Command::new("git");
        crate::project::no_window(&mut cmd);
        let mut child = cmd
            .args(["cat-file", "--batch"])
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        for (path, hash) in chunk {
            writeln!(input, "{hash}")?;
            let mut line = String::new();
            output.read_line(&mut line)?;
            let size = line
                .split_whitespace()
                .nth(2)
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|n| *n <= 1024 * 1024)
                .ok_or_else(|| fail("Invalid Git blob"))?;
            let mut source = vec![0; size + 1];
            output.read_exact(&mut source)?;
            if let Ok(text) = std::str::from_utf8(&source[..size]) {
                if path.ends_with(".py") {
                    let new_source = if stamp(root, path).is_some() {
                        fs::read_to_string(root.join(path))?
                    } else {
                        String::new()
                    };
                    let current = python_exports(&new_source);
                    let missing: BTreeSet<_> =
                        python_exports(text).difference(&current).cloned().collect();
                    if !missing.is_empty() {
                        previous
                            .missing_exports
                            .insert(path.trim_end_matches(".py").replace('/', "."), missing);
                    }
                }
                if let Some(parsed) = parser::parse_source(path, text) {
                    for (name, _, _, _) in parsed.nodes {
                        previous.names.insert(name);
                    }
                }
            }
        }
        drop(input);
        if !child.wait()?.success() {
            return Err(fail("Cannot read Git blobs"));
        }
    }
    Ok(previous)
}

fn broken(c: &Connection, root: &Path, base: Option<&str>, limit: usize) -> Result<Vec<String>> {
    let files: Vec<_> = crate::project::changed_since(root, base, true)?
        .into_iter()
        .filter(|p| engine::eligible(p))
        .collect();
    let mut rows = Vec::new();
    let mut stmt = c.prepare(
        "SELECT path,line FROM calls JOIN files ON calls.file=files.id
        WHERE dst=?1 AND NOT EXISTS(SELECT 1 FROM nodes WHERE name=?1) ORDER BY path,line LIMIT ?2",
    )?;
    let previous = removed(root, base, &files)?;
    for name in previous.names {
        for row in stmt.query_map(params![name, limit as i64], |r| {
            Ok(format!(
                "{}:{} calls removed {name}",
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?
            ))
        })? {
            rows.push(row?);
            if rows.len() >= limit {
                return Ok(rows);
            }
        }
    }
    if previous.missing_exports.is_empty() {
        return Ok(rows);
    }
    let mut stmt = c.prepare("SELECT path FROM files WHERE path LIKE '%.py' ORDER BY path")?;
    for file in stmt.query_map([], |r| r.get::<_, String>(0))? {
        let file = file?;
        if stamp(root, &file).is_none() {
            continue;
        }
        let source = fs::read_to_string(root.join(&file))?;
        let mut aliases = BTreeMap::new();
        for (index, line) in source.lines().enumerate() {
            let line = line.trim();
            let Some((package, imports)) = line
                .strip_prefix("from ")
                .and_then(|v| v.split_once(" import "))
            else {
                continue;
            };
            for item in imports.trim_matches(['(', ')']).split(',') {
                let (name, alias) = item
                    .trim()
                    .split_once(" as ")
                    .unwrap_or((item.trim(), item.trim()));
                let dotted = format!("{package}.{name}");
                for (module, missing) in &previous.missing_exports {
                    if module == &dotted || module.ends_with(&format!(".{dotted}")) {
                        aliases.insert(alias, missing);
                    }
                    if (module == package || module.ends_with(&format!(".{package}")))
                        && missing.contains(name)
                    {
                        rows.push(format!(
                            "{file}:{} imports removed {package}.{name}",
                            index + 1
                        ));
                        if rows.len() >= limit {
                            return Ok(rows);
                        }
                    }
                }
            }
        }
        if aliases.is_empty() {
            continue;
        }
        for (index, line) in source.lines().enumerate() {
            for token in line.split(|ch: char| !ch.is_alphanumeric() && !matches!(ch, '_' | '.')) {
                let mut parts = token.split('.');
                if let (Some(alias), Some(name)) = (parts.next(), parts.next()) {
                    if aliases
                        .get(alias)
                        .is_some_and(|missing| missing.contains(name))
                    {
                        rows.push(format!(
                            "{file}:{} references removed {alias}.{name}",
                            index + 1
                        ));
                        if rows.len() >= limit {
                            return Ok(rows);
                        }
                    }
                }
            }
        }
    }
    Ok(rows)
}

fn duplicates(root: &Path, c: &Connection, limit: usize) -> Result<Vec<String>> {
    let mut bodies = BTreeMap::<_, Vec<String>>::new();
    let mut stmt = c.prepare("SELECT path FROM files ORDER BY path")?;
    for path in stmt.query_map([], |r| r.get::<_, String>(0))? {
        let path = path?;
        if stamp(root, &path).is_none() {
            continue;
        }
        let Ok(source) = fs::read_to_string(root.join(&path)) else {
            continue;
        };
        for (line, body) in parser::function_bodies(&path, &source) {
            bodies
                .entry(body)
                .or_default()
                .push(format!("{path}:{line}"));
        }
    }
    let mut groups: Vec<_> = bodies
        .into_values()
        .filter(|v| v.len() > 1)
        .map(|v| v.join(" = "))
        .collect();
    groups.sort();
    groups.truncate(limit);
    Ok(groups)
}

fn hotspots(root: &Path, c: &Connection, limit: usize) -> Result<Vec<String>> {
    let mut counts = BTreeMap::new();
    let log = git(root, &["log", "-100", "--format=", "--name-only", "-z"])?;
    for path in log
        .split('\0')
        .map(str::trim)
        .filter(|s| engine::eligible(s))
    {
        *counts.entry(path).or_insert(0usize) += 1;
    }
    let mut query = c.prepare(
        "SELECT count(DISTINCT calls.file) FROM nodes JOIN calls ON calls.dst=nodes.name
        JOIN files ON files.id=nodes.file WHERE path=?1 AND calls.file!=nodes.file",
    )?;
    let mut rows = Vec::new();
    for (file, count) in counts {
        let fan: i64 = query.query_row([file], |r| r.get(0))?;
        rows.push((
            count * (1 + fan as usize),
            format!("{file} ({count} commits, {fan} caller files)"),
        ));
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.0));
    Ok(rows.into_iter().take(limit).map(|(_, row)| row).collect())
}

fn is_runtime_callback(name: &str) -> bool {
    if name.len() >= 4 && name.starts_with("__") && name.ends_with("__") {
        return true;
    }
    matches!(
        name.to_ascii_lowercase().as_str(),
        "default"
            | "drop"
            | "fmt"
            | "from"
            | "into"
            | "clone"
            | "eq"
            | "hash"
            | "deref"
            | "constructor"
            | "render"
            | "connectedcallback"
            | "disconnectedcallback"
            | "ngoninit"
            | "mounted"
    )
}

/// Advisory static analysis. Dynamic dispatch can produce false positives.
pub fn review(
    root: &Path,
    id: &str,
    kind: &str,
    base: Option<&str>,
    limit: usize,
) -> Result<Vec<String>> {
    let root = validate(root, id)?;
    let c = read(&storage::path(id))?;
    let limit = limit.clamp(1, 500);
    match kind {
        "broken-refs" => broken(&c, &root, base, limit),
        "duplicates" => duplicates(&root, &c, limit),
        "hotspots" => hotspots(&root, &c, limit),
        "unused" => {
            let ambiguous = query::ambiguous_names(&c)?;
            let has_ep = c
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='endpoints')",
                    [],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap_or(false);
            let endpoint_syms: std::collections::HashSet<(String, String)> = if has_ep {
                c.prepare("SELECT f.path, lower(e.symbol) FROM endpoints e JOIN files f ON f.id=e.file")
                    .ok()
                    .map(|mut s| {
                        s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                            .ok()
                            .into_iter()
                            .flatten()
                            .flatten()
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                std::collections::HashSet::new()
            };
            let has_imp = c
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='imports')",
                    [],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap_or(false);
            let imported_syms: std::collections::HashSet<String> = if has_imp {
                c.prepare("SELECT DISTINCT lower(symbol) FROM imports WHERE symbol != ''")
                    .ok()
                    .map(|mut s| {
                        s.query_map([], |r| r.get::<_, String>(0))
                            .ok()
                            .into_iter()
                            .flatten()
                            .flatten()
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                std::collections::HashSet::new()
            };
            let mut stmt = c.prepare(
                "SELECT path,nodes.line,nodes.name FROM nodes JOIN files ON nodes.file=files.id
                WHERE kind IN ('function','method') AND name NOT IN ('main','new','init')
                AND NOT EXISTS(SELECT 1 FROM calls WHERE dst=nodes.name) ORDER BY path,nodes.line",
            )?;
            let mut rows = Vec::new();
            for record in stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })? {
                let (path, line, name) = record?;
                let lower = name.to_ascii_lowercase();
                if !query::is_test_path(&path)
                    && !name.starts_with("test_")
                    && !is_runtime_callback(&name)
                    && !ambiguous.contains(&lower)
                    && !endpoint_syms.contains(&(path.clone(), lower.clone()))
                    && !imported_syms.contains(&lower)
                {
                    rows.push(format!("{path}:{line} {name}"));
                    if rows.len() >= limit {
                        break;
                    }
                }
            }
            Ok(rows)
        }
        _ => Err(fail("Unknown review")),
    }
}
