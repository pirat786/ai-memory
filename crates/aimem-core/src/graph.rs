mod brief;
mod engine;
mod parser;
mod query;
mod storage;
pub use brief::{
    brief, diff_impact, format_brief, format_diff_impact, Brief, BriefMemory, DiffImpact,
};
use crate::db::{data_dir, DbError, Result};
pub use query::{
    compact_map, diagram, file_symbols, impact, lookup, prompt_hints, tree, view, Diagram,
    ModuleEdge, ProjectTree, TreeFile, TreeHub, TreeSymbol, View,
};
use rusqlite::{params, Connection, OpenFlags};
use serde::Serialize;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};
pub use storage::{clear, set_limit, storage, Storage};

fn fail(msg: impl Into<String>) -> DbError {
    DbError::InvalidInput(msg.into())
}

#[derive(Serialize, Debug)]
pub struct Stats {
    pub project: String,
    pub root: String,
    pub updated: String,
    pub bytes: u64,
    pub files: u64,
    pub symbols: u64,
    pub calls: u64,
    pub skipped: u64,
}
#[derive(Serialize, Debug)]
pub struct Report {
    pub stats: Stats,
    pub parsed: usize,
    pub removed: usize,
    pub evicted: Vec<String>,
}

fn schema(c: &Connection) -> Result<()> {
    c.execute_batch("PRAGMA foreign_keys=ON;
        CREATE TABLE IF NOT EXISTS meta(project TEXT,root TEXT,updated TEXT,skipped INTEGER);
        CREATE TABLE IF NOT EXISTS meta_kv(key TEXT PRIMARY KEY,value TEXT);
        CREATE TABLE IF NOT EXISTS tree_cache(updated TEXT,json TEXT);
        CREATE TABLE IF NOT EXISTS files(id INTEGER PRIMARY KEY,path TEXT UNIQUE,stamp TEXT);
        CREATE TABLE IF NOT EXISTS nodes(file INTEGER REFERENCES files(id) ON DELETE CASCADE,name TEXT COLLATE NOCASE,label TEXT,kind TEXT,line INTEGER);
        CREATE TABLE IF NOT EXISTS calls(file INTEGER REFERENCES files(id) ON DELETE CASCADE,src TEXT COLLATE NOCASE,label TEXT,dst TEXT COLLATE NOCASE,line INTEGER);
        CREATE INDEX IF NOT EXISTS node_name ON nodes(name);
        CREATE INDEX IF NOT EXISTS node_file ON nodes(file);
        CREATE INDEX IF NOT EXISTS call_src ON calls(src);
        CREATE INDEX IF NOT EXISTS call_dst ON calls(dst);
        CREATE INDEX IF NOT EXISTS call_file ON calls(file);")?;
    Ok(())
}

fn read(path: &Path) -> Result<Connection> {
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?)
}
fn stats(path: &Path) -> Result<Stats> {
    let c = read(path)?;
    let bytes = fs::metadata(path)?.len();
    Ok(c.query_row(
        "SELECT project,root,updated,skipped,(SELECT count(*) FROM files),
        (SELECT count(*) FROM nodes),(SELECT count(*) FROM calls) FROM meta",
        [],
        |r| {
            Ok(Stats {
                project: r.get(0)?,
                root: r.get(1)?,
                updated: r.get(2)?,
                skipped: r.get(3)?,
                files: r.get(4)?,
                symbols: r.get(5)?,
                calls: r.get(6)?,
                bytes,
            })
        },
    )?)
}

pub fn status(id: &str) -> Result<Option<Stats>> {
    let path = storage::path(id);
    if !path.is_file() {
        return Ok(None);
    }
    stats(&path).map(Some)
}

pub fn resolve_refs(
    project_id: &str,
    refs: &[(String, String)],
) -> Result<Option<Vec<(String, String, Option<(String, u32)>)>>> {
    let path = storage::path(project_id);
    if !path.is_file() {
        return Ok(None);
    }
    let c = read(&path)?;
    let mut out = Vec::with_capacity(refs.len());
    let mut stmt_file = c.prepare_cached(
        "SELECT path FROM files
         WHERE lower(replace(path, '\\', '/')) = lower(?1)
            OR lower(replace(path, '\\', '/')) LIKE ('%/' || lower(?1))
         ORDER BY length(path) ASC LIMIT 1",
    )?;
    let mut stmt_sym = c.prepare_cached(
        "SELECT files.path, nodes.line FROM nodes
         JOIN files ON files.id = nodes.file
         WHERE lower(nodes.name) = lower(?1) OR lower(nodes.label) = lower(?1)
         ORDER BY lower(nodes.name) = lower(?1) DESC,
                  nodes.kind IN ('function','method','class','struct','interface','trait','enum') DESC,
                  nodes.line ASC
         LIMIT 1",
    )?;
    for (kind, key) in refs {
        let resolved = if kind == "file" {
            let norm = key.replace('\\', "/");
            let mut rows = stmt_file.query([&norm])?;
            rows.next()?.map(|r| (r.get::<_, String>(0).unwrap_or_default(), 1u32))
        } else {
            let mut rows = stmt_sym.query([key])?;
            rows.next()?
                .map(|r| (r.get::<_, String>(0).unwrap_or_default(), r.get::<_, u32>(1).unwrap_or(1)))
        };
        out.push((kind.clone(), key.clone(), resolved));
    }
    Ok(Some(out))
}

fn insert(c: &Connection, p: engine::Parsed, stamp: &str) -> Result<()> {
    c.execute("DELETE FROM files WHERE path=?1", [&p.file])?;
    c.execute(
        "INSERT INTO files(path,stamp) VALUES(?,?)",
        params![p.file, stamp],
    )?;
    let id = c.last_insert_rowid();
    let mut node = c.prepare_cached("INSERT INTO nodes VALUES(?,?,?,?,?)")?;
    for (name, label, kind, line) in p.nodes {
        node.execute(params![id, name, label, kind, line])?;
    }
    let mut edge = c.prepare_cached("INSERT INTO calls VALUES(?,?,?,?,?)")?;
    for (src, label, dst, line) in p.edges {
        edge.execute(params![id, src, label, dst, line])?;
    }
    Ok(())
}

fn is_safe_project_root(root: &Path) -> bool {
    if !root.is_dir() {
        return false;
    }
    // Reject drive/filesystem root (e.g. C:\ or /)
    if root.parent().is_none() {
        return false;
    }
    // Reject user home directory itself
    let home = crate::rules::home_dir();
    if let Ok(canon_home) = home.canonicalize() {
        if root == canon_home {
            return false;
        }
    }
    true
}

pub fn validate(root: &Path, id: &str) -> Result<PathBuf> {
    #[cfg(windows)]
    if !matches!(root.components().next(),Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return Err(fail("Choose a local drive"));
    }
    if !root.is_absolute()
        || root
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        || root.to_string_lossy().starts_with("//")
        || (root.to_string_lossy().starts_with(r"\\")
            && !root.to_string_lossy().starts_with(r"\\?\"))
    {
        return Err(fail("Choose an absolute local project folder"));
    }
    let root = root.canonicalize()?;
    if !is_safe_project_root(&root) || crate::project::detect_project(Some(&root)).id != id {
        return Err(fail("Project ID does not match the selected project"));
    }
    Ok(root)
}

fn stamp(root: &Path, rel: &str) -> Option<(String, u64)> {
    let path = root.join(rel).canonicalize().ok()?;
    if !path.starts_with(root) {
        return None;
    }
    let m = path.metadata().ok()?;
    if !m.is_file() || m.len() > 1024 * 1024 {
        return None;
    }
    let ns = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((format!("{}-{ns}", m.len()), m.len()))
}

fn refresh(c: &mut Connection, root: &Path, id: &str, force: bool) -> Result<(usize, usize)> {
    let paths = engine::sources(root)?;
    let mut old = c
        .prepare("SELECT path,stamp FROM files")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    let mut changes = Vec::new();
    let mut skipped = 0;
    for file in paths {
        let Some((tag, size)) = stamp(root, &file) else {
            skipped += 1;
            continue;
        };
        if old.remove(&file).as_ref() != Some(&tag) || force {
            changes.push((file, tag, size));
        }
    }
    let tx = c.transaction()?;
    for deleted in old.keys() {
        tx.execute("DELETE FROM files WHERE path=?", [deleted])?;
    }
    let mut parsed = 0;
    let mut start = 0;
    while start < changes.len() {
        let mut size = 0;
        let mut batch = Vec::new();
        let mut tags = HashMap::new();
        for (file, tag, len) in changes[start..].iter().take(200) {
            if size + len > 8 * 1024 * 1024 {
                break;
            }
            size += len;
            batch.push(file.clone());
            tags.insert(file.clone(), tag);
        }
        let rows = engine::parse(root, &batch)?;
        for p in rows {
            let tag = tags
                .remove(&p.file)
                .ok_or_else(|| fail("Unexpected parser path"))?;
            insert(&tx, p, tag)?;
            parsed += 1;
        }
        for file in tags.keys() {
            tx.execute("DELETE FROM files WHERE path=?", [file])?;
        }
        skipped += tags.len();
        start += batch.len();
    }
    if !changes.is_empty() && parsed == 0 {
        return Err(fail(
            "No changed files could be parsed. Previous index retained.",
        ));
    }
    let updated = chrono::Utc::now().to_rfc3339();
    tx.execute("DELETE FROM meta", [])?;
    tx.execute(
        "INSERT INTO meta VALUES(?,?,?,?)",
        params![
            id,
            root.to_string_lossy(),
            &updated,
            skipped
        ],
    )?;
    save_head_kv(&tx, root);
    update_tree_cache(&tx, &updated);
    tx.commit()?;
    Ok((parsed, old.len()))
}

fn update_tree_cache(c: &Connection, updated: &str) {
    let _ = c.execute_batch("CREATE TABLE IF NOT EXISTS tree_cache(updated TEXT,json TEXT);");
    if let Ok(tree) = query::build_tree(c) {
        if let Ok(json) = serde_json::to_string(&tree) {
            let _ = c.execute("DELETE FROM tree_cache", []);
            let _ = c.execute("INSERT INTO tree_cache VALUES(?1,?2)", params![updated, json]);
        }
    }
}

fn save_head_kv(c: &Connection, root: &Path) {
    let _ = c.execute_batch("CREATE TABLE IF NOT EXISTS meta_kv(key TEXT PRIMARY KEY,value TEXT);");
    if let Some(rev) = crate::project::git_head_rev(root) {
        let _ = c.execute(
            "INSERT OR REPLACE INTO meta_kv(key,value) VALUES('head',?1)",
            [rev],
        );
    }
}

fn spawn_background_index(root: &Path) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let name = exe
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !name.starts_with("aimem") {
        return;
    }
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["code", "index"])
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let _ = cmd.spawn();
}

pub fn ensure_indexed(root: &Path, id: &str) -> Result<bool> {
    if id == "global" || !root.is_dir() {
        return Err(fail("Run inside a local project folder."));
    }
    let canon = root.canonicalize()?;
    if !is_safe_project_root(&canon) {
        return Err(fail("Refusing to index filesystem root or home directory."));
    }
    if let Some(st) = status(id)? {
        if Some(canon.as_path()) == Some(Path::new(&st.root)) {
            let _ = ensure_fresh(&canon, id);
            return Ok(false);
        }
    }
    index(&canon, id, false)?;
    Ok(true)
}

pub fn ensure_fresh(root: &Path, id: &str) -> bool {
    let path = storage::path(id);
    if !path.is_file() {
        return false;
    }
    let Ok(canon_root) = root.canonicalize() else {
        return false;
    };
    let Ok(info) = stats(&path) else {
        return false;
    };
    if Path::new(&info.root) != canon_root {
        return false;
    }
    if !canon_root.join(".git").exists() {
        return false;
    }
    let changed: Vec<String> = crate::project::git_changed_files(&canon_root, false)
        .into_iter()
        .filter(|p| engine::eligible(p))
        .collect();
    if changed.len() > 50 {
        spawn_background_index(&canon_root);
        return false;
    }
    if changed.is_empty() {
        if let Some(cur_head) = crate::project::git_head_rev(&canon_root) {
            if let Ok(ro) = read(&path) {
                let stored_head: Option<String> = ro
                    .query_row("SELECT value FROM meta_kv WHERE key='head'", [], |r| {
                        r.get(0)
                    })
                    .ok();
                if let Some(prev) = stored_head {
                    if prev != cur_head {
                        spawn_background_index(&canon_root);
                    }
                }
            }
        }
        return false;
    }
    let Ok(ro) = read(&path) else {
        return false;
    };
    let mut to_parse = Vec::new();
    let mut to_delete = Vec::new();
    let mut stored_stmt = match ro.prepare("SELECT stamp FROM files WHERE path=?1") {
        Ok(s) => s,
        Err(_) => return false,
    };
    for rel in &changed {
        let existing: Option<String> = stored_stmt.query_row([rel], |r| r.get(0)).ok();
        match stamp(&canon_root, rel) {
            Some((tag, _)) => {
                if existing.as_ref() != Some(&tag) {
                    to_parse.push((rel.clone(), tag));
                }
            }
            None => {
                if existing.is_some() {
                    to_delete.push(rel.clone());
                }
            }
        }
    }
    drop(stored_stmt);
    drop(ro);
    if to_parse.is_empty() && to_delete.is_empty() {
        return false;
    }
    let Ok(_lock) = storage::lock() else {
        return false;
    };
    let Ok(mut c) = Connection::open(&path) else {
        return false;
    };
    let Ok(tx) = c.transaction() else {
        return false;
    };
    for rel in &to_delete {
        let _ = tx.execute("DELETE FROM files WHERE path=?1", [rel]);
    }
    if !to_parse.is_empty() {
        let batch: Vec<String> = to_parse.iter().map(|(f, _)| f.clone()).collect();
        let mut tags: HashMap<String, String> = to_parse.into_iter().collect();
        if let Ok(rows) = engine::parse(&canon_root, &batch) {
            for p in rows {
                if let Some(tag) = tags.remove(&p.file) {
                    let _ = insert(&tx, p, &tag);
                }
            }
        }
        for leftover in tags.keys() {
            let _ = tx.execute("DELETE FROM files WHERE path=?1", [leftover]);
        }
    }
    let updated = chrono::Utc::now().to_rfc3339();
    let _ = tx.execute("UPDATE meta SET updated=?1", [&updated]);
    save_head_kv(&tx, &canon_root);
    update_tree_cache(&tx, &updated);
    tx.commit().is_ok()
}

pub fn index(root: &Path, id: &str, force: bool) -> Result<Report> {
    let root = validate(root, id)?;
    let _lock = storage::lock()?;
    let path = storage::path(id);
    let exists = path.exists();
    let different = exists && Path::new(&stats(&path)?.root) != root;
    let limit = storage::budget();
    let build = (|| {
        let mut c = Connection::open(&path)?;
        c.pragma_update(None, "auto_vacuum", "FULL")?;
        c.execute_batch(&format!("PRAGMA max_page_count={};", limit / 4096))?;
        schema(&c)?;
        refresh(&mut c, &root, id, force || different)
    })();
    if build.is_err() && !exists {
        let _ = fs::remove_file(&path);
    }
    let (parsed, removed) = build?;
    let stats = stats(&path)?;
    let evicted = storage::trim(limit, Some(&path))?;
    Ok(Report {
        stats,
        parsed,
        removed,
        evicted,
    })
}

#[cfg(test)]
mod tests;
