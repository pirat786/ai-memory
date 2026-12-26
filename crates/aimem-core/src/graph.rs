mod arch;
mod brief;
mod docs;
mod inspect;
mod memcache;
mod pack;
mod relevance;
mod review;
pub use arch::{
    architecture, dependencies, explain_file, format_architecture, format_dependencies,
    format_explain, format_impact, format_trace, impact_analysis, trace, ApiLink,
    ArchitectureReport, ConfigLink, DependenciesReport, FileExplain, ImpactReport, ModuleSummary,
    ResolvedRef, TraceEdge, TraceReport,
};
pub use inspect::read_guarded_source;

pub fn source_symbols(path: &str, source: &str) -> Vec<inspect::OutlineSymbol> {
    inspect::outline_from_source(
        &mut Default::default(), path, source, &Default::default(), &Default::default(), 1,
    )
}

pub use inspect::{
    batch_search, format_batch_search, format_outline, format_slices, outline, parse_slice_spec,
    read_slices, BatchSearchReport, CodeSearchMatch, CodeSearchQuery, CodeSearchResult,
    FileOutline, FileSlice, OutlineSymbol, SearchMode, SliceChunk, SliceSpec,
};
pub use memcache::{enable_memory_cache, memory_cache_stats};
pub use pack::{format_pack, pack, PackCapsule, PackSection};
pub use relevance::{related_definitions, related_code, RelatedCode};
pub use review::{
    check_diff, duplicates_filtered, format_diff_check, review, verify, DiffCheckReport,
    DuplicateOptions, DuplicateTier, Verification,
};
mod engine;
mod parser;
mod query;
mod storage;
use crate::db::{data_dir, DbError, Result};
pub use brief::{
    brief, diff_from, diff_impact, format_brief, format_diff_impact, Brief, BriefMemory, DiffImpact,
};
pub use query::{
    compact_map, diagram, file_symbols, impact, is_test_path, lookup, module_key, prompt_hints,
    tree, view, Diagram, ModuleEdge, ProjectTree, TreeFile, TreeHub, TreeSymbol, View,
};
pub fn graph_db_path(id: &str) -> PathBuf {
    storage::path(id)
}
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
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
        CREATE TABLE IF NOT EXISTS nodes(file INTEGER REFERENCES files(id) ON DELETE CASCADE,name TEXT COLLATE NOCASE,label TEXT,kind TEXT,line INTEGER,end_line INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE IF NOT EXISTS calls(file INTEGER REFERENCES files(id) ON DELETE CASCADE,src TEXT COLLATE NOCASE,label TEXT,dst TEXT COLLATE NOCASE,line INTEGER,arg_count INTEGER);
        CREATE INDEX IF NOT EXISTS node_name ON nodes(name);
        CREATE INDEX IF NOT EXISTS node_file ON nodes(file);
        CREATE INDEX IF NOT EXISTS call_src ON calls(src);
        CREATE INDEX IF NOT EXISTS call_dst ON calls(dst);
        CREATE INDEX IF NOT EXISTS call_file ON calls(file);
        CREATE TABLE IF NOT EXISTS file_docs(file INTEGER PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE, docs TEXT NOT NULL DEFAULT '');
        CREATE TABLE IF NOT EXISTS file_vecs(file INTEGER PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE, vec BLOB NOT NULL);
        CREATE TABLE IF NOT EXISTS node_vecs(node_rowid INTEGER PRIMARY KEY, file INTEGER REFERENCES files(id) ON DELETE CASCADE, vec BLOB NOT NULL);
        CREATE TABLE IF NOT EXISTS vocab(term TEXT PRIMARY KEY, df INTEGER NOT NULL);
        CREATE VIRTUAL TABLE IF NOT EXISTS files_fts USING fts5(file_id UNINDEXED, path, symbols, docs, body, tokenize='unicode61');
        CREATE TABLE IF NOT EXISTS imports(file INTEGER REFERENCES files(id) ON DELETE CASCADE, target TEXT NOT NULL, symbol TEXT NOT NULL DEFAULT '', line INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS import_file ON imports(file);
        CREATE INDEX IF NOT EXISTS import_target ON imports(target);
        CREATE TABLE IF NOT EXISTS endpoints(file INTEGER REFERENCES files(id) ON DELETE CASCADE, symbol TEXT NOT NULL DEFAULT '', method TEXT NOT NULL, route TEXT NOT NULL, line INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS endpoint_route ON endpoints(route);
        CREATE TABLE IF NOT EXISTS api_calls(file INTEGER REFERENCES files(id) ON DELETE CASCADE, symbol TEXT NOT NULL DEFAULT '', method TEXT NOT NULL, route TEXT NOT NULL, line INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS apicall_route ON api_calls(route);
        CREATE TABLE IF NOT EXISTS config_refs(file INTEGER REFERENCES files(id) ON DELETE CASCADE, key TEXT NOT NULL, line INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS config_key ON config_refs(key);
        CREATE TABLE IF NOT EXISTS fn_bodies(file INTEGER REFERENCES files(id) ON DELETE CASCADE, name TEXT NOT NULL, line INTEGER NOT NULL, end_line INTEGER NOT NULL, exact_hash BLOB NOT NULL, norm_hash BLOB NOT NULL, token_count INTEGER NOT NULL, shingles BLOB NOT NULL);
        CREATE INDEX IF NOT EXISTS fn_body_file ON fn_bodies(file);
        CREATE INDEX IF NOT EXISTS fn_body_exact ON fn_bodies(exact_hash);
        CREATE INDEX IF NOT EXISTS fn_body_norm ON fn_bodies(norm_hash);
        CREATE TABLE IF NOT EXISTS node_contracts(file INTEGER REFERENCES files(id) ON DELETE CASCADE, label TEXT NOT NULL, name TEXT COLLATE NOCASE NOT NULL, kind TEXT NOT NULL, line INTEGER NOT NULL, end_line INTEGER NOT NULL, signature TEXT NOT NULL DEFAULT '', doc_lead TEXT NOT NULL DEFAULT '', shape TEXT NOT NULL DEFAULT '', arity_min INTEGER, arity_max INTEGER, sig_hash BLOB NOT NULL, PRIMARY KEY(file, label, line));
        CREATE INDEX IF NOT EXISTS contract_name ON node_contracts(name);
        CREATE INDEX IF NOT EXISTS contract_file ON node_contracts(file);
        CREATE TABLE IF NOT EXISTS type_refs(file INTEGER REFERENCES files(id) ON DELETE CASCADE, src TEXT COLLATE NOCASE NOT NULL, dst_type TEXT COLLATE NOCASE NOT NULL, line INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS typeref_file ON type_refs(file);
        CREATE INDEX IF NOT EXISTS typeref_src ON type_refs(src);
        CREATE INDEX IF NOT EXISTS typeref_dst ON type_refs(dst_type);")?;
    if !nodes_has_end_line(c) {
        c.execute(
            "ALTER TABLE nodes ADD COLUMN end_line INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !table_has_column(c, "calls", "arg_count") {
        c.execute("ALTER TABLE calls ADD COLUMN arg_count INTEGER", [])?;
    }
    Ok(())
}

pub(super) fn table_has_column(c: &Connection, table: &str, col: &str) -> bool {
    c.prepare(&format!("PRAGMA table_info({table})"))
        .ok()
        .and_then(|mut s| {
            s.query_map([], |r| r.get::<_, String>(1))
                .ok()
                .map(|rows| rows.flatten().any(|name| name == col))
        })
        .unwrap_or(false)
}

pub(super) fn nodes_has_end_line(c: &Connection) -> bool {
    table_has_column(c, "nodes", "end_line")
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

pub(super) fn table_exists(c: &Connection, name: &str) -> bool {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

pub(super) fn resolve_file_path(c: &Connection, target: &str) -> Result<Option<String>> {
    let norm = target.trim().replace('\\', "/");
    if norm.is_empty() {
        return Ok(None);
    }
    c.query_row(
        "SELECT path FROM files
         WHERE lower(replace(path, '\\', '/')) = lower(?1)
            OR lower(replace(path, '\\', '/')) LIKE ('%/' || lower(?1))
         ORDER BY length(path) ASC LIMIT 1",
        [&norm],
        |r| r.get(0),
    )
    .optional()
    .map_err(Into::into)
}

pub type ResolvedRefItem = (String, String, Option<(String, u32)>);
pub type BenchmarkSample = (Vec<(String, String)>, Vec<(String, String, String)>);

pub fn resolve_refs(
    project_id: &str,
    refs: &[(String, String)],
) -> Result<Option<Vec<ResolvedRefItem>>> {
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

pub(crate) fn decode_shingles_blob(blob: &[u8]) -> Vec<u64> {
    let mut out = Vec::with_capacity(blob.len() / 8);
    for chunk in blob.as_chunks::<8>().0 {
        out.push(u64::from_le_bytes(*chunk));
    }
    out
}

pub(crate) fn fn_body_shingle_jaccard(a_blob: &[u8], b_blob: &[u8]) -> f64 {
    let a = decode_shingles_blob(a_blob);
    let b = decode_shingles_blob(b_blob);
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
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
    let union = a.len() + b.len() - common;
    if union == 0 {
        0.0
    } else {
        common as f64 / union as f64
    }
}

pub(crate) fn fn_body_anchor(
    project_id: &str,
    file: &str,
    symbol: &str,
) -> Option<(Vec<u8>, Vec<u8>)> {
    let path = storage::path(project_id);
    if !path.is_file() {
        return None;
    }
    let c = read(&path).ok()?;
    if !table_exists(&c, "fn_bodies") {
        return None;
    }
    let norm_file = file.replace('\\', "/");
    let short = symbol
        .rsplit("::")
        .next()
        .and_then(|s| s.rsplit('.').next())
        .unwrap_or(symbol);
    c.query_row(
        "SELECT b.norm_hash, b.shingles
         FROM fn_bodies b JOIN files f ON f.id = b.file
         WHERE lower(replace(f.path, '\\', '/')) = lower(?1)
           AND (lower(b.name) = lower(?2) OR lower(b.name) = lower(?3))
         LIMIT 1",
        params![norm_file, symbol, short],
        |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?)),
    )
    .ok()
}

pub(crate) fn relocate_fn_body(
    project_id: &str,
    anchor_norm_hash: &[u8],
    anchor_shingles: &[u8],
) -> Option<(String, String, u32)> {
    let path = storage::path(project_id);
    if !path.is_file() {
        return None;
    }
    let c = read(&path).ok()?;
    if !table_exists(&c, "fn_bodies") {
        return None;
    }
    // 1. Unique exact normalized AST match.
    if !anchor_norm_hash.is_empty() {
        let mut stmt = c
            .prepare(
                "SELECT f.path, b.name, b.line
                 FROM fn_bodies b JOIN files f ON f.id = b.file
                 WHERE b.norm_hash = ?1 AND b.token_count >= 10
                 LIMIT 2",
            )
            .ok()?;
        let rows: Vec<(String, String, u32)> = stmt
            .query_map([anchor_norm_hash], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .ok()?
            .filter_map(|r| r.ok())
            .collect();
        if rows.len() == 1 {
            return rows.into_iter().next();
        }
    }
    // 2. Unique best 5-shingle Jaccard >= 0.70 (requiring >= 8 shingles).
    if anchor_shingles.len() < 8 * 8 {
        return None;
    }
    let mut stmt = c
        .prepare(
            "SELECT f.path, b.name, b.line, b.shingles
             FROM fn_bodies b JOIN files f ON f.id = b.file
             WHERE length(b.shingles) >= 64",
        )
        .ok()?;
    let mut best: Option<(f64, String, String, u32)> = None;
    let mut second_best = 0.0f64;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, u32>(2)?,
                r.get::<_, Vec<u8>>(3)?,
            ))
        })
        .ok()?;
    for row in rows.flatten() {
        let sim = fn_body_shingle_jaccard(anchor_shingles, &row.3);
        if sim < 0.70 {
            continue;
        }
        match &best {
            Some((b, _, _, _)) if sim > *b => {
                second_best = *b;
                best = Some((sim, row.0, row.1, row.2));
            }
            Some(_) => {
                second_best = second_best.max(sim);
            }
            None => {
                best = Some((sim, row.0, row.1, row.2));
            }
        }
    }
    best.and_then(|(sim, f, n, l)| (sim - second_best >= 0.05 || second_best == 0.0).then_some((f, n, l)))
}

fn delete_file_search_rows(c: &Connection, file_id: i64) -> Result<()> {
    let _ = c.execute("DELETE FROM files_fts WHERE file_id = ?1", [file_id]);
    Ok(())
}

fn delete_file_by_path(c: &Connection, path: &str) -> Result<()> {
    if let Ok(file_id) = c.query_row("SELECT id FROM files WHERE path=?1", [path], |r| {
        r.get::<_, i64>(0)
    }) {
        delete_file_search_rows(c, file_id)?;
    }
    c.execute("DELETE FROM files WHERE path=?1", [path])?;
    Ok(())
}

fn insert_arch_facts(c: &Connection, file_id: i64, facts: &arch::FileArchFacts) -> Result<()> {
    if !facts.imports.is_empty() {
        let mut stmt = c.prepare_cached(
            "INSERT INTO imports(file, target, symbol, line) VALUES(?1, ?2, ?3, ?4)",
        )?;
        for (target, symbol, line) in &facts.imports {
            stmt.execute(params![file_id, target, symbol, line])?;
        }
    }
    if !facts.endpoints.is_empty() {
        let mut stmt = c.prepare_cached(
            "INSERT INTO endpoints(file, symbol, method, route, line) VALUES(?1, ?2, ?3, ?4, ?5)",
        )?;
        for (symbol, method, route, line) in &facts.endpoints {
            stmt.execute(params![file_id, symbol, method, route, line])?;
        }
    }
    if !facts.api_calls.is_empty() {
        let mut stmt = c.prepare_cached(
            "INSERT INTO api_calls(file, symbol, method, route, line) VALUES(?1, ?2, ?3, ?4, ?5)",
        )?;
        for (symbol, method, route, line) in &facts.api_calls {
            stmt.execute(params![file_id, symbol, method, route, line])?;
        }
    }
    if !facts.config_refs.is_empty() {
        let mut stmt =
            c.prepare_cached("INSERT INTO config_refs(file, key, line) VALUES(?1, ?2, ?3)")?;
        for (key, line) in &facts.config_refs {
            stmt.execute(params![file_id, key, line])?;
        }
    }
    Ok(())
}

fn insert(c: &Connection, p: engine::Parsed, stamp: &str) -> Result<()> {
    insert_full(c, p, stamp, "", "", None, None)
}

fn index_parsed_file(
    tx: &Connection,
    root: &Path,
    mut p: engine::Parsed,
    tag: &str,
    encoder: Option<&mut crate::semantic::Encoder>,
) -> Result<Vec<String>> {
    let sym_lines: Vec<(String, u32)> = p.nodes.iter().map(|(n, _, _, l)| (n.clone(), *l)).collect();
    let syms: Vec<String> = p.nodes.iter().map(|n| n.0.clone()).collect();
    let owned_src = if p.source.is_none() {
        fs::read_to_string(root.join(&p.file)).ok()
    } else {
        None
    };
    let src_ref = p.source.as_deref().or(owned_src.as_deref());
    let (doc, body, facts) = src_ref
        .map(|src| {
            (
                docs::extract_docs(&p.file, src),
                docs::extract_body_terms(src),
                arch::extract_file_facts(&p.file, src, &sym_lines),
            )
        })
        .unwrap_or_default();
    p.source = None;
    insert_full(tx, p, tag, &doc, &body, Some(&facts), encoder)?;
    Ok(syms)
}

fn encode_shingles(shingles: &[u64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(shingles.len() * 8);
    for &s in shingles {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

pub(super) fn decode_shingles(blob: &[u8]) -> Vec<u64> {
    let (chunks, _) = blob.as_chunks::<8>();
    chunks.iter().map(|c| u64::from_le_bytes(*c)).collect()
}

fn insert_contracts_and_type_refs(
    c: &Connection,
    file_id: i64,
    contracts: &[parser::NodeContract],
    type_refs: &[parser::TypeRef],
) -> Result<()> {
    if !contracts.is_empty() {
        let mut stmt = c.prepare_cached(
            "INSERT OR REPLACE INTO node_contracts
             (file, label, name, kind, line, end_line, signature, doc_lead, shape, arity_min, arity_max, sig_hash)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        )?;
        for nc in contracts {
            stmt.execute(params![
                file_id,
                &nc.label,
                &nc.name,
                &nc.kind,
                nc.line,
                nc.end_line,
                &nc.signature,
                &nc.doc_lead,
                &nc.shape,
                nc.arity_min,
                nc.arity_max,
                &nc.sig_hash[..]
            ])?;
        }
    }
    if !type_refs.is_empty() {
        let mut stmt = c.prepare_cached(
            "INSERT INTO type_refs(file, src, dst_type, line) VALUES(?1,?2,?3,?4)",
        )?;
        for tr in type_refs {
            stmt.execute(params![file_id, &tr.src, &tr.dst_type, tr.line])?;
        }
    }
    Ok(())
}

fn insert_fn_bodies(c: &Connection, file_id: i64, bodies: &[parser::ExtractedBody]) -> Result<()> {
    if bodies.is_empty() {
        return Ok(());
    }
    let mut stmt = c.prepare_cached(
        "INSERT INTO fn_bodies(file, name, line, end_line, exact_hash, norm_hash, token_count, shingles)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;
    for b in bodies {
        let sh_blob = encode_shingles(&b.shingles);
        stmt.execute(params![
            file_id,
            &b.name,
            b.line as u32,
            b.end_line as u32,
            &b.exact_hash[..],
            &b.norm_hash[..],
            b.token_count as u32,
            sh_blob
        ])?;
    }
    Ok(())
}

fn insert_full(
    c: &Connection,
    p: engine::Parsed,
    stamp: &str,
    docs: &str,
    body: &str,
    arch_facts: Option<&arch::FileArchFacts>,
    encoder: Option<&mut crate::semantic::Encoder>,
) -> Result<()> {
    delete_file_by_path(c, &p.file)?;
    c.execute(
        "INSERT INTO files(path,stamp) VALUES(?,?)",
        params![p.file, stamp],
    )?;
    let id = c.last_insert_rowid();
    insert_fn_bodies(c, id, &p.fn_bodies)?;
    let mut node_names = Vec::with_capacity(p.nodes.len());
    let mut node_rows = Vec::with_capacity(p.nodes.len());
    {
        let mut node = c.prepare_cached(
            "INSERT INTO nodes(file, name, label, kind, line, end_line) VALUES(?,?,?,?,?,?)",
        )?;
        for (idx, (name, label, kind, line)) in p.nodes.into_iter().enumerate() {
            let end_line = p
                .node_ends
                .get(idx)
                .copied()
                .filter(|&e| e >= line)
                .unwrap_or(line);
            node.execute(params![id, &name, label, kind, line, end_line])?;
            let rowid = c.last_insert_rowid();
            node_names.push(name.clone());
            node_rows.push((rowid, name));
        }
    }
    {
        let mut edge = c.prepare_cached(
            "INSERT INTO calls(file, src, label, dst, line, arg_count) VALUES(?,?,?,?,?,?)",
        )?;
        for (idx, (src, label, dst, line)) in p.edges.into_iter().enumerate() {
            let argc = p.edge_args.get(idx).copied().flatten();
            edge.execute(params![id, src, label, dst, line, argc])?;
        }
    }
    insert_contracts_and_type_refs(c, id, &p.contracts, &p.type_refs)?;
    let sym_text = node_names.join(" ");
    c.execute(
        "INSERT OR REPLACE INTO file_docs(file, docs) VALUES(?1, ?2)",
        params![id, docs],
    )?;
    c.execute(
        "INSERT INTO files_fts(file_id, path, symbols, docs, body) VALUES(?1, ?2, ?3, ?4, ?5)",
        params![id, &p.file, &sym_text, docs, body],
    )?;
    if let Some(facts) = arch_facts {
        insert_arch_facts(c, id, facts)?;
    }
    if let Some(enc) = encoder {
        let embed_text = docs::file_embed_text(&p.file, &node_names, docs);
        if let Some(blob) = enc.encode_quantized(&embed_text) {
            c.execute(
                "INSERT OR REPLACE INTO file_vecs(file, vec) VALUES(?1, ?2)",
                params![id, blob],
            )?;
        }
        let mut nv = c.prepare_cached(
            "INSERT OR REPLACE INTO node_vecs(node_rowid, file, vec) VALUES(?1, ?2, ?3)",
        )?;
        for (rowid, name) in node_rows {
            if let Some(blob) = enc.encode_quantized(&name) {
                nv.execute(params![rowid, id, blob])?;
            }
        }
    }
    Ok(())
}

fn rebuild_vocab(c: &Connection) -> Result<()> {
    let mut dfs: HashMap<String, u32> = HashMap::new();
    let files: Vec<(i64, String, String)> = c
        .prepare(
            "SELECT f.id, f.path, COALESCE(d.docs, '')
             FROM files f LEFT JOIN file_docs d ON d.file = f.id",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut syms_by_file: HashMap<i64, Vec<String>> = HashMap::with_capacity(files.len());
    {
        let mut syms_stmt = c.prepare("SELECT file, name FROM nodes")?;
        for row in syms_stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
            let (fid, name) = row?;
            syms_by_file.entry(fid).or_default().push(name);
        }
    }
    for (fid, path, doc) in files {
        let syms = syms_by_file.get(&fid).map(Vec::as_slice).unwrap_or(&[]);
        for term in docs::extract_terms(&path, syms, &doc) {
            *dfs.entry(term).or_default() += 1;
        }
    }
    c.execute("DELETE FROM vocab", [])?;
    let mut ins = c.prepare_cached("INSERT INTO vocab(term, df) VALUES(?1, ?2)")?;
    for (term, df) in dfs {
        ins.execute(params![term, df])?;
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
    if rel.is_empty()
        || rel.contains('\\')
        || rel.starts_with('/')
        || Path::new(rel)
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_)))
    {
        return None;
    }
    let joined = root.join(rel);
    let sym_meta = fs::symlink_metadata(&joined).ok()?;
    let m = if sym_meta.file_type().is_symlink() {
        let canon = joined.canonicalize().ok()?;
        if !canon.starts_with(root) {
            return None;
        }
        canon.metadata().ok()?
    } else {
        sym_meta
    };
    if !m.is_file() || m.len() > 1024 * 1024 {
        return None;
    }
    let ns = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    // Invalidate pre-macro Rust edges without rebuilding other languages.
    let parser = if rel.ends_with(".rs") { "-rs2" } else { "" };
    Some((format!("{}-{ns}{parser}", m.len()), m.len()))
}

fn refresh(c: &mut Connection, root: &Path, id: &str, force: bool) -> Result<(usize, usize)> {
    let head = crate::project::git_head_rev(root);
    let paths = engine::sources(root)?;
    let mut old = c
        .prepare("SELECT path,stamp FROM files")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    let mut changes = Vec::new();
    let mut skipped = 0;
    for file in paths {
        let Some((tag, size)) = stamp(root, &file) else {
            if !root.join(&file).exists() {
                continue;
            }
            skipped += 1;
            continue;
        };
        if old.remove(&file).as_ref() != Some(&tag) || force {
            changes.push((file, tag, size));
        }
    }
    // Fast path: skip ML encoder, vocab rebuild, and tree_cache rewrite when nothing changed.
    if changes.is_empty() && old.is_empty() && !force {
        let meta_val = |key: &str| -> Option<String> {
            c.query_row("SELECT value FROM meta_kv WHERE key=?1", [key], |r| r.get(0))
                .ok()
        };
        let search_ok = meta_val("search_schema").as_deref() == Some("3");
        let arch_ok = meta_val("arch_schema").as_deref() == Some("1");
        let body_ok = meta_val("body_schema").as_deref() == Some("1");
        let contract_ok = meta_val("contract_schema").as_deref() == Some("1");
        let indexed_head = meta_val("head");
        let vocab_empty: bool = c
            .query_row("SELECT NOT EXISTS(SELECT 1 FROM vocab LIMIT 1)", [], |r| {
                r.get(0)
            })
            .unwrap_or(true);
        if search_ok && arch_ok && body_ok && contract_ok && !vocab_empty && indexed_head == head && skipped == 0 {
            return Ok((0, 0));
        }
        if search_ok && arch_ok && !body_ok && !vocab_empty && skipped == 0 {
            let tx = c.transaction()?;
            tx.execute("DELETE FROM fn_bodies", [])?;
            let files: Vec<(i64, String)> = tx
                .prepare("SELECT id, path FROM files ORDER BY path")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut parsers = HashMap::new();
            for (fid, rel) in files {
                if let Ok(source) = fs::read_to_string(root.join(&rel)) {
                    let bodies =
                        parser::extract_function_bodies_with_cache(&mut parsers, &rel, &source);
                    insert_fn_bodies(&tx, fid, &bodies)?;
                }
            }
            tx.execute("INSERT OR REPLACE INTO meta_kv VALUES('body_schema','1')", [])?;
            tx.execute("DELETE FROM meta_kv WHERE key='head'", [])?;
            if let Some(h) = head {
                tx.execute("INSERT INTO meta_kv VALUES('head',?1)", [h])?;
            }
            tx.commit()?;
            return Ok((0, 0));
        }
    }
    let tx = c.transaction()?;
    for deleted in old.keys() {
        delete_file_by_path(&tx, deleted)?;
    }
    let mut encoder = if !changes.is_empty() {
        crate::semantic::Encoder::new()
    } else {
        None
    };
    let encoder_fp = encoder
        .as_ref()
        .map(|e| e.fingerprint().to_string())
        .unwrap_or_else(|| {
            tx.query_row("SELECT value FROM meta_kv WHERE key='vec_model'", [], |r| {
                r.get(0)
            })
            .unwrap_or_default()
        });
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
            index_parsed_file(&tx, root, p, tag, encoder.as_mut())?;
            parsed += 1;
        }
        if let Some(file) = tags.keys().find(|file| parser::supports(file)) {
            return Err(fail(format!(
                "Failed to parse {file}. Previous index retained."
            )));
        }
        for file in tags.keys() {
            delete_file_by_path(&tx, file)?;
        }
        skipped += tags.len();
        start += batch.len();
    }
    if !changes.is_empty() && parsed == 0 {
        return Err(fail(
            "No changed files could be parsed. Previous index retained.",
        ));
    }
    let vocab_empty: bool = tx
        .query_row("SELECT NOT EXISTS(SELECT 1 FROM vocab LIMIT 1)", [], |r| {
            r.get(0)
        })
        .unwrap_or(true);
    if parsed > 0 || !old.is_empty() || vocab_empty || force {
        rebuild_vocab(&tx)?;
    }
    tx.execute("INSERT OR REPLACE INTO meta_kv VALUES('search_schema','3')", [])?;
    tx.execute("INSERT OR REPLACE INTO meta_kv VALUES('arch_schema','1')", [])?;
    tx.execute("INSERT OR REPLACE INTO meta_kv VALUES('body_schema','1')", [])?;
    tx.execute("INSERT OR REPLACE INTO meta_kv VALUES('contract_schema','1')", [])?;
    tx.execute(
        "INSERT OR REPLACE INTO meta_kv VALUES('vec_model',?1)",
        [&encoder_fp],
    )?;
    let updated = chrono::Utc::now().to_rfc3339();
    tx.execute("DELETE FROM meta", [])?;
    tx.execute(
        "INSERT INTO meta VALUES(?,?,?,?)",
        params![id, root.to_string_lossy(), &updated, skipped],
    )?;
    if head != crate::project::git_head_rev(root) {
        return Err(fail("HEAD changed while indexing. Retry the query."));
    }
    tx.execute("DELETE FROM meta_kv WHERE key='head'", [])?;
    if skipped == 0 {
        if let Some(head) = head {
            tx.execute("INSERT INTO meta_kv VALUES('head',?1)", [head])?;
        }
    }
    let tree_empty: bool = tx
        .query_row("SELECT NOT EXISTS(SELECT 1 FROM tree_cache LIMIT 1)", [], |r| {
            r.get(0)
        })
        .unwrap_or(true);
    if parsed > 0 || !old.is_empty() || force || tree_empty {
        update_tree_cache(&tx, &updated)?;
    }
    tx.commit()?;
    Ok((parsed, old.len()))
}

fn update_tree_cache(c: &Connection, updated: &str) -> Result<()> {
    let json = serde_json::to_string(&query::build_tree(c)?)?;
    c.execute("DELETE FROM tree_cache", [])?;
    c.execute(
        "INSERT INTO tree_cache VALUES(?1,?2)",
        params![updated, json],
    )?;
    Ok(())
}

fn needs_search_backfill(id: &str) -> bool {
    let path = storage::path(id);
    if !path.is_file() {
        return false;
    }
    let Ok(c) = read(&path) else {
        return false;
    };
    let schema_ver: Option<String> = c
        .query_row(
            "SELECT value FROM meta_kv WHERE key='search_schema'",
            [],
            |r| r.get(0),
        )
        .ok();
    if schema_ver.as_deref() != Some("3") {
        return true;
    }
    let arch_ver: Option<String> = c
        .query_row(
            "SELECT value FROM meta_kv WHERE key='arch_schema'",
            [],
            |r| r.get(0),
        )
        .ok();
    if arch_ver.as_deref() != Some("1") {
        return true;
    }
    let contract_ver: Option<String> = c
        .query_row(
            "SELECT value FROM meta_kv WHERE key='contract_schema'",
            [],
            |r| r.get(0),
        )
        .ok();
    if contract_ver.as_deref() != Some("1") {
        return true;
    }
    if let Some(fp) = crate::semantic::model_fingerprint() {
        let cur: Option<String> = c
            .query_row("SELECT value FROM meta_kv WHERE key='vec_model'", [], |r| {
                r.get(0)
            })
            .ok();
        if cur.as_deref() != Some(fp.as_str()) {
            return true;
        }
    }
    false
}

fn backfill_search_index(root: &Path, id: &str) -> Result<()> {
    let _lock = storage::lock()?;
    let path = storage::path(id);
    if !path.is_file() {
        return Ok(());
    }
    let mut c = Connection::open(&path)?;
    c.busy_timeout(std::time::Duration::from_secs(5))?;
    schema(&c)?;
    let schema_ver: Option<String> = c
        .query_row(
            "SELECT value FROM meta_kv WHERE key='search_schema'",
            [],
            |r| r.get(0),
        )
        .ok();
    let need_docs = schema_ver.as_deref() != Some("3");
    let arch_ver: Option<String> = c
        .query_row(
            "SELECT value FROM meta_kv WHERE key='arch_schema'",
            [],
            |r| r.get(0),
        )
        .ok();
    let need_arch = arch_ver.as_deref() != Some("1");
    let contract_ver: Option<String> = c
        .query_row(
            "SELECT value FROM meta_kv WHERE key='contract_schema'",
            [],
            |r| r.get(0),
        )
        .ok();
    let need_contracts = contract_ver.as_deref() != Some("1");
    let mut encoder = crate::semantic::Encoder::new();
    let encoder_fp = encoder
        .as_ref()
        .map(|e| e.fingerprint().to_string())
        .unwrap_or_default();
    let prev_fp: Option<String> = c
        .query_row("SELECT value FROM meta_kv WHERE key='vec_model'", [], |r| {
            r.get(0)
        })
        .ok();
    let need_vecs = encoder.is_some() && prev_fp.as_deref() != Some(encoder_fp.as_str());
    if !need_docs && !need_arch && !need_contracts && !need_vecs {
        return Ok(());
    }

    let tx = c.transaction()?;
    let files: Vec<(i64, String)> = tx
        .prepare("SELECT id, path FROM files")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if need_docs {
        tx.execute("DROP TABLE IF EXISTS files_fts", [])?;
        tx.execute(
            "CREATE VIRTUAL TABLE files_fts USING fts5(file_id UNINDEXED, path, symbols, docs, body, tokenize='unicode61')",
            [],
        )?;
        tx.execute("DELETE FROM file_docs", [])?;
    }
    if need_arch {
        tx.execute("DELETE FROM imports", [])?;
        tx.execute("DELETE FROM endpoints", [])?;
        tx.execute("DELETE FROM api_calls", [])?;
        tx.execute("DELETE FROM config_refs", [])?;
    }
    if need_contracts {
        tx.execute("DELETE FROM node_contracts", [])?;
        tx.execute("DELETE FROM type_refs", [])?;
    }
    if need_vecs {
        tx.execute("DELETE FROM file_vecs", [])?;
        tx.execute("DELETE FROM node_vecs", [])?;
    }
    {
        let mut sym_stmt = tx.prepare_cached("SELECT rowid, name, line FROM nodes WHERE file = ?1")?;
        let mut doc_read =
            tx.prepare_cached("SELECT COALESCE(docs, '') FROM file_docs WHERE file = ?1")?;
        let mut doc_ins =
            tx.prepare_cached("INSERT OR REPLACE INTO file_docs(file, docs) VALUES(?1, ?2)")?;
        let mut fts_ins = tx.prepare_cached(
            "INSERT INTO files_fts(file_id, path, symbols, docs, body) VALUES(?1, ?2, ?3, ?4, ?5)",
        )?;
        let mut fv_ins =
            tx.prepare_cached("INSERT OR REPLACE INTO file_vecs(file, vec) VALUES(?1, ?2)")?;
        let mut nv_ins = tx.prepare_cached(
            "INSERT OR REPLACE INTO node_vecs(node_rowid, file, vec) VALUES(?1, ?2, ?3)",
        )?;
        for (fid, rel) in files {
            let nodes: Vec<(i64, String, u32)> = sym_stmt
                .query_map([fid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let names: Vec<String> = nodes.iter().map(|(_, n, _)| n.clone()).collect();
            let src_opt = if need_docs || need_arch || need_contracts {
                fs::read_to_string(root.join(&rel)).ok()
            } else {
                None
            };
            let doc = if need_docs {
                let (d, b) = src_opt
                    .as_deref()
                    .map(|src| (docs::extract_docs(&rel, src), docs::extract_body_terms(src)))
                    .unwrap_or_default();
                doc_ins.execute(params![fid, &d])?;
                let syms = names.join(" ");
                fts_ins.execute(params![fid, &rel, &syms, &d, &b])?;
                d
            } else {
                doc_read
                    .query_row([fid], |r| r.get(0))
                    .unwrap_or_default()
            };
            if need_arch {
                if let Some(src) = src_opt.as_deref() {
                    let sym_lines: Vec<(String, u32)> =
                        nodes.iter().map(|(_, n, l)| (n.clone(), *l)).collect();
                    let facts = arch::extract_file_facts(&rel, src, &sym_lines);
                    insert_arch_facts(&tx, fid, &facts)?;
                }
            }
            if need_contracts {
                if let Some(src) = src_opt.as_deref() {
                    let mut pcache = HashMap::new();
                    if let Some(parsed) = parser::parse_with_cache(&mut pcache, &rel, src) {
                        let _ = tx.execute("DELETE FROM calls WHERE file = ?1", [fid]);
                        if let Ok(mut edge_stmt) = tx.prepare_cached(
                            "INSERT INTO calls(file, src, label, dst, line, arg_count) VALUES(?,?,?,?,?,?)",
                        ) {
                            for (idx, (s, lbl, dst, ln)) in parsed.edges.iter().enumerate() {
                                let argc = parsed.edge_args.get(idx).copied().flatten();
                                let _ = edge_stmt.execute(params![fid, s, lbl, dst, ln, argc]);
                            }
                        }
                        insert_contracts_and_type_refs(&tx, fid, &parsed.contracts, &parsed.type_refs)?;
                    }
                }
            }
            if need_vecs {
                if let Some(enc) = encoder.as_mut() {
                    let embed = docs::file_embed_text(&rel, &names, &doc);
                    if let Some(blob) = enc.encode_quantized(&embed) {
                        fv_ins.execute(params![fid, blob])?;
                    }
                    for (rowid, name, _) in nodes {
                        if let Some(blob) = enc.encode_quantized(&name) {
                            nv_ins.execute(params![rowid, fid, blob])?;
                        }
                    }
                }
            }
        }
    }
    if need_docs {
        rebuild_vocab(&tx)?;
        tx.execute("INSERT OR REPLACE INTO meta_kv VALUES('search_schema','3')", [])?;
    }
    if need_arch {
        tx.execute("INSERT OR REPLACE INTO meta_kv VALUES('arch_schema','1')", [])?;
    }
    if need_contracts {
        tx.execute("INSERT OR REPLACE INTO meta_kv VALUES('contract_schema','1')", [])?;
    }
    if need_vecs || prev_fp.is_none() {
        tx.execute(
            "INSERT OR REPLACE INTO meta_kv VALUES('vec_model',?1)",
            [&encoder_fp],
        )?;
    }
    tx.commit()?;
    memcache::invalidate(id);
    Ok(())
}

/// Refresh before returning results so that reads never race a background rebuild.
pub fn ensure_indexed(root: &Path, id: &str) -> Result<bool> {
    let root = validate(root, id)?;
    let new = status(id)?.is_none_or(|st| Path::new(&st.root) != root);
    if new || !verify(&root, id)?.fresh {
        crate::telemetry::record_cache(crate::telemetry::CacheKind::GraphIndex, false);
        let report = index(&root, id, false)?;
        if report.stats.skipped > 0 {
            eprintln!("Index incomplete: {} skipped files", report.stats.skipped);
        }
    } else if needs_search_backfill(id) {
        crate::telemetry::record_cache(crate::telemetry::CacheKind::GraphIndex, false);
        let _ = backfill_search_index(&root, id);
    } else {
        crate::telemetry::record_cache(crate::telemetry::CacheKind::GraphIndex, true);
    }
    Ok(new)
}

pub fn ensure_fresh(root: &Path, id: &str) -> bool {
    match verify(root, id) {
        Ok(info) if !info.fresh => match index(root, id, false) {
            Ok(report) => report.stats.skipped == 0,
            Err(error) => {
                eprintln!("Index refresh failed: {error}");
                false
            }
        },
        Err(error) => {
            eprintln!("Cannot verify index: {error}");
            false
        }
        _ => false,
    }
}

pub fn sample_benchmark_data(project_id: &str, data_root: &Path) -> Result<BenchmarkSample> {
    let db_path = data_root
        .join("graphs")
        .join(graph_db_path(project_id).file_name().unwrap_or_default());
    if !db_path.is_file() {
        return Ok((Vec::new(), Vec::new()));
    }
    let conn = read(&db_path)?;
    let mut stmt = conn.prepare(
        "SELECT DISTINCT n.name, f.path
         FROM nodes n JOIN files f ON n.file = f.id
         WHERE length(n.name) >= 5
         ORDER BY f.path, n.line",
    )?;
    let nodes = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut tstmt = conn.prepare(
        "SELECT DISTINCT c.dst, pf.path, tf.path
         FROM calls c
         JOIN files tf ON c.file = tf.id
         JOIN nodes n ON lower(n.name) = lower(c.dst)
         JOIN files pf ON n.file = pf.id
         WHERE pf.path != tf.path AND length(c.dst) >= 5
         LIMIT 200",
    )?;
    let test_edges = tstmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok((nodes, test_edges))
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
    if parsed > 0 || removed > 0 || force {
        memcache::invalidate(id);
    }
    let stats = stats(&path)?;
    let evicted = storage::trim(limit, Some(&path))?;
    Ok(Report {
        stats,
        parsed,
        removed,
        evicted,
    })
}

/// Fast incremental update for a small batch of changed/deleted files (used by daemon watcher).
pub fn index_files(root: &Path, id: &str, rel_paths: &[String]) -> Result<usize> {
    if rel_paths.is_empty() {
        return Ok(0);
    }
    let root = validate(root, id)?;
    let path = storage::path(id);
    if !path.is_file() || needs_search_backfill(id) {
        return Ok(index(&root, id, false)?.parsed);
    }
    let _lock = storage::lock()?;
    let mut c = Connection::open(&path)?;
    c.busy_timeout(std::time::Duration::from_secs(5))?;
    let mut to_parse = Vec::new();
    let mut tags = HashMap::new();
    let mut to_delete = Vec::new();
    for raw in rel_paths {
        let rel = raw.replace('\\', "/");
        if !engine::eligible(&rel) {
            continue;
        }
        match stamp(&root, &rel) {
            Some((tag, _)) => {
                tags.insert(rel.clone(), tag);
                to_parse.push(rel);
            }
            None => to_delete.push(rel),
        }
    }
    if to_parse.is_empty() && to_delete.is_empty() {
        return Ok(0);
    }
    let mut encoder = crate::semantic::Encoder::new();
    let tx = c.transaction()?;
    for rel in &to_delete {
        delete_file_by_path(&tx, rel)?;
    }
    let mut updated_count = to_delete.len();
    if !to_parse.is_empty() {
        let rows = engine::parse(&root, &to_parse)?;
        let mut new_terms = Vec::new();
        for p in rows {
            if let Some(tag) = tags.remove(&p.file) {
                let file_name = p.file.clone();
                let owned_src = if p.source.is_none() {
                    fs::read_to_string(root.join(&file_name)).ok()
                } else {
                    None
                };
                if rel_paths.len() <= 10 {
                    let syms: Vec<String> = p.nodes.iter().map(|n| n.0.clone()).collect();
                    let doc = p
                        .source
                        .as_deref()
                        .or(owned_src.as_deref())
                        .map(|src| docs::extract_docs(&file_name, src))
                        .unwrap_or_default();
                    new_terms.extend(docs::extract_terms(&file_name, &syms, &doc));
                }
                let mut parsed = p;
                if parsed.source.is_none() {
                    parsed.source = owned_src;
                }
                index_parsed_file(&tx, &root, parsed, &tag, encoder.as_mut())?;
                updated_count += 1;
            }
        }
        if rel_paths.len() > 10 {
            rebuild_vocab(&tx)?;
        } else if !new_terms.is_empty() {
            let mut ins = tx.prepare_cached(
                "INSERT INTO vocab(term, df) VALUES(?1, 1) ON CONFLICT(term) DO NOTHING",
            )?;
            for term in new_terms {
                ins.execute([term])?;
            }
        }
    }
    let updated = chrono::Utc::now().to_rfc3339();
    tx.execute("UPDATE meta SET updated=?1", [&updated])?;
    if let Some(head) = crate::project::git_head_rev(&root) {
        tx.execute("INSERT OR REPLACE INTO meta_kv VALUES('head',?1)", [head])?;
    }
    update_tree_cache(&tx, &updated)?;
    tx.commit()?;
    memcache::invalidate(id);
    Ok(updated_count)
}

#[cfg(test)]
mod tests;
