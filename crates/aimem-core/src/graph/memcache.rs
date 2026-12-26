//! Optional in-memory graph and vector cache enabled by the long-lived daemon.
//! Stays disabled for short-lived CLI calls to avoid overhead.

use super::query;
use rusqlite::Connection;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock, RwLock,
    },
};

const MAX_PROJECTS: usize = 16;

static ENABLED: AtomicBool = AtomicBool::new(false);

pub(super) struct CachedNode {
    pub file_id: i64,
    pub file_idx: usize,
    pub node_rowid: i64,
    pub name: String,
    pub lower_name: String,
    pub line: u32,
    pub is_test: bool,
}

pub(super) struct ProjectMemCache {
    pub updated: String,
    pub vec_model: String,
    pub file_count: usize,
    pub has_fts_body: bool,
    pub ambiguous: HashSet<String>,
    pub files: Vec<String>,
    pub nodes: Vec<CachedNode>,
    pub vocab: HashMap<String, usize>,
    pub file_vecs: Vec<(i64, Vec<u8>)>,
    pub node_vecs: Vec<(i64, Vec<u8>)>,
    tree: Mutex<Option<query::ProjectTree>>,
}

fn store() -> &'static RwLock<HashMap<String, Arc<ProjectMemCache>>> {
    static CACHE: OnceLock<RwLock<HashMap<String, Arc<ProjectMemCache>>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

pub fn enable_memory_cache(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
    if !enabled {
        if let Ok(mut map) = store().write() {
            map.clear();
        }
    }
}

pub(super) fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub(super) fn invalidate(id: &str) {
    if let Ok(mut map) = store().write() {
        map.remove(id);
    }
}

pub fn memory_cache_stats() -> (usize, usize) {
    let Ok(map) = store().read() else {
        return (0, 0);
    };
    let vecs: usize = map
        .values()
        .map(|entry| entry.file_vecs.len() + entry.node_vecs.len())
        .sum();
    (map.len(), vecs)
}

pub(super) fn get_or_load(id: &str, c: &Connection) -> Option<Arc<ProjectMemCache>> {
    if !is_enabled() {
        return None;
    }
    let updated: String = c
        .query_row("SELECT updated FROM meta LIMIT 1", [], |r| r.get(0))
        .ok()?;
    if let Ok(map) = store().read() {
        if let Some(entry) = map.get(id) {
            if entry.updated == updated {
                return Some(Arc::clone(entry));
            }
        }
    }
    let file_count = c
        .query_row("SELECT count(*) FROM files", [], |r| r.get::<_, usize>(0))
        .unwrap_or(0);
    let ambiguous = query::ambiguous_names(c).unwrap_or_default();
    let vec_model: String = c
        .query_row("SELECT value FROM meta_kv WHERE key='vec_model'", [], |r| {
            r.get(0)
        })
        .unwrap_or_default();
    let load_vec_table = |sql: &str| -> Vec<(i64, Vec<u8>)> {
        let mut out = Vec::new();
        if let Ok(mut stmt) = c.prepare(sql) {
            if let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))
            {
                for row in rows.flatten() {
                    out.push(row);
                }
            }
        }
        out
    };
    let file_vecs = load_vec_table("SELECT file, vec FROM file_vecs");
    let node_vecs = load_vec_table("SELECT node_rowid, vec FROM node_vecs");
    let has_fts_body = c
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='files_fts'",
            [],
            |r| r.get::<_, String>(0),
        )
        .is_ok_and(|sql| sql.contains("body"));
    let mut files: Vec<String> = Vec::new();
    let mut file_is_test: Vec<bool> = Vec::new();
    let mut file_index: HashMap<i64, usize> = HashMap::new();
    let mut nodes: Vec<CachedNode> = Vec::new();
    if let Ok(mut stmt) = c.prepare(
        "SELECT f.id, f.path, n.rowid, n.name, n.line
         FROM nodes n JOIN files f ON n.file = f.id
         ORDER BY f.path, n.line DESC, n.name",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, u32>(4)?,
            ))
        }) {
            for row in rows.flatten() {
                let (file_id, path, node_rowid, name, line) = row;
                let file_idx = match file_index.get(&file_id) {
                    Some(&idx) => idx,
                    None => {
                        let idx = files.len();
                        let is_test = query::is_test_path(&path);
                        files.push(path);
                        file_is_test.push(is_test);
                        file_index.insert(file_id, idx);
                        idx
                    }
                };
                let is_test = file_is_test[file_idx];
                let lower_name = name.to_lowercase();
                nodes.push(CachedNode {
                    file_id,
                    file_idx,
                    node_rowid,
                    name,
                    lower_name,
                    line,
                    is_test,
                });
            }
        }
    }
    let mut vocab = HashMap::new();
    if let Ok(mut stmt) = c.prepare("SELECT term, df FROM vocab") {
        if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?)))
        {
            for row in rows.flatten() {
                vocab.insert(row.0, row.1);
            }
        }
    }
    let entry = Arc::new(ProjectMemCache {
        updated,
        vec_model,
        file_count,
        has_fts_body,
        ambiguous,
        files,
        nodes,
        vocab,
        file_vecs,
        node_vecs,
        tree: Mutex::new(None),
    });
    if let Ok(mut map) = store().write() {
        if map.len() >= MAX_PROJECTS && !map.contains_key(id) {
            if let Some(evict) = map.keys().next().cloned() {
                map.remove(&evict);
            }
        }
        map.insert(id.to_string(), Arc::clone(&entry));
    }
    Some(entry)
}

pub(super) fn get_tree(id: &str, updated: &str) -> Option<query::ProjectTree> {
    if !is_enabled() {
        return None;
    }
    let map = store().read().ok()?;
    let entry = map.get(id)?;
    if entry.updated == updated {
        entry.tree.lock().ok()?.clone()
    } else {
        None
    }
}

pub(super) fn put_tree(id: &str, updated: &str, tree: query::ProjectTree) {
    if !is_enabled() {
        return;
    }
    if let Ok(map) = store().read() {
        if let Some(existing) = map.get(id) {
            if existing.updated == updated {
                if let Ok(mut slot) = existing.tree.lock() {
                    *slot = Some(tree);
                }
            }
        }
    }
}
