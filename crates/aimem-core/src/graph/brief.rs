use super::*;
use crate::db::Database;
use std::collections::HashSet;

#[derive(Serialize, Debug, Clone)]
pub struct BriefMemory {
    pub id: String,
    pub kind: String,
    pub via: String,
    pub content: String,
}

#[derive(Serialize, Debug)]
pub struct Brief {
    pub target: String,
    pub is_file: bool,
    pub resolved_file: Option<String>,
    pub definitions: Vec<query::Item>,
    pub file_symbols: Vec<query::TreeSymbol>,
    pub callers: Vec<query::Item>,
    pub callees: Vec<query::Item>,
    pub incoming: usize,
    pub outgoing: usize,
    pub tests: Vec<String>,
    pub impact: Vec<String>,
    pub memories: Vec<BriefMemory>,
}

#[derive(Serialize, Debug)]
pub struct DiffImpact {
    pub changed_files: Vec<String>,
    pub symbols: Vec<query::Item>,
    pub external_callers: Vec<String>,
    pub tests: Vec<String>,
    pub memories: Vec<BriefMemory>,
}

fn compact_text(s: &str, max_chars: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        flat
    } else {
        let mut out: String = flat.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

pub(super) fn fetch_memories(
    db: Option<&Database>,
    project_id: &str,
    symbol: &str,
    files: &[String],
    limit: usize,
) -> Vec<BriefMemory> {
    let Some(db) = db else {
        return Vec::new();
    };
    db.memories_for_code(project_id, symbol, files, limit)
        .unwrap_or_default()
        .into_iter()
        .map(|(m, via)| BriefMemory {
            id: crate::text::short_id(&m.id).to_string(),
            kind: m.kind,
            via,
            content: compact_text(&m.content, 160),
        })
        .collect()
}

fn resolve_indexed_file(c: &Connection, target: &str) -> Option<String> {
    let norm = target.trim().replace('\\', "/");
    if norm.is_empty() {
        return None;
    }
    let lower = norm.to_ascii_lowercase();
    let looks_like_file = norm.contains('/')
        || engine::SOURCE_EXTENSIONS
            .iter()
            .any(|ext| lower.ends_with(ext) && lower.as_bytes().get(lower.len().saturating_sub(ext.len() + 1)) == Some(&b'.'));
    if !looks_like_file {
        return None;
    }
    resolve_file_path(c, &norm).ok().flatten()
}

fn external_callers_for(
    c: &Connection,
    symbols: &[String],
    exclude_files: &HashSet<String>,
    limit: usize,
) -> Vec<query::Item> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let Ok(mut stmt) = c.prepare(
        "SELECT src, label, dst, path, line FROM calls JOIN files ON files.id=calls.file
         WHERE dst=?1 ORDER BY path, line LIMIT 60",
    ) else {
        return out;
    };
    for sym in symbols {
        if out.len() >= limit {
            break;
        }
        let Ok(rows) = stmt.query_map([sym], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, u32>(4)?,
            ))
        }) else {
            continue;
        };
        for r in rows.flatten() {
            let (src, label, _dst, file, line) = r;
            if exclude_files.contains(&file) {
                continue;
            }
            let key = format!("{src}:{file}:{line}");
            if seen.insert(key) {
                out.push(query::Item {
                    name: src,
                    label,
                    kind: "caller".into(),
                    file,
                    line,
                    lines: Vec::new(),
                });
                if out.len() >= limit {
                    break;
                }
            }
        }
    }
    out
}

pub fn brief(id: &str, target: &str, db: Option<&Database>, limit: usize) -> Result<Brief> {
    let c = read(&storage::path(id))?;
    let tx = c.unchecked_transaction()?;
    let ambiguous = query::ambiguous_names(&tx)?;
    let n = limit.clamp(1, 50);

    if let Some(resolved_file) = resolve_indexed_file(&tx, target) {
        let file_symbols = query::build_file_symbols(&tx, &resolved_file)?;
        let non_generic: Vec<String> = file_symbols
            .iter()
            .filter(|s| s.name != "<module>" && !ambiguous.contains(&s.name.to_ascii_lowercase()))
            .map(|s| s.name.clone())
            .collect();
        let exclude: HashSet<String> = std::iter::once(resolved_file.clone()).collect();
        let callers = external_callers_for(&tx, &non_generic, &exclude, n);

        let aliases = crate::db::load_config().aliases;
        let mut tests = Vec::new();
        let mut seen_tests = HashSet::new();
        for sym in non_generic.iter().take(5) {
            if tests.len() >= 8 {
                break;
            }
            tests.extend(query::unique_impact_with_aliases(
                &tx,
                sym,
                true,
                (8 - tests.len()).min(6),
                &mut seen_tests,
                &aliases,
            )?);
        }

        let incoming = file_symbols.iter().map(|s| s.incoming).sum();
        let outgoing = file_symbols.iter().map(|s| s.outgoing).sum();
        let stem = Path::new(&resolved_file)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let memories = fetch_memories(db, id, stem, std::slice::from_ref(&resolved_file), 6);

        return Ok(Brief {
            target: target.to_string(),
            is_file: true,
            resolved_file: Some(resolved_file),
            definitions: Vec::new(),
            file_symbols,
            callers,
            callees: Vec::new(),
            incoming,
            outgoing,
            tests,
            impact: Vec::new(),
            memories,
        });
    }

    let view = query::query_db(&tx, target, n, 0)?;
    let tests = query::impact_db(&tx, &view.symbol, true, 6).unwrap_or_default();
    let impact = query::impact_db(&tx, &view.symbol, false, 8).unwrap_or_default();

    let mut files: Vec<String> = Vec::new();
    for d in &view.definitions {
        if !files.contains(&d.file) {
            files.push(d.file.clone());
        }
    }
    for row in view.callers.iter().chain(&view.callees) {
        if !files.contains(&row.file) && files.len() < 12 {
            files.push(row.file.clone());
        }
    }
    let memories = fetch_memories(db, id, &view.symbol, &files, 6);

    Ok(Brief {
        target: target.to_string(),
        is_file: false,
        resolved_file: view.definitions.first().map(|d| d.file.clone()),
        definitions: view.definitions,
        file_symbols: Vec::new(),
        callers: view.callers,
        callees: view.callees,
        incoming: view.incoming,
        outgoing: view.outgoing,
        tests,
        impact,
        memories,
    })
}

pub fn format_brief(b: &Brief) -> String {
    let mut lines = Vec::new();
    if b.is_file {
        let path = b.resolved_file.as_deref().unwrap_or(&b.target);
        lines.push(format!(
            "## Brief: {path} ({} symbols, {} in / {} out)",
            b.file_symbols.len(),
            b.incoming,
            b.outgoing
        ));
        if !b.file_symbols.is_empty() {
            lines.push("Symbols:".into());
            for s in b.file_symbols.iter().take(20) {
                lines.push(format!(
                    "  {} {} :{}  (in {}, out {})",
                    s.kind, s.label, s.line, s.incoming, s.outgoing
                ));
            }
            if b.file_symbols.len() > 20 {
                lines.push(format!("  +{} more", b.file_symbols.len() - 20));
            }
        }
        if !b.callers.is_empty() {
            lines.push("External callers:".into());
            for c in &b.callers {
                lines.push(format!("  {}  {}:{}", c.label, c.file, c.line));
            }
        }
    } else {
        lines.push(format!(
            "## Brief: {} ({} defs, {} callers, {} callees)",
            b.target,
            b.definitions.len(),
            b.incoming,
            b.outgoing
        ));
        if !b.definitions.is_empty() {
            lines.push("Definitions:".into());
            for d in b.definitions.iter().take(8) {
                lines.push(format!("  {} {}  {}:{}", d.kind, d.label, d.file, d.line));
            }
        }
        if !b.callers.is_empty() {
            lines.push(format!("Callers ({}):", b.incoming));
            for c in b.callers.iter().take(8) {
                lines.push(format!("  {}  {}:{}", c.label, c.file, c.line));
            }
        }
        if !b.callees.is_empty() {
            lines.push(format!("Callees ({}):", b.outgoing));
            for c in b.callees.iter().take(8) {
                lines.push(format!("  {}  {}:{}", c.label, c.file, c.line));
            }
        }
        if !b.impact.is_empty() {
            lines.push("Impact (up to 3 levels):".into());
            for row in b.impact.iter().take(8) {
                lines.push(format!("  {row}"));
            }
        }
    }
    if !b.tests.is_empty() {
        lines.push("Affected tests:".into());
        for t in &b.tests {
            lines.push(format!("  {t}"));
        }
    }
    if !b.memories.is_empty() {
        lines.push("Linked memories:".into());
        for m in &b.memories {
            lines.push(format!("  [{}#{}] ({}) {}", m.kind, m.id, m.via, m.content));
        }
    }
    lines.join("\n")
}

pub fn diff_impact(
    root: &Path,
    id: &str,
    db: Option<&Database>,
    limit: usize,
) -> Result<DiffImpact> {
    ensure_indexed(root, id)?;
    diff_from(root, id, db, limit, None)
}

fn parse_hunk_new_range(header: &str) -> Option<(u32, u32)> {
    let rest = header.split_once(" +")?.1;
    let range_str = rest.split_whitespace().next()?;
    let (start_s, count_s) = match range_str.split_once(',') {
        Some((s, c)) => (s, c),
        None => (range_str, "1"),
    };
    let start: u32 = start_s.parse().ok()?;
    let count: u32 = count_s.parse().ok()?;
    if count == 0 {
        let line = start.max(1);
        Some((line, line))
    } else {
        Some((start.max(1), start.saturating_add(count.saturating_sub(1))))
    }
}

pub(super) fn changed_hunk_ranges(
    root: &Path,
    base: Option<&str>,
) -> HashMap<String, Vec<(u32, u32)>> {
    let mut map: HashMap<String, Vec<(u32, u32)>> = HashMap::new();
    let mut run_diff = |spec: Option<String>| {
        let mut cmd = std::process::Command::new("git");
        crate::project::no_window(&mut cmd);
        cmd.current_dir(root)
            .args(["diff", "-U0", "--no-color", "--no-ext-diff", "--no-textconv"]);
        if let Some(ref s) = spec {
            cmd.arg(s);
        }
        cmd.arg("--");
        let Ok(out) = cmd.output() else {
            return;
        };
        if !out.status.success() {
            return;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut cur_file: Option<String> = None;
        for line in text.lines() {
            if let Some(p) = line.strip_prefix("+++ b/") {
                cur_file = Some(p.trim().replace('\\', "/"));
            } else if line.starts_with("+++ /dev/null") {
                cur_file = None;
            } else if line.starts_with("@@ ") {
                if let (Some(ref file), Some(range)) = (&cur_file, parse_hunk_new_range(line)) {
                    map.entry(file.clone()).or_default().push(range);
                }
            }
        }
    };
    if let Some(b) = base {
        if !b.is_empty() && !b.starts_with('-') {
            run_diff(Some(format!("{b}...HEAD")));
        }
    }
    if crate::project::git_head_rev(root).is_some() {
        run_diff(Some("HEAD".into()));
    }
    map
}

pub fn diff_from(
    root: &Path,
    id: &str,
    db: Option<&Database>,
    limit: usize,
    base: Option<&str>,
) -> Result<DiffImpact> {
    let changed_files: Vec<String> = crate::project::changed_since(root, base, true)?
        .into_iter()
        .filter(|p| engine::eligible(p))
        .collect();
    if changed_files.is_empty() {
        return Ok(DiffImpact {
            changed_files: Vec::new(),
            symbols: Vec::new(),
            external_callers: Vec::new(),
            tests: Vec::new(),
            memories: Vec::new(),
        });
    }

    let c = read(&storage::path(id))?;
    let tx = c.unchecked_transaction()?;
    let ambiguous = query::ambiguous_names(&tx)?;
    let hunks = changed_hunk_ranges(root, base);
    let n = limit.clamp(1, 5000);
    let changed_set: HashSet<String> = changed_files.iter().cloned().collect();

    let mut symbols = Vec::new();
    let mut query_names = Vec::new();
    let mut seen_names = HashSet::new();
    let mut span_stmt = tx.prepare(
        "SELECT n.name, n.label, n.kind, n.line, n.end_line
         FROM nodes n JOIN files f ON f.id = n.file
         WHERE f.path = ?1
         ORDER BY n.line ASC",
    )?;
    for file in &changed_files {
        let rows: Vec<(String, String, String, u32, u32)> = span_stmt
            .query_map([file], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                ))
            })
            .ok()
            .map(|it| it.flatten().collect())
            .unwrap_or_default();
        if rows.is_empty() {
            continue;
        }
        let file_hunks = hunks.get(&file.replace('\\', "/"));
        let filtered: Vec<&(String, String, String, u32, u32)> = match file_hunks {
            Some(ranges) if !ranges.is_empty() => {
                let hits: Vec<_> = rows
                    .iter()
                    .filter(|(_, _, _, line, end_line)| {
                        let hi = (*end_line).max(*line);
                        ranges.iter().any(|&(hs, he)| *line <= he && hi >= hs)
                    })
                    .collect();
                if hits.is_empty() {
                    rows.iter().collect()
                } else {
                    hits
                }
            }
            _ => rows.iter().collect(),
        };
        for (name, label, kind, line, _) in filtered {
            if matches!(
                kind.as_str(),
                "function" | "method" | "class" | "struct" | "interface" | "object" | "const"
            ) {
                if !ambiguous.contains(&name.to_ascii_lowercase())
                    && seen_names.insert(name.to_lowercase())
                {
                    query_names.push(name.clone());
                }
                symbols.push(query::Item {
                    name: name.clone(),
                    label: label.clone(),
                    kind: kind.clone(),
                    file: file.clone(),
                    line: *line,
                    lines: Vec::new(),
                });
            }
        }
    }
    drop(span_stmt);

    for old in review::removed(root, base, &changed_files)?.names {
        if seen_names.insert(old.to_lowercase()) {
            query_names.push(old)
        }
    }
    let ext = external_callers_for(&tx, &query_names, &changed_set, n.min(50));
    let external_callers: Vec<String> = ext
        .into_iter()
        .map(|item| format!("{}  {}:{}", item.label, item.file, item.line))
        .collect();

    let mut tests = Vec::new();
    let mut seen_tests = HashSet::new();
    tests.extend(
        changed_files
            .iter()
            .filter(|file| query::is_test_path(file) && root.join(file).is_file())
            .cloned(),
    );
    tests.truncate(n);
    let aliases = crate::db::load_config().aliases;
    for sym in &query_names {
        if tests.len() >= n {
            break;
        }
        tests.extend(query::unique_impact_with_aliases(
            &tx,
            sym,
            true,
            (n - tests.len()).min(5),
            &mut seen_tests,
            &aliases,
        )?);
    }

    let top_sym = query_names.first().map(String::as_str).unwrap_or("");
    let memories = fetch_memories(db, id, top_sym, &changed_files, 6);

    Ok(DiffImpact {
        changed_files,
        symbols,
        external_callers,
        tests,
        memories,
    })
}

pub fn format_diff_impact(d: &DiffImpact) -> String {
    if d.changed_files.is_empty() {
        return "No changed source files detected.".into();
    }
    let mut lines = Vec::new();
    lines.push(format!(
        "## Diff Impact ({} files, {} symbols)",
        d.changed_files.len(),
        d.symbols.len()
    ));
    lines.push("Changed files:".into());
    for f in &d.changed_files {
        lines.push(format!("  {f}"));
    }
    if !d.external_callers.is_empty() {
        lines.push("External callers:".into());
        for c in &d.external_callers {
            lines.push(format!("  {c}"));
        }
    }
    if !d.tests.is_empty() {
        lines.push("Affected tests:".into());
        for t in &d.tests {
            lines.push(format!("  {t}"));
        }
    }
    if !d.memories.is_empty() {
        lines.push("Linked memories:".into());
        for m in &d.memories {
            lines.push(format!("  [{}#{}] ({}) {}", m.kind, m.id, m.via, m.content));
        }
    }
    lines.join("\n")
}
