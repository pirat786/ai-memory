use super::*;
use std::collections::{HashSet, VecDeque};

#[derive(Serialize, Debug, Clone)]
pub struct Item {
    pub name: String,
    pub label: String,
    pub kind: String,
    pub file: String,
    pub line: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<u32>,
}

#[derive(Serialize, Debug)]
pub struct View {
    pub symbol: String,
    pub definitions: Vec<Item>,
    pub callers: Vec<Item>,
    pub callees: Vec<Item>,
    pub incoming: usize,
    pub outgoing: usize,
    pub matches: usize,
}

fn parse_query(query: &str) -> Result<(String, Option<String>, bool)> {
    if query.len() > 512 || query.chars().any(char::is_control) {
        return Err(fail("Invalid query"));
    }
    let trimmed = query.trim();
    let trimmed = crate::context::alias(trimmed).unwrap_or(trimmed);
    let is_path = trimmed.contains('/')
        || trimmed.contains('\\')
        || [
            ".rs", ".ts", ".tsx", ".js", ".jsx", ".py", ".go", ".vue", ".cs", ".java", ".cpp",
            ".c", ".h",
        ]
        .iter()
        .any(|ext| trimmed.to_lowercase().ends_with(ext));
    if is_path {
        return Ok((trimmed.to_string(), None, true));
    }
    let clean = trimmed.trim_end_matches("()");
    if let Some((qual, sym)) = clean.rsplit_once("::") {
        return Ok((
            sym.to_string(),
            (!qual.trim().is_empty()).then(|| qual.trim().to_string()),
            false,
        ));
    }
    if let Some((qual, sym)) = clean.rsplit_once('.') {
        return Ok((
            sym.to_string(),
            (!qual.trim().is_empty()).then(|| qual.trim().to_string()),
            false,
        ));
    }
    Ok((clean.to_string(), None, false))
}

fn norm_ident(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn items(c: &Connection, sql: &str, key: &str, limit: usize, offset: usize) -> Result<Vec<Item>> {
    let mut stmt = c.prepare(sql)?;
    let rows = stmt.query_map(params![key, limit, offset], |r| {
        Ok(Item {
            name: r.get(0)?,
            label: r.get(1)?,
            kind: r.get(2)?,
            file: r.get(3)?,
            line: r.get(4)?,
            lines: Vec::new(),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn query_db(c: &Connection, q: &str, limit: usize, offset: usize) -> Result<View> {
    let (key, qualifier, is_path) = parse_query(q)?;
    let n = limit.clamp(1, 200);
    let (definitions, matches) = if is_path {
        let defs = items(
            c,
            "SELECT name,label,kind,path,line FROM nodes JOIN files ON files.id=nodes.file
             WHERE instr(lower(path),lower(?1))>0
             ORDER BY kind IN ('function','method','class','interface') DESC,path,line
             LIMIT ?2 OFFSET ?3",
            &key,
            n,
            offset,
        )?;
        let m: usize = c.query_row(
            "SELECT count(*) FROM nodes JOIN files ON files.id=nodes.file WHERE instr(lower(path),lower(?1))>0",
            [&key],
            |r| r.get(0),
        )?;
        (defs, m)
    } else if key.is_empty() {
        let defs = items(
            c,
            "SELECT name,label,kind,path,line FROM nodes JOIN files ON files.id=nodes.file
             WHERE ?1='' ORDER BY kind='function' DESC, length(name)>6 DESC,name,path,line LIMIT ?2 OFFSET ?3",
            &key,
            n,
            offset,
        )?;
        let m: usize = c.query_row("SELECT count(*) FROM nodes", [], |r| r.get(0))?;
        (defs, m)
    } else {
        let mut defs = items(
            c,
            "SELECT name,label,kind,path,line FROM nodes JOIN files ON files.id=nodes.file
             WHERE instr(lower(name),lower(?1))>0
             ORDER BY lower(name)=lower(?1) DESC, lower(name) LIKE lower(?1)||'%' DESC,
                      kind IN ('function','method','class','interface') DESC, length(name), name, path, line
             LIMIT ?2 OFFSET ?3",
            &key,
            200,
            0,
        )?;
        let mut total_m: usize = c.query_row(
            "SELECT count(*) FROM nodes WHERE instr(lower(name),lower(?1))>0",
            [&key],
            |r| r.get(0),
        )?;
        if defs.is_empty() {
            let qnorm = norm_ident(&key);
            if !qnorm.is_empty() {
                let mut stmt = c.prepare(
                    "SELECT name,label,kind,path,line FROM nodes JOIN files ON files.id=nodes.file",
                )?;
                let all_rows = stmt.query_map([], |r| {
                    Ok(Item {
                        name: r.get(0)?,
                        label: r.get(1)?,
                        kind: r.get(2)?,
                        file: r.get(3)?,
                        line: r.get(4)?,
                        lines: Vec::new(),
                    })
                })?;
                for r in all_rows.flatten() {
                    if norm_ident(&r.name).contains(&qnorm) {
                        defs.push(r);
                    }
                }
                total_m = defs.len();
            }
        }
        if let Some(ref qual) = qualifier {
            let ql = qual.to_lowercase();
            defs.sort_by_key(|d| {
                let has_qual = d.label.to_lowercase().contains(&ql) || d.file.to_lowercase().contains(&ql);
                std::cmp::Reverse(has_qual)
            });
        }
        let end = (offset + n).min(defs.len());
        let paged = if offset < defs.len() {
            defs.drain(offset..end).collect()
        } else {
            Vec::new()
        };
        (paged, total_m)
    };

    let mut symbol = key.clone();
    let fetch_calls = |sym: &str| -> Result<(Vec<Item>, Vec<Item>, usize, usize)> {
        let callers = items(
            c,
            "SELECT src,label,'caller',path,line FROM calls JOIN files ON files.id=calls.file
             WHERE dst=?1 ORDER BY path,line LIMIT ?2 OFFSET ?3",
            sym,
            n,
            offset,
        )?;
        let callees = items(
            c,
            "SELECT dst,dst,'callee',path,line FROM calls JOIN files ON files.id=calls.file
             WHERE src=?1 ORDER BY dst IN ('map','filter','join','unwrap','clone','into','as_ref','collect','len','str','bool','getattr'),path,line LIMIT ?2 OFFSET ?3",
            sym,
            n,
            offset,
        )?;
        let inc: usize = c.query_row("SELECT count(*) FROM calls WHERE dst=?", [sym], |r| r.get(0))?;
        let out: usize = c.query_row("SELECT count(*) FROM calls WHERE src=?", [sym], |r| r.get(0))?;
        Ok((callers, callees, inc, out))
    };

    let (mut callers, mut callees, mut incoming, mut outgoing) = fetch_calls(&symbol)?;
    if incoming == 0 && outgoing == 0 && !definitions.is_empty() {
        let unique_names: Vec<&str> = {
            let mut names = Vec::new();
            for d in &definitions {
                if !names.contains(&d.name.as_str()) {
                    names.push(d.name.as_str());
                }
            }
            names
        };
        let resolved = unique_names
            .iter()
            .copied()
            .find(|name| name.eq_ignore_ascii_case(&symbol))
            .or_else(|| (unique_names.len() == 1).then_some(unique_names[0]));
        if let Some(res_name) = resolved {
            if res_name != symbol {
                symbol = res_name.to_string();
                let res = fetch_calls(&symbol)?;
                callers = res.0;
                callees = res.1;
                incoming = res.2;
                outgoing = res.3;
            }
        }
    }

    Ok(View {
        matches,
        incoming,
        outgoing,
        symbol,
        definitions,
        callers,
        callees,
    })
}

pub fn view(id: &str, q: &str, limit: usize, offset: usize) -> Result<View> {
    let c = read(&storage::path(id))?;
    let tx = c.unchecked_transaction()?;
    query_db(&tx, q, limit, offset)
}

// Paginate after grouping so repeated calls cannot spill onto another page.
fn grouped(c: &Connection, key: &str, incoming: bool, offset: usize) -> Result<(Vec<Item>, usize)> {
    let (name, label, filter, kind) = if incoming {
        ("src", "label", "dst", "caller")
    } else {
        ("dst", "dst", "src", "callee")
    };
    let group = if incoming {
        "calls.label"
    } else {
        "calls.src COLLATE BINARY"
    };
    let sql = format!(
        "SELECT {name},{label},path,group_concat(line,',' ORDER BY line),count(*) OVER ()
        FROM calls JOIN files ON files.id=calls.file
        WHERE {filter}=?1 GROUP BY path,{name} COLLATE BINARY,{group}
        ORDER BY count(*) DESC,path,min(line),{name},label LIMIT 6 OFFSET ?2"
    );
    let mut statement = c.prepare(&sql)?;
    let mut rows = statement.query(params![key, offset])?;
    let mut result = Vec::new();
    let mut total = 0;
    while let Some(row) = rows.next()? {
        let lines: Vec<u32> = row
            .get::<_, String>(3)?
            .split(',')
            .filter_map(|s| s.parse().ok())
            .collect();
        total = row.get(4)?;
        result.push(Item {
            name: row.get(0)?,
            label: row.get(1)?,
            kind: kind.into(),
            file: row.get(2)?,
            line: lines.first().copied().unwrap_or_default(),
            lines,
        });
    }
    Ok((result, total))
}

#[derive(Serialize)]
pub struct Diagram {
    #[serde(flatten)]
    pub view: View,
    pub caller_groups: usize,
    pub callee_groups: usize,
    pub example: bool,
    pub exact: usize,
}

pub fn diagram(id: &str, q: &str, offset: usize) -> Result<Diagram> {
    let c = read(&storage::path(id))?;
    let tx = c.unchecked_transaction()?;
    build_diagram(&tx, q, offset)
}

pub(super) fn build_diagram(c: &Connection, q: &str, offset: usize) -> Result<Diagram> {
    use rusqlite::OptionalExtension;
    let example = q.trim().is_empty();
    let key = if example {
        // Start on a real function with visible edges in both directions.
        c.query_row("SELECT n.name FROM nodes n JOIN files f ON f.id=n.file
            WHERE n.kind='function' AND length(n.name) BETWEEN 7 AND 24
            AND n.name NOT GLOB '_*' AND f.path NOT LIKE '%test%' AND f.path NOT LIKE '%spec.%'
            AND (SELECT count(*) FROM nodes WHERE name=n.name)=1
            AND (SELECT count(*) FROM calls WHERE src=n.name) BETWEEN 2 AND 6
            AND (SELECT count(*) FROM calls WHERE dst=n.name) BETWEEN 2 AND 8
            ORDER BY (SELECT count(DISTINCT dst) FROM calls WHERE src=n.name AND dst IN (SELECT name FROM nodes)) DESC,
            abs((SELECT count(*) FROM calls WHERE dst=n.name)-4),length(n.name),n.name LIMIT 1",
            [],|r|r.get(0)).optional()?.unwrap_or_default()
    } else {
        q.to_owned()
    };
    let mut view = query_db(c, &key, 6, offset)?;
    let exact = c.query_row(
        "SELECT count(*) FROM nodes WHERE name=?1",
        [&view.symbol],
        |r| r.get(0),
    )?;
    let (callers, caller_groups) = grouped(c, &view.symbol, true, offset)?;
    let (callees, callee_groups) = grouped(c, &view.symbol, false, offset)?;
    view.callers = callers;
    view.callees = callees;
    Ok(Diagram {
        view,
        caller_groups,
        callee_groups,
        example,
        exact,
    })
}

fn line(d: &Item) -> String {
    format!("{}  {}:{}", d.label, d.file, d.line)
}
fn render(v: &View, indexed: bool) -> String {
    let mut lines = Vec::new();
    for d in v.definitions.iter().take(4) {
        lines.push(format!("{} {}", d.kind, line(d)));
    }
    for (name, items, total) in [
        ("caller", &v.callers, v.incoming),
        ("calls", &v.callees, v.outgoing),
    ] {
        for d in items.iter().take(5) {
            lines.push(format!("{name} {}", line(d)));
        }
        if total > 5 {
            lines.push(format!("+{} more", total - 5));
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    let mode = if indexed { "index" } else { "live" };
    format!(
        "\n## SpannerCG ({mode}, links by name)\n- {}\n",
        lines.join("\n- ")
    )
}

// Do not return known stale locations from a previous checkout or edit.
fn locations_current(root: &Path, id: &str, v: &View) -> Result<bool> {
    let root = root.canonicalize()?;
    let c = read(&storage::path(id))?;
    let mut statement = c.prepare("SELECT stamp FROM files WHERE path=?")?;
    let mut seen = HashSet::new();
    for row in v.definitions.iter().chain(&v.callers).chain(&v.callees) {
        if seen.insert(&row.file) {
            let stored: String = statement.query_row([&row.file], |row| row.get(0))?;
            if !engine::eligible(&row.file)
                || stamp(&root, &row.file).is_none_or(|(current, _)| current != stored)
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub fn lookup(
    root: &Path,
    current_id: &str,
    repo: Option<&str>,
    q: &str,
) -> std::result::Result<String, String> {
    let target = match repo {
        Some(name) => {
            engine::checkout(root, name).ok_or("Expected a matching local sibling checkout")?
        }
        None => root.to_owned(),
    };
    let key = parse_query(q).map_err(|e| e.to_string())?.0;
    if key.is_empty() {
        return Err("Expected a symbol".into());
    }
    let id = if repo.is_some() {
        crate::project::detect_project(Some(&target)).id
    } else {
        current_id.to_owned()
    };
    if let Ok(Some(stats)) = status(&id) {
        if target.canonicalize().ok().as_deref() == Some(Path::new(&stats.root)) {
            if let Ok(v) = view(&id, &key, 6, 0) {
                let text = if locations_current(&target, &id, &v).unwrap_or(false) {
                    render(&v, true)
                } else {
                    String::new()
                };
                if !text.is_empty() {
                    return Ok(text);
                }
            }
        }
    }
    let hits = engine::matching(&target, &key);
    if hits.is_empty() {
        return Ok(String::new());
    }
    let live = || -> Result<String> {
        let c = Connection::open_in_memory()?;
        schema(&c)?;
        let rows = engine::parse(&target, &hits[..hits.len().min(80)])?;
        for p in rows {
            insert(&c, p, "")?;
        }
        let mut text = render(&query_db(&c, &key, 6, 0)?, false);
        if hits.len() > 80 && !text.is_empty() {
            text.push_str(&format!(
                "Partial: first 80 of {} files. Run aimem code index.\n",
                hits.len()
            ));
        }
        Ok(text)
    };
    if let Ok(s) = live() {
        if !s.is_empty() {
            return Ok(s);
        }
    }
    Ok(format!(
        "\n## Git ({} files)\n- {}\n",
        hits.len(),
        hits.iter()
            .take(6)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n- ")
    ))
}

pub fn impact(id: &str, q: &str, tests: bool, limit: usize) -> Result<Vec<String>> {
    let c = read(&storage::path(id))?;
    let mut seen = HashSet::new();
    let mut queue = VecDeque::from([(parse_query(q)?.0, 0)]);
    let mut lines = Vec::new();
    while let Some((name, depth)) = queue.pop_front() {
        if depth >= 3 || !seen.insert(name.to_lowercase()) {
            continue;
        }
        if seen.len() > 200 {
            break;
        }
        let callers = items(
            &c,
            "SELECT src,label,'caller',path,line FROM calls JOIN files ON files.id=calls.file
           WHERE dst=?1 ORDER BY path,line LIMIT ?2 OFFSET ?3",
            &name,
            500,
            0,
        )?;
        for row in callers {
            let file = row.file.to_lowercase();
            if !tests || ["test", "spec"].iter().any(|s| file.contains(s)) {
                lines.push(format!("{} <- {} (depth {})", name, line(&row), depth + 1));
                if lines.len() >= limit {
                    return Ok(lines);
                }
            }
            if row.name != "<module>" {
                queue.push_back((row.name, depth + 1));
            }
        }
    }
    Ok(lines)
}
