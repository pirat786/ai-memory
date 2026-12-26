use super::*;
use std::collections::{HashMap, HashSet, VecDeque};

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

fn parse_query_with_aliases(
    query: &str,
    aliases: &HashMap<String, String>,
) -> Result<(String, Option<String>, bool)> {
    if query.len() > 512 || query.chars().any(char::is_control) {
        return Err(fail("Invalid query"));
    }
    let trimmed = query.trim();
    let lower_orig = trimmed.to_lowercase();
    let trimmed = aliases.get(&lower_orig).map(String::as_str).unwrap_or(trimmed);
    let lower = trimmed.to_ascii_lowercase();
    let is_path = trimmed.contains('/')
        || trimmed.contains('\\')
        || [
            ".rs", ".ts", ".tsx", ".js", ".jsx", ".py", ".go", ".vue", ".cs", ".java", ".cpp",
            ".c", ".h",
        ]
        .iter()
        .any(|ext| lower.ends_with(ext));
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

fn parse_query(query: &str) -> Result<(String, Option<String>, bool)> {
    let config = crate::db::load_config();
    parse_query_with_aliases(query, &config.aliases)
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
             ORDER BY kind IN ('function','method','class','struct','interface','trait','enum') DESC,path,line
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
                      kind IN ('function','method','class','struct','interface','trait','enum') DESC, length(name), name, path, line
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
                    let raw_name = r.get_ref(0)?.as_str()?;
                    if !norm_ident(raw_name).contains(&qnorm) {
                        return Ok(None);
                    }
                    Ok(Some(Item {
                        name: raw_name.to_string(),
                        label: r.get(1)?,
                        kind: r.get(2)?,
                        file: r.get(3)?,
                        line: r.get(4)?,
                        lines: Vec::new(),
                    }))
                })?;
                for r in all_rows.flatten().flatten() {
                    defs.push(r);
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
        "\n## Code Graph ({mode}, links by name)\n- {}\n",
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
        if target.canonicalize().ok().as_deref() == Some(Path::new(&stats.root))
            && ensure_indexed(&target, &id).is_ok()
        {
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

#[derive(Serialize, Debug, Clone)]
pub struct TreeSymbol {
    pub name: String,
    pub label: String,
    pub kind: String,
    pub line: u32,
    pub incoming: usize,
    pub outgoing: usize,
}

#[derive(Serialize, serde::Deserialize, Debug, Clone)]
pub struct TreeFile {
    pub path: String,
    pub symbol_count: usize,
    pub call_count: usize,
}

#[derive(Serialize, serde::Deserialize, Debug, Clone)]
pub struct TreeHub {
    pub name: String,
    pub label: String,
    pub kind: String,
    pub file: String,
    pub line: u32,
    pub incoming: usize,
    pub outgoing: usize,
}

#[derive(Serialize, serde::Deserialize, Debug, Clone)]
pub struct ModuleEdge {
    pub from: String,
    pub to: String,
    pub count: usize,
}

#[derive(Serialize, serde::Deserialize, Debug, Clone)]
pub struct ProjectTree {
    pub total_files: usize,
    pub total_symbols: usize,
    pub total_calls: usize,
    pub hubs: Vec<TreeHub>,
    pub module_edges: Vec<ModuleEdge>,
    pub files: Vec<TreeFile>,
}

pub fn is_test_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.starts_with("tests.")
        || lower.starts_with("spec/")
        || lower.contains("/spec/")
        || lower.contains("/test")
        || lower.contains("/tests/")
        || lower.contains("__tests__")
        || lower.contains("_test.")
        || lower.contains(".test.")
        || lower.contains(".spec.")
        || lower.starts_with("test_")
        || lower.starts_with("tests/")
}

pub(super) fn is_migration_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.contains("alembic/versions")
        || lower.contains("/migrations/")
        || lower.starts_with("migrations/")
}

pub(super) fn lang_family(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "vue" | "svelte" => "js",
        "py" => "py",
        "rs" => "rs",
        "go" => "go",
        "c" | "h" | "cpp" | "cc" | "hpp" => "c",
        "java" | "kt" | "scala" => "jvm",
        "cs" => "cs",
        "rb" => "rb",
        "php" => "php",
        _ => "other",
    }
}

/// Bare calls cannot disambiguate symbols defined in multiple files.
pub(super) fn ambiguous_names(c: &Connection) -> Result<HashSet<String>> {
    let mut statement =
        c.prepare("SELECT lower(name) FROM nodes GROUP BY name HAVING count(DISTINCT file)>1")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn module_key(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() <= 1 {
        return "(root)".to_string();
    }
    let first = parts[0];
    if matches!(first, "crates" | "packages" | "apps" | "services" | "src") && parts.len() >= 3 {
        format!("{first}/{}", parts[1])
    } else {
        first.to_string()
    }
}

fn kind_priority(kind: &str) -> u8 {
    match kind {
        "function" | "method" => 3,
        "class" | "struct" | "interface" | "trait" | "enum" | "object" => 2,
        _ => 1,
    }
}

pub fn tree(id: &str) -> Result<ProjectTree> {
    let c = read(&storage::path(id))?;
    let tx = c.unchecked_transaction()?;
    let updated: Option<String> = tx
        .query_row("SELECT updated FROM meta LIMIT 1", [], |r| r.get(0))
        .ok();
    if let Some(ref u) = updated {
        if let Some(mem_tree) = super::memcache::get_tree(id, u) {
            crate::telemetry::record_cache(crate::telemetry::CacheKind::TreeCache, true);
            return Ok(mem_tree);
        }
    }
    if let Ok(raw) = tx.query_row(
        "SELECT tc.json FROM tree_cache tc JOIN meta m ON tc.updated = m.updated LIMIT 1",
        [],
        |r| r.get::<_, String>(0),
    ) {
        if let Ok(cached) = serde_json::from_str::<ProjectTree>(&raw) {
            if let Some(ref u) = updated {
                super::memcache::put_tree(id, u, cached.clone());
            }
            crate::telemetry::record_cache(crate::telemetry::CacheKind::TreeCache, true);
            return Ok(cached);
        }
    }
    crate::telemetry::record_cache(crate::telemetry::CacheKind::TreeCache, false);
    let built = build_tree(&tx)?;
    if let Some(ref u) = updated {
        super::memcache::put_tree(id, u, built.clone());
    }
    Ok(built)
}

pub(super) fn build_tree(c: &Connection) -> Result<ProjectTree> {
    let ambiguous = ambiguous_names(c)?;
    let mut external = HashSet::new();
    let mut statement=c.prepare("SELECT DISTINCT lower(dst),path FROM calls JOIN files ON calls.file=files.id WHERE NOT EXISTS (SELECT 1 FROM nodes WHERE nodes.file=calls.file AND nodes.name=calls.dst)")?;
    for row in statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })? {
        let (name, path) = row?;
        external.insert((name, lang_family(&path)));
    }
    let mut incoming_map: HashMap<(String, &'static str), usize> = HashMap::new();
    {
        let mut stmt = c.prepare(
            "SELECT lower(c.dst), f.path, count(*)
             FROM calls c JOIN files f ON f.id=c.file
             GROUP BY lower(c.dst), f.path",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, usize>(2)?,
            ))
        })?;
        for r in rows {
            let (k, path, v) = r?;
            *incoming_map.entry((k, lang_family(&path))).or_insert(0) += v;
        }
    }
    let mut outgoing_map: HashMap<(String, &'static str), usize> = HashMap::new();
    {
        let mut stmt = c.prepare(
            "SELECT lower(c.src), f.path, count(*)
             FROM calls c JOIN files f ON f.id=c.file
             GROUP BY lower(c.src), f.path",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, usize>(2)?,
            ))
        })?;
        for r in rows {
            let (k, path, v) = r?;
            *outgoing_map.entry((k, lang_family(&path))).or_insert(0) += v;
        }
    }

    let mut files = Vec::new();
    let mut total_symbols = 0usize;
    let mut total_calls = 0usize;
    {
        let mut stmt = c.prepare(
            "SELECT f.path,
                    (SELECT count(*) FROM nodes n WHERE n.file=f.id),
                    (SELECT count(*) FROM calls c WHERE c.file=f.id)
             FROM files f ORDER BY f.path",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(TreeFile {
                path: r.get(0)?,
                symbol_count: r.get(1)?,
                call_count: r.get(2)?,
            })
        })?;
        for r in rows {
            let f = r?;
            total_symbols += f.symbol_count;
            total_calls += f.call_count;
            files.push(f);
        }
    }
    let total_files = files.len();

    // Collect symbol definitions for hubs and language-scoped symbol -> module mapping
    let mut best_hub: HashMap<(String, &'static str), (u8, bool, TreeHub)> = HashMap::new();
    let mut sym_modules: HashMap<(String, &'static str), HashSet<String>> = HashMap::new();
    let mut sym_preferred_module: HashMap<(String, &'static str), (bool, String)> = HashMap::new();
    {
        let mut stmt = c.prepare(
            "SELECT n.name, n.label, n.kind, f.path, n.line
             FROM nodes n JOIN files f ON f.id=n.file",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, u32>(4)?,
            ))
        })?;
        for r in rows {
            let (name, label, kind, file, line) = r?;
            if name == "<module>" {
                continue;
            }
            let key = (name.to_lowercase(), lang_family(&file));
            let test = is_test_path(&file);
            let migration = is_migration_path(&file);
            let mod_name = module_key(&file);
            if !test && !migration {
                sym_modules
                    .entry(key.clone())
                    .or_default()
                    .insert(mod_name.clone());
                sym_preferred_module
                    .entry(key.clone())
                    .and_modify(|(prev_test, prev_mod)| {
                        if *prev_test {
                            *prev_test = false;
                            *prev_mod = mod_name.clone();
                        }
                    })
                    .or_insert((false, mod_name));
            } else {
                sym_modules
                    .entry(key.clone())
                    .or_default()
                    .insert(mod_name.clone());
                sym_preferred_module
                    .entry(key.clone())
                    .or_insert((true, mod_name));
            }

            if test || migration || ambiguous.contains(&key.0) {
                continue;
            }
            let incoming = incoming_map.get(&key).copied().unwrap_or(0);
            let outgoing = outgoing_map.get(&key).copied().unwrap_or(0);
            if outgoing == 0 && !external.contains(&key) {
                continue;
            }
            let prio = kind_priority(&kind);
            let hub = TreeHub {
                name,
                label,
                kind,
                file,
                line,
                incoming,
                outgoing,
            };
            match best_hub.get(&key) {
                Some((prev_prio, prev_test, _))
                    if (*prev_test == test && *prev_prio > prio) || (!*prev_test && test) => {}
                _ => {
                    best_hub.insert(key, (prio, test, hub));
                }
            }
        }
    }

    let mut hubs: Vec<TreeHub> = best_hub.into_values().map(|(_, _, h)| h).collect();
    hubs.sort_by(|a, b| {
        (b.incoming + b.outgoing)
            .cmp(&(a.incoming + a.outgoing))
            .then_with(|| b.incoming.cmp(&a.incoming))
            .then_with(|| a.name.cmp(&b.name))
    });
    hubs.truncate(12);

    // Cross-module call aggregation (same language family only, skip generic/ambiguous symbols)
    let mut edge_counts: HashMap<(String, String), usize> = HashMap::new();
    {
        let mut stmt = c.prepare(
            "SELECT f.path, lower(c.dst), count(*)
             FROM calls c JOIN files f ON f.id=c.file
             GROUP BY f.path, lower(c.dst)",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, usize>(2)?,
            ))
        })?;
        for r in rows {
            let (src_path, dst_name, cnt) = r?;
            if ambiguous.contains(&dst_name) {
                continue;
            }
            let dst_key = (dst_name, lang_family(&src_path));
            if let Some(mods) = sym_modules.get(&dst_key) {
                if mods.len() > 2 {
                    continue;
                }
            } else {
                continue;
            }
            let Some((_, dst_mod)) = sym_preferred_module.get(&dst_key) else {
                continue;
            };
            let src_mod = module_key(&src_path);
            if src_mod != *dst_mod {
                *edge_counts.entry((src_mod, dst_mod.clone())).or_insert(0) += cnt;
            }
        }
    }
    let mut module_edges: Vec<ModuleEdge> = edge_counts
        .into_iter()
        .map(|((from, to), count)| ModuleEdge { from, to, count })
        .collect();
    module_edges.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.from.cmp(&b.from))
            .then_with(|| a.to.cmp(&b.to))
    });
    module_edges.truncate(20);

    Ok(ProjectTree {
        total_files,
        total_symbols,
        total_calls,
        hubs,
        module_edges,
        files,
    })
}

pub fn compact_map(id: &str, max_chars: usize) -> Option<String> {
    let t = tree(id).ok()?;
    if t.total_files == 0 {
        return None;
    }
    let mut mod_counts: HashMap<String, usize> = HashMap::new();
    for f in &t.files {
        *mod_counts.entry(module_key(&f.path)).or_insert(0) += 1;
    }
    let mut mods: Vec<(String, usize)> = mod_counts.into_iter().collect();
    mods.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut lines = vec![format!(
        "## Code Map ({} files, {} symbols, {} calls)",
        t.total_files, t.total_symbols, t.total_calls
    )];
    if !mods.is_empty() {
        let list: Vec<String> = mods
            .iter()
            .take(6)
            .map(|(m, cnt)| format!("{m} ({cnt})"))
            .collect();
        lines.push(format!("- Modules: {}", list.join(", ")));
    }
    if !t.module_edges.is_empty() {
        let edges: Vec<String> = t
            .module_edges
            .iter()
            .take(5)
            .map(|e| format!("{}->{} ({})", e.from, e.to, e.count))
            .collect();
        lines.push(format!("- Links: {}", edges.join(", ")));
    }
    if !t.hubs.is_empty() {
        let hubs: Vec<String> = t
            .hubs
            .iter()
            .take(6)
            .map(|h| format!("{} ({}:{})", h.name, h.file, h.line))
            .collect();
        lines.push(format!("- Hubs: {}", hubs.join(", ")));
    }

    let mut out = String::new();
    for line in lines {
        if out.chars().count() + line.chars().count() + 1 > max_chars {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line);
    }
    (!out.is_empty()).then_some(out)
}

pub fn prompt_hints(
    id: &str,
    refs: &[(String, String)],
    max_chars: usize,
) -> Option<(String, Vec<String>)> {
    if refs.is_empty() {
        return None;
    }
    let c = read(&storage::path(id)).ok()?;
    let tx = c.unchecked_transaction().ok()?;
    let mut lines = Vec::new();
    let mut matched_files = Vec::new();
    let mut seen = HashSet::new();

    let ambiguous = ambiguous_names(&tx).ok()?;
    for (kind, key) in refs {
        if lines.len() >= 3 {
            break;
        }
        if kind != "file" && ambiguous.contains(&key.to_ascii_lowercase()) {
            continue;
        }
        if !seen.insert(format!("{kind}:{}", key.to_lowercase())) {
            continue;
        }
        if kind == "file" {
            let norm = key.replace('\\', "/");
            let found: Option<(i64, String)> = tx
                .query_row(
                    "SELECT id, path FROM files
                     WHERE lower(path) = lower(?1) OR lower(path) LIKE ('%/' || lower(?1))
                     ORDER BY length(path) ASC LIMIT 1",
                    [&norm],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .ok();
            if let Some((fid, path)) = found {
                let mut stmt = match tx.prepare(
                    "SELECT name FROM nodes WHERE file=?1 ORDER BY kind IN ('function','method','class','struct') DESC, line ASC LIMIT 6",
                ) {
                    Ok(s) => s,
                    Err(_) => continue,
                };
                let syms: Vec<String> = stmt
                    .query_map([fid], |r| r.get(0))
                    .ok()
                    .map(|rs| rs.flatten().collect())
                    .unwrap_or_default();
                if !matched_files.contains(&path) {
                    matched_files.push(path.clone());
                }
                let count: usize = tx
                    .query_row("SELECT count(*) FROM nodes WHERE file=?1", [fid], |r| r.get(0))
                    .unwrap_or(syms.len());
                lines.push(format!(
                    "- file {path} ({count} symbols: {})",
                    syms.join(", ")
                ));
            }
        } else {
            let def: Option<(String, String, String, String, u32)> = tx
                .query_row(
                    "SELECT n.name, n.label, n.kind, f.path, n.line
                     FROM nodes n JOIN files f ON f.id=n.file
                     WHERE lower(n.name) = lower(?1)
                     ORDER BY n.kind IN ('function','method','class','struct','interface','object','const') DESC, n.line ASC
                     LIMIT 1",
                    [key],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .ok();
            if let Some((name, label, sym_kind, path, line)) = def {
                let inc: usize = tx
                    .query_row("SELECT count(*) FROM calls WHERE dst=?1", [&name], |r| r.get(0))
                    .unwrap_or(0);
                let out_cnt: usize = tx
                    .query_row("SELECT count(*) FROM calls WHERE src=?1", [&name], |r| r.get(0))
                    .unwrap_or(0);
                let callers: Vec<String> = tx
                    .prepare("SELECT c.label, f.path, c.line FROM calls c JOIN files f ON f.id=c.file WHERE c.dst=?1 ORDER BY f.path, c.line LIMIT 2")
                    .ok()
                    .and_then(|mut s| {
                        s.query_map([&name], |r| {
                            Ok(format!(
                                "{}:{}:{}",
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, u32>(2)?
                            ))
                        })
                        .ok()
                        .map(|rs| rs.flatten().collect())
                    })
                    .unwrap_or_default();
                if !matched_files.contains(&path) {
                    matched_files.push(path.clone());
                }
                let mut entry = format!("- {sym_kind} {label} {path}:{line} (in {inc}, out {out_cnt})");
                if !callers.is_empty() {
                    entry.push_str(&format!(" <- {}", callers.join(", ")));
                }
                lines.push(entry);
            }
        }
    }

    if lines.is_empty() {
        return None;
    }
    let mut text = String::from("## Code Hints");
    for line in lines {
        if text.chars().count() + line.chars().count() + 1 > max_chars {
            break;
        }
        text.push('\n');
        text.push_str(&line);
    }
    Some((text, matched_files))
}

pub fn file_symbols(id: &str, file_path: &str) -> Result<Vec<TreeSymbol>> {
    let c = read(&storage::path(id))?;
    let tx = c.unchecked_transaction()?;
    build_file_symbols(&tx, file_path)
}

pub(super) fn build_file_symbols(c: &Connection, file_path: &str) -> Result<Vec<TreeSymbol>> {
    use rusqlite::OptionalExtension;
    let file_id: Option<i64> = c
        .query_row("SELECT id FROM files WHERE path=?1", [file_path], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(file_id) = file_id else {
        return Ok(Vec::new());
    };
    let mut stmt = c.prepare(
        "SELECT name, label, kind, line FROM nodes WHERE file=?1 ORDER BY line ASC, name ASC",
    )?;
    let rows: Vec<(String, String, String, u32)> = stmt
        .query_map([file_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut incoming_map: HashMap<String, usize> = HashMap::new();
    {
        let mut inc_stmt = c.prepare_cached(
            "SELECT calls.dst, count(*) FROM calls
             WHERE calls.dst IN (SELECT name FROM nodes WHERE file=?1)
             GROUP BY calls.dst",
        )?;
        for r in inc_stmt.query_map([file_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?)))? {
            let (name, cnt) = r?;
            incoming_map.insert(name, cnt);
        }
    }
    let mut outgoing_map: HashMap<String, usize> = HashMap::new();
    {
        let mut out_stmt = c.prepare_cached(
            "SELECT calls.src, count(*) FROM calls
             WHERE calls.src IN (SELECT name FROM nodes WHERE file=?1)
             GROUP BY calls.src",
        )?;
        for r in out_stmt.query_map([file_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?)))? {
            let (name, cnt) = r?;
            outgoing_map.insert(name, cnt);
        }
    }
    let out = rows
        .into_iter()
        .map(|(name, label, kind, line)| {
            let incoming = *incoming_map.get(&name).unwrap_or(&0);
            let outgoing = *outgoing_map.get(&name).unwrap_or(&0);
            TreeSymbol {
                name,
                label,
                kind,
                line,
                incoming,
                outgoing,
            }
        })
        .collect();
    Ok(out)
}

pub fn impact(id: &str, q: &str, tests: bool, limit: usize) -> Result<Vec<String>> {
    let c = read(&storage::path(id))?;
    impact_db(&c, q, tests, limit)
}

pub(super) fn impact_db(c: &Connection, q: &str, tests: bool, limit: usize) -> Result<Vec<String>> {
    let config = crate::db::load_config();
    unique_impact_with_aliases(c, q, tests, limit, &mut HashSet::new(), &config.aliases)
}

pub(super) fn unique_impact_with_aliases(
    c: &Connection,
    q: &str,
    tests: bool,
    limit: usize,
    reported: &mut HashSet<(String, String)>,
    aliases: &HashMap<String, String>,
) -> Result<Vec<String>> {
    let mut seen = HashSet::new();
    let mut queue = VecDeque::from([(parse_query_with_aliases(q, aliases)?.0, 0)]);
    let mut lines = Vec::new();
    while let Some((name, depth)) = queue.pop_front() {
        if depth >= 3 || !seen.insert(name.to_lowercase()) {
            continue;
        }
        if seen.len() > 200 {
            break;
        }
        let callers = items(
            c,
            "SELECT src,label,'caller',path,line FROM calls JOIN files ON files.id=calls.file
           WHERE dst=?1 ORDER BY path,line LIMIT ?2 OFFSET ?3",
            &name,
            500,
            0,
        )?;
        for row in callers {
            if !tests
                || (is_test_path(&row.file)
                    && reported.insert((row.file.clone(), row.label.clone())))
            {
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
