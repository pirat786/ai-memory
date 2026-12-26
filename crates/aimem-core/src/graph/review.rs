use super::*;
use std::collections::{BTreeMap, BTreeSet, HashSet};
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
        if table_exists(&c, "meta_kv") {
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
    let mut parsers = HashMap::new();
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
                if let Some(parsed) = parser::parse_with_cache(&mut parsers, path, text) {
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

struct BodyRecord {
    file: String,
    body: parser::ExtractedBody,
}

fn is_generic_helper_name(name: &str) -> bool {
    matches!(
        name,
        "new" | "default"
            | "clone"
            | "drop"
            | "fmt"
            | "from"
            | "into"
            | "test"
            | "tests"
            | "main"
            | "run"
            | "open"
            | "close"
            | "load"
            | "save"
            | "parse"
            | "render"
            | "build"
            | "check"
            | "verify"
            | "setup"
            | "teardown"
            | "index"
            | "search"
            | "query"
            | "update"
            | "delete"
            | "create"
            | "insert"
            | "remove"
            | "reset"
            | "clear"
            | "status"
            | "start"
            | "stop"
            | "serve"
            | "handle"
            | "process"
            | "execute"
            | "validate"
            | "format"
    )
}

fn helper_drift(c: &Connection, limit: usize) -> Result<Vec<String>> {
    let mut by_name: BTreeMap<String, (String, BTreeMap<String, u32>)> = BTreeMap::new();
    let mut stmt = c.prepare(
        "SELECT n.name, f.path, n.line
         FROM nodes n JOIN files f ON f.id = n.file
         WHERE n.kind IN ('function', 'method') AND length(n.name) >= 5
         ORDER BY n.name, f.path, n.line",
    )?;
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, u32>(2)?,
        ))
    })? {
        let (name, path, line) = row?;
        if query::is_test_path(&path) {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if is_generic_helper_name(&lower) || lower.starts_with("test_") {
            continue;
        }
        let entry = by_name
            .entry(lower)
            .or_insert_with(|| (name, BTreeMap::new()));
        entry.1.entry(path).or_insert(line);
    }
    let mut rows: Vec<(usize, String)> = by_name
        .into_values()
        .filter(|(_, locs)| (2..=6).contains(&locs.len()))
        .map(|(display, locs)| {
            let count = locs.len();
            let sites = locs
                .into_iter()
                .map(|(p, l)| format!("{p}:{l}"))
                .collect::<Vec<_>>()
                .join(", ");
            (count, format!("[helper-drift] {display}: {sites}"))
        })
        .collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    rows.truncate(limit);
    Ok(rows.into_iter().map(|(_, s)| s).collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DuplicateTier {
    #[default]
    All,
    Exact,
    Ast,
    Near,
    Drift,
}

impl DuplicateTier {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "all" => Ok(Self::All),
            "exact" => Ok(Self::Exact),
            "ast" | "type2" | "ast-clone" => Ok(Self::Ast),
            "near" | "type3" | "near-clone" => Ok(Self::Near),
            "drift" | "helper-drift" => Ok(Self::Drift),
            other => Err(fail(format!(
                "Invalid duplicate tier '{other}' (expected all, exact, ast, near, or drift)"
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct DuplicateOptions {
    #[serde(default)]
    pub tier: DuplicateTier,
    #[serde(default = "default_dup_threshold")]
    pub threshold: f64,
    #[serde(default = "default_dup_limit")]
    pub limit: usize,
}

fn default_dup_threshold() -> f64 {
    0.72
}

fn default_dup_limit() -> usize {
    20
}

pub fn duplicates_filtered(root: &Path, id: &str, opts: &DuplicateOptions) -> Result<Vec<String>> {
    let root = validate(root, id)?;
    let c = read(&storage::path(id))?;
    duplicates_with_opts(&root, &c, opts)
}

fn load_body_records(root: &Path, c: &Connection) -> Result<Vec<BodyRecord>> {
    let has_cache = table_exists(c, "fn_bodies")
        && table_exists(c, "meta_kv")
        && c.query_row(
            "SELECT value FROM meta_kv WHERE key='body_schema'",
            [],
            |r| r.get::<_, String>(0),
        )
        .ok()
        .as_deref()
            == Some("1");
    let mut records: Vec<BodyRecord> = Vec::new();
    if has_cache {
        let mut stmt = c.prepare(
            "SELECT f.path, b.name, b.line, b.end_line, b.exact_hash, b.norm_hash, b.token_count, b.shingles
             FROM fn_bodies b JOIN files f ON f.id = b.file
             ORDER BY f.path, b.line",
        )?;
        for row in stmt.query_map([], |r| {
            let exact_vec: Vec<u8> = r.get(4)?;
            let norm_vec: Vec<u8> = r.get(5)?;
            let sh_blob: Vec<u8> = r.get(7)?;
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, u32>(2)? as usize,
                r.get::<_, u32>(3)? as usize,
                exact_vec,
                norm_vec,
                r.get::<_, u32>(6)? as usize,
                sh_blob,
            ))
        })? {
            let (file, name, line, end_line, exact_vec, norm_vec, token_count, sh_blob) = row?;
            let (Ok(exact_hash), Ok(norm_hash)) = (exact_vec.try_into(), norm_vec.try_into())
            else {
                continue;
            };
            records.push(BodyRecord {
                file,
                body: parser::ExtractedBody {
                    name,
                    line,
                    end_line,
                    exact_hash,
                    norm_hash,
                    token_count,
                    shingles: decode_shingles(&sh_blob),
                },
            });
        }
        return Ok(records);
    }
    let mut stmt = c.prepare("SELECT path FROM files ORDER BY path")?;
    let mut parsers = HashMap::new();
    for path in stmt.query_map([], |r| r.get::<_, String>(0))? {
        let path = path?;
        if stamp(root, &path).is_none() {
            continue;
        }
        let Ok(source) = fs::read_to_string(root.join(&path)) else {
            continue;
        };
        for body in parser::extract_function_bodies_with_cache(&mut parsers, &path, &source) {
            records.push(BodyRecord {
                file: path.clone(),
                body,
            });
        }
    }
    Ok(records)
}

fn duplicates_with_opts(root: &Path, c: &Connection, opts: &DuplicateOptions) -> Result<Vec<String>> {
    use std::collections::HashSet;
    let limit = opts.limit.clamp(1, 500);
    if opts.tier == DuplicateTier::Drift {
        return helper_drift(c, limit);
    }
    let threshold = opts.threshold.clamp(0.30, 0.99);
    let records = load_body_records(root, c)?;

    let mut out: Vec<String> = Vec::new();
    let mut reported_pairs: HashSet<(usize, usize)> = HashSet::new();
    let record_group_pairs = |indices: &[usize], set: &mut HashSet<(usize, usize)>| {
        for a in 0..indices.len() {
            for b in (a + 1)..indices.len() {
                let (i, j) = if indices[a] <= indices[b] {
                    (indices[a], indices[b])
                } else {
                    (indices[b], indices[a])
                };
                set.insert((i, j));
            }
        }
    };

    // Tier 1: exact byte-identical function bodies ([exact])
    let mut exact_map: BTreeMap<[u8; 32], Vec<usize>> = BTreeMap::new();
    for (idx, rec) in records.iter().enumerate() {
        exact_map.entry(rec.body.exact_hash).or_default().push(idx);
    }
    let mut exact_groups: Vec<String> = Vec::new();
    for idxs in exact_map.values().filter(|v| v.len() > 1) {
        record_group_pairs(idxs, &mut reported_pairs);
        if matches!(opts.tier, DuplicateTier::All | DuplicateTier::Exact) {
            let sites = idxs
                .iter()
                .map(|&i| format!("{}:{}", records[i].file, records[i].body.line))
                .collect::<Vec<_>>()
                .join(" = ");
            exact_groups.push(format!("{sites} [exact]"));
        }
    }
    if matches!(opts.tier, DuplicateTier::All | DuplicateTier::Exact) {
        exact_groups.sort();
        out.extend(exact_groups);
    }

    // Tier 2: Type-2 parameterized AST clones ([ast-clone])
    if matches!(opts.tier, DuplicateTier::All | DuplicateTier::Ast | DuplicateTier::Near) {
        let mut norm_map: BTreeMap<[u8; 32], Vec<usize>> = BTreeMap::new();
        for (idx, rec) in records.iter().enumerate() {
            if rec.body.token_count >= 14 && (rec.body.end_line - rec.body.line + 1) >= 5 {
                norm_map.entry(rec.body.norm_hash).or_default().push(idx);
            }
        }
        let mut ast_groups: Vec<String> = Vec::new();
        for idxs in norm_map.values().filter(|v| v.len() > 1) {
            let first_exact = records[idxs[0]].body.exact_hash;
            if idxs.iter().all(|&i| records[i].body.exact_hash == first_exact) {
                continue;
            }
            record_group_pairs(idxs, &mut reported_pairs);
            if matches!(opts.tier, DuplicateTier::All | DuplicateTier::Ast) {
                let sites = idxs
                    .iter()
                    .map(|&i| {
                        let r = &records[i];
                        format!("{}:L{}-L{} ({})", r.file, r.body.line, r.body.end_line, r.body.name)
                    })
                    .collect::<Vec<_>>()
                    .join(" ~= ");
                ast_groups.push(format!("{sites} [ast-clone]"));
            }
        }
        if matches!(opts.tier, DuplicateTier::All | DuplicateTier::Ast) {
            ast_groups.sort();
            out.extend(ast_groups);
        }
    }

fn shingle_intersection(a: &[u64], b: &[u64]) -> usize {
    let (mut i, mut j, mut common) = (0usize, 0usize, 0usize);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                common += 1;
                i += 1;
                j += 1;
            }
        }
    }
    common
}

    // Tier 3: Type-3 near-clones via inverted 5-shingle index
    if matches!(opts.tier, DuplicateTier::All | DuplicateTier::Near) {
        let mut inv: HashMap<u64, Vec<usize>> = HashMap::new();
        for (idx, rec) in records.iter().enumerate() {
            if rec.body.shingles.is_empty() {
                continue;
            }
            for &sh in &rec.body.shingles {
                inv.entry(sh).or_default().push(idx);
            }
        }
        let mut pair_shared: HashMap<(usize, usize), usize> = HashMap::new();
        for posting in inv.values() {
            if posting.len() < 2 || posting.len() > 64 {
                continue;
            }
            for a in 0..posting.len() {
                for b in (a + 1)..posting.len() {
                    let (i, j) = if posting[a] <= posting[b] {
                        (posting[a], posting[b])
                    } else {
                        (posting[b], posting[a])
                    };
                    if reported_pairs.contains(&(i, j)) {
                        continue;
                    }
                    *pair_shared.entry((i, j)).or_insert(0) += 1;
                }
            }
        }
        let mut near_clones: Vec<(f64, String)> = Vec::new();
        for ((i, j), approx_shared) in pair_shared {
            if approx_shared < 6 {
                continue;
            }
            let a = &records[i];
            let b = &records[j];
            if a.file == b.file && a.body.line <= b.body.end_line && b.body.line <= a.body.end_line {
                continue;
            }
            let (min_tok, max_tok) = (
                a.body.token_count.min(b.body.token_count),
                a.body.token_count.max(b.body.token_count),
            );
            if min_tok * 100 < max_tok * 60 {
                continue;
            }
            if a.body.shingles.len() < 10
                || b.body.shingles.len() < 10
                || a.body.shingles.len() * 3 < a.body.token_count
                || b.body.shingles.len() * 3 < b.body.token_count
            {
                continue;
            }
            let exact_shared = shingle_intersection(&a.body.shingles, &b.body.shingles);
            if exact_shared < 10 {
                continue;
            }
            let union = a.body.shingles.len() + b.body.shingles.len() - exact_shared;
            if union == 0 {
                continue;
            }
            let jac = exact_shared as f64 / union as f64;
            if jac >= threshold {
                let pct = (jac * 100.0).round() as usize;
                near_clones.push((
                    jac,
                    format!(
                        "{}:L{}-L{} ({}) ~= {}:L{}-L{} ({}) [near-clone {pct}%]",
                        a.file,
                        a.body.line,
                        a.body.end_line,
                        a.body.name,
                        b.file,
                        b.body.line,
                        b.body.end_line,
                        b.body.name
                    ),
                ));
            }
        }
        near_clones.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.cmp(&b.1))
        });
        out.extend(near_clones.into_iter().map(|(_, s)| s));
    }

    // Tier 4: drifted helper function names across distinct non-test files
    if opts.tier == DuplicateTier::All && out.len() < limit {
        let remaining = limit - out.len();
        out.extend(helper_drift(c, remaining)?);
    }

    out.truncate(limit);
    Ok(out)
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
    let mut fan_map: HashMap<String, i64> = HashMap::new();
    {
        let mut query = c.prepare(
            "SELECT files.path, count(DISTINCT calls.file)
             FROM nodes JOIN calls ON calls.dst=nodes.name
             JOIN files ON files.id=nodes.file
             WHERE calls.file!=nodes.file
             GROUP BY files.path",
        )?;
        for r in query.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (p, f) = r?;
            fan_map.insert(p, f);
        }
    }
    let mut rows = Vec::new();
    for (file, count) in counts {
        let fan: i64 = *fan_map.get(file).unwrap_or(&0);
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
        "duplicates" => duplicates_with_opts(
            &root,
            &c,
            &DuplicateOptions {
                tier: DuplicateTier::All,
                threshold: 0.72,
                limit,
            },
        ),
        "helper-drift" => helper_drift(&c, limit),
        "hotspots" => hotspots(&root, &c, limit),
        "unused" => {
            let ambiguous = query::ambiguous_names(&c)?;
            let has_ep = table_exists(&c, "endpoints");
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
            let has_imp = table_exists(&c, "imports");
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

#[derive(Serialize, Debug, Clone, Default)]
pub struct DiffCheckReport {
    pub changed_files: Vec<String>,
    pub broken_refs: Vec<String>,
    pub arity_mismatches: Vec<String>,
    pub clone_drifts: Vec<String>,
}

fn baseline_bodies(
    root: &Path,
    base: Option<&str>,
    selected: &HashSet<String>,
) -> HashMap<String, Vec<parser::ExtractedBody>> {
    let mut out = HashMap::new();
    if selected.is_empty() {
        return out;
    }
    let rev = base.unwrap_or("HEAD");
    if rev.starts_with('-') || rev.is_empty() {
        return out;
    }
    let mut cmd = Command::new("git");
    crate::project::no_window(&mut cmd);
    let Ok(listing) = cmd
        .args(["ls-tree", "-r", "-l", "-z", rev, "--"])
        .current_dir(root)
        .output()
    else {
        return out;
    };
    if !listing.status.success() {
        return out;
    }
    let listing_text = String::from_utf8_lossy(&listing.stdout);
    let mut blobs = Vec::new();
    for entry in listing_text.split('\0').filter(|s| !s.is_empty()) {
        let Some((meta, path)) = entry.split_once('\t') else {
            continue;
        };
        let norm = path.replace('\\', "/");
        if !selected.contains(&norm) || !parser::supports(&norm) {
            continue;
        }
        let parts: Vec<_> = meta.split_whitespace().collect();
        if parts.len() == 4 && parts[3].parse::<usize>().unwrap_or(usize::MAX) <= 1024 * 1024 {
            blobs.push((norm, parts[2].to_string()));
        }
    }
    let mut parsers = HashMap::new();
    for chunk in blobs.chunks(128) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::process::Stdio;
        let mut cmd = Command::new("git");
        crate::project::no_window(&mut cmd);
        let Ok(mut child) = cmd
            .args(["cat-file", "--batch"])
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
        else {
            break;
        };
        let Some(mut input) = child.stdin.take() else {
            continue;
        };
        let Some(stdout) = child.stdout.take() else {
            continue;
        };
        let mut output = BufReader::new(stdout);
        for (path, hash) in chunk {
            if writeln!(input, "{hash}").is_err() {
                break;
            }
            let mut line = String::new();
            if output.read_line(&mut line).is_err() {
                break;
            }
            let Some(size) = line
                .split_whitespace()
                .nth(2)
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|n| *n <= 1024 * 1024)
            else {
                break;
            };
            let mut source = vec![0; size + 1];
            if output.read_exact(&mut source).is_err() {
                break;
            }
            if let Ok(text) = std::str::from_utf8(&source[..size]) {
                let bodies = parser::extract_function_bodies_with_cache(&mut parsers, path, text);
                if !bodies.is_empty() {
                    out.insert(path.clone(), bodies);
                }
            }
        }
        drop(input);
        let _ = child.wait();
    }
    out
}

/// Zero-LSP pre-flight audit of the current diff: broken references, arity mismatches
/// on unambiguously modified free functions, and unpropagated AST clone edits.
pub fn check_diff(
    root: &Path,
    id: &str,
    base: Option<&str>,
    limit: usize,
) -> Result<DiffCheckReport> {
    ensure_indexed(root, id)?;
    let lim = limit.clamp(1, 200);
    let changed_files: Vec<String> = crate::project::changed_since(root, base, true)?
        .into_iter()
        .filter(|p| engine::eligible(p))
        .collect();
    if changed_files.is_empty() {
        return Ok(DiffCheckReport::default());
    }
    let c = read(&storage::path(id))?;
    let broken_refs = broken(&c, root, base, lim)?;
    let hunks = brief::changed_hunk_ranges(root, base);
    let changed_set: HashSet<String> = changed_files
        .iter()
        .map(|f| f.replace('\\', "/"))
        .collect();

    // 1. Zero-LSP arity verification on unambiguous modified free functions.
    let mut arity_mismatches = Vec::new();
    if table_exists(&c, "node_contracts") && table_has_column(&c, "calls", "arg_count") {
        let mut seen_fn = HashSet::new();
        let mut touched_fns: Vec<(String, u32, Option<u32>)> = Vec::new();
        let mut stmt = c.prepare(
            "SELECT nc.name, nc.kind, nc.line, nc.end_line, nc.arity_min, nc.arity_max
             FROM node_contracts nc JOIN files f ON f.id = nc.file
             WHERE f.path = ?1 AND nc.kind = 'function' AND nc.arity_min IS NOT NULL",
        )?;
        for file in &changed_files {
            let norm = file.replace('\\', "/");
            let file_hunks = hunks.get(&norm);
            let rows: Vec<(String, String, u32, u32, u32, Option<u32>)> = stmt
                .query_map([file], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                })
                .ok()
                .map(|it| it.flatten().collect())
                .unwrap_or_default();
            for (name, _kind, line, end_line, amin, amax) in rows {
                let overlaps = match file_hunks {
                    Some(ranges) if !ranges.is_empty() => ranges
                        .iter()
                        .any(|&(hs, he)| line <= he && end_line.max(line) >= hs),
                    _ => false,
                };
                if overlaps && seen_fn.insert(name.to_lowercase()) {
                    touched_fns.push((name, amin, amax));
                }
            }
        }
        drop(stmt);

        let mut def_check = c.prepare_cached(
            "SELECT count(*), min(arity_min), max(arity_min), count(CASE WHEN arity_max IS NULL THEN 1 END), min(arity_max), max(arity_max)
             FROM node_contracts WHERE lower(name) = lower(?1) AND arity_min IS NOT NULL",
        )?;
        let mut call_stmt = c.prepare_cached(
            "SELECT f.path, cl.line, cl.arg_count
             FROM calls cl JOIN files f ON f.id = cl.file
             WHERE lower(cl.dst) = lower(?1) AND cl.arg_count IS NOT NULL
               AND (cl.arg_count < ?2 OR (?3 IS NOT NULL AND cl.arg_count > ?3))
             ORDER BY f.path, cl.line
             LIMIT ?4",
        )?;
        for (name, amin, amax) in touched_fns {
            // Require consistent arity across all definitions (no overloaded/ambiguous names or variadics).
            let ok_unique = def_check
                .query_row([&name], |r| {
                    let cnt: i64 = r.get(0)?;
                    let min_lo: Option<u32> = r.get(1)?;
                    let max_lo: Option<u32> = r.get(2)?;
                    let null_max: i64 = r.get(3)?;
                    let min_hi: Option<u32> = r.get(4)?;
                    let max_hi: Option<u32> = r.get(5)?;
                    Ok(cnt == 1
                        || (cnt > 1
                            && min_lo == max_lo
                            && (null_max == cnt || (null_max == 0 && min_hi == max_hi))))
                })
                .unwrap_or(false);
            if !ok_unique {
                continue;
            }
            let expected = match amax {
                Some(hi) if hi == amin => format!("{amin}"),
                Some(hi) => format!("{amin}..={hi}"),
                None => format!("{amin}+"),
            };
            if let Ok(rows) = call_stmt.query_map(
                params![&name, amin, amax, (lim - arity_mismatches.len()) as i64],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, u32>(1)?,
                        r.get::<_, u32>(2)?,
                    ))
                },
            ) {
                for (path, line, argc) in rows.flatten() {
                    arity_mismatches.push(format!(
                        "[arity] {path}:{line} calls {name} with {argc} args (expected {expected})"
                    ));
                    if arity_mismatches.len() >= lim {
                        break;
                    }
                }
            }
            if arity_mismatches.len() >= lim {
                break;
            }
        }
    }

    // 2. Clone-Propagation Guard: alert when a modified function matched an unedited AST clone.
    let mut clone_drifts = Vec::new();
    if table_exists(&c, "fn_bodies") {
        let base_map = baseline_bodies(root, base, &changed_set);
        if !base_map.is_empty() {
            type CurBodyRow = (String, String, u32, Vec<u8>, Vec<u8>, usize, Vec<u64>);
            let mut cur_bodies: Vec<CurBodyRow> = Vec::new();
            let mut cur_exact_by_file_name: HashMap<(String, String), Vec<[u8; 32]>> =
                HashMap::new();
            if let Ok(mut stmt) = c.prepare(
                "SELECT f.path, b.name, b.line, b.exact_hash, b.norm_hash, b.token_count, b.shingles
                 FROM fn_bodies b JOIN files f ON f.id = b.file",
            ) {
                if let Ok(rows) = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, u32>(2)?,
                        r.get::<_, Vec<u8>>(3)?,
                        r.get::<_, Vec<u8>>(4)?,
                        r.get::<_, usize>(5)?,
                        r.get::<_, Vec<u8>>(6)?,
                    ))
                }) {
                    for row in rows.flatten() {
                        if row.3.len() == 32 {
                            let eh: [u8; 32] = row.3.clone().try_into().unwrap();
                            cur_exact_by_file_name
                                .entry((row.0.replace('\\', "/"), row.1.clone()))
                                .or_default()
                                .push(eh);
                        }
                        let sh = decode_shingles_blob(&row.6);
                        cur_bodies.push((row.0.replace('\\', "/"), row.1, row.2, row.3, row.4, row.5, sh));
                    }
                }
            }

            let mut modified_keys = HashSet::new();
            let mut modified_base: Vec<(&str, &parser::ExtractedBody)> = Vec::new();
            for (file, bodies) in &base_map {
                for b in bodies {
                    let unchanged = cur_exact_by_file_name
                        .get(&(file.clone(), b.name.clone()))
                        .is_some_and(|list| list.contains(&b.exact_hash));
                    if !unchanged && b.token_count >= 14 && (b.end_line - b.line + 1) >= 5 {
                        modified_keys.insert((file.clone(), b.name.clone()));
                        modified_base.push((file.as_str(), b));
                    }
                }
            }

            let mut seen_alerts = HashSet::new();
            for (mfile, mb) in modified_base {
                for (ofile, oname, oline, _oexact, onorm, otoks, osh) in &cur_bodies {
                    if modified_keys.contains(&(ofile.clone(), oname.clone())) {
                        continue;
                    }
                    let pct = if onorm.as_slice() == mb.norm_hash.as_slice() && *otoks >= 14 {
                        Some(100u32)
                    } else if mb.shingles.len() >= 10 && osh.len() >= 10 {
                        let ratio = mb.token_count.min(*otoks) as f64
                            / mb.token_count.max(*otoks).max(1) as f64;
                        if ratio >= 0.60 {
                            let common = {
                                let (mut i, mut j, mut cnt) = (0usize, 0usize, 0usize);
                                while i < mb.shingles.len() && j < osh.len() {
                                    match mb.shingles[i].cmp(&osh[j]) {
                                        std::cmp::Ordering::Less => i += 1,
                                        std::cmp::Ordering::Greater => j += 1,
                                        std::cmp::Ordering::Equal => {
                                            cnt += 1;
                                            i += 1;
                                            j += 1;
                                        }
                                    }
                                }
                                cnt
                            };
                            let union = mb.shingles.len() + osh.len() - common;
                            let j = if union == 0 {
                                0.0
                            } else {
                                common as f64 / union as f64
                            };
                            (j >= 0.72).then_some((j * 100.0).round() as u32)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some(p) = pct {
                        if seen_alerts.insert((mfile.to_string(), mb.name.clone(), ofile.clone(), oname.clone())) {
                            clone_drifts.push(format!(
                                "[clone-drift] Modified {mfile}:{}, which matched {ofile}:L{oline} ({oname}) ({p}% AST clone) — verify if it needs the same change",
                                mb.name
                            ));
                            if clone_drifts.len() >= lim {
                                break;
                            }
                        }
                    }
                }
                if clone_drifts.len() >= lim {
                    break;
                }
            }
        }
    }

    Ok(DiffCheckReport {
        changed_files,
        broken_refs,
        arity_mismatches,
        clone_drifts,
    })
}

pub fn format_diff_check(rep: &DiffCheckReport) -> String {
    if rep.changed_files.is_empty() {
        return "No changed source files detected.".into();
    }
    let total = rep.broken_refs.len() + rep.arity_mismatches.len() + rep.clone_drifts.len();
    if total == 0 {
        return format!(
            "check-diff: clean ({} changed files, 0 broken refs, 0 arity mismatches, 0 clone drifts)",
            rep.changed_files.len()
        );
    }
    let mut lines = vec![format!(
        "## Diff Check ({} files, {} findings)",
        rep.changed_files.len(),
        total
    )];
    lines.extend(rep.broken_refs.iter().map(|s| format!("- [broken-ref] {s}")));
    lines.extend(rep.arity_mismatches.iter().map(|s| format!("- {s}")));
    lines.extend(rep.clone_drifts.iter().map(|s| format!("- {s}")));
    lines.join("\n")
}
