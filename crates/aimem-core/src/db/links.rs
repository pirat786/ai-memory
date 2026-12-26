use super::*;
use rusqlite::OptionalExtension;
use std::collections::HashSet;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MemoryLink {
    pub memory_id: String,
    pub project_id: String,
    pub target_kind: String,
    pub target_key: String,
    pub resolved_file: String,
    pub resolved_line: u32,
    pub status: String,
    pub verified_at: String,
    #[serde(default)]
    pub drift_score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LinkSyncReport {
    pub links_ok: usize,
    pub links_stale: usize,
    #[serde(default)]
    pub links_relocated: usize,
    #[serde(default)]
    pub links_drifted: usize,
}

const CODE_EXTS: &[&str] = &[
    ".rs", ".ts", ".tsx", ".js", ".jsx", ".py", ".go", ".vue", ".cs", ".java", ".cpp", ".c",
    ".h", ".sql", ".svelte", ".rb", ".php", ".kt", ".swift",
];

fn is_code_file_token(tok: &str) -> bool {
    let lower = tok.to_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("github.com/")
        || lower.starts_with("gitlab.com/")
    {
        return false;
    }
    let has_ext = CODE_EXTS.iter().any(|ext| lower.ends_with(ext));
    let has_slash = (tok.contains('/') || tok.contains('\\')) && tok.len() >= 4;
    has_ext || (has_slash && tok.contains('.'))
}

fn is_symbol_ident(tok: &str) -> bool {
    if tok.len() < 4 || tok.len() > 80 {
        return false;
    }
    if tok.chars().all(|c| c.is_ascii_digit() || c == '_') {
        return false;
    }
    let valid_chars = tok.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid_chars {
        return false;
    }
    let has_underscore = tok.contains('_');
    let has_camel = tok.chars().any(|c| c.is_ascii_lowercase())
        && tok.chars().any(|c| c.is_ascii_uppercase());
    has_underscore || has_camel
}

pub fn extract_code_refs(content: &str, tags: &str) -> Vec<(String, String)> {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut refs: Vec<(String, String)> = Vec::new();
    let mut push = |kind: &str, key: &str| {
        let k = key.trim();
        if k.is_empty() || refs.len() >= 24 {
            return;
        }
        let pair = (kind.to_string(), k.to_string());
        if seen.insert(pair.clone()) {
            refs.push(pair);
        }
    };

    for tag in tags
        .split([',', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(scope) = tag
            .strip_prefix("scope:")
            .or_else(|| tag.strip_prefix("regression:"))
        {
            let clean = scope.trim().replace('\\', "/");
            if !clean.is_empty() {
                push("file", &clean);
            }
        }
    }

    // Backticked spans often contain exact symbols or file paths
    let mut rest = content;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else {
            break;
        };
        let span = after[..end].trim();
        if !span.contains(' ') && !span.is_empty() {
            if is_code_file_token(span) {
                push("file", &span.replace('\\', "/"));
            } else {
                let sym = span
                    .trim_end_matches("()")
                    .rsplit([':', '.'])
                    .next()
                    .unwrap_or(span);
                if sym.len() >= 4 && sym.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    push("symbol", sym);
                }
            }
        }
        rest = &after[end + 1..];
    }

    for raw_tok in content.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '`')) {
        let tok = raw_tok.trim_matches(|c: char| matches!(c, '.' | ':' | '!' | '?'));
        if tok.is_empty() {
            continue;
        }
        if is_code_file_token(tok) {
            push("file", &tok.replace('\\', "/"));
            continue;
        }
        if let Some((_, sym)) = tok.rsplit_once("::") {
            if sym.len() >= 4 && sym.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                push("symbol", sym);
                continue;
            }
        }
        if let Some((left, sym)) = tok.rsplit_once('.') {
            if !left.is_empty()
                && left.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && is_symbol_ident(sym)
            {
                push("symbol", sym);
                continue;
            }
        }
        if is_symbol_ident(tok) {
            push("symbol", tok);
        }
    }

    refs
}

fn has_links_table(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='memory_links'",
        [],
        |_| Ok(()),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

impl Database {
    pub fn sync_memory_links(&self, memory: &Memory) -> Result<usize> {
        if memory.project_id == "global" || !has_links_table(&self.conn) {
            return Ok(0);
        }
        let refs = extract_code_refs(&memory.content, &memory.tags);
        if refs.is_empty() {
            self.conn
                .execute("DELETE FROM memory_links WHERE memory_id = ?1", [&memory.id])?;
            return Ok(0);
        }
        let Some(resolved) = crate::graph::resolve_refs(&memory.project_id, &refs)? else {
            return Ok(0);
        };
        let now = Utc::now().to_rfc3339();
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM memory_links WHERE memory_id = ?1", [&memory.id])?;
        let mut count = 0usize;
        for (kind, key, hit) in resolved {
            if let Some((file, line)) = hit {
                let (norm_opt, sh_opt) = if kind == "symbol" {
                    match crate::graph::fn_body_anchor(&memory.project_id, &file, &key) {
                        Some((n, s)) => (Some(n), Some(s)),
                        None => (None, None),
                    }
                } else {
                    (None, None)
                };
                tx.execute(
                    "INSERT OR REPLACE INTO memory_links
                     (memory_id, project_id, target_kind, target_key, resolved_file, resolved_line, status, verified_at, anchor_norm_hash, anchor_shingles, drift_score)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'ok', ?7, ?8, ?9, 0.0)",
                    params![memory.id, memory.project_id, kind, key, file, line, now, norm_opt, sh_opt],
                )?;
                count += 1;
            }
        }
        tx.commit()?;
        Ok(count)
    }

    pub fn verify_links_for_files(
        &self,
        project_id: &str,
        changed_files: &[String],
    ) -> Result<LinkSyncReport> {
        if project_id == "global" || changed_files.is_empty() || !has_links_table(&self.conn) {
            return Ok(LinkSyncReport::default());
        }
        let changed_norm: HashSet<String> = changed_files
            .iter()
            .map(|f| f.replace('\\', "/").to_lowercase())
            .collect();
        let mut stmt = self.conn.prepare(
            "SELECT resolved_file, target_key FROM memory_links WHERE project_id = ?1",
        )?;
        let mut touched = false;
        let rows = stmt.query_map([project_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows.flatten() {
            let rf = row.0.replace('\\', "/").to_lowercase();
            let tk = row.1.replace('\\', "/").to_lowercase();
            if changed_norm.contains(&rf) || changed_norm.contains(&tk) {
                touched = true;
                break;
            }
        }
        drop(stmt);
        if !touched {
            return Ok(LinkSyncReport::default());
        }
        self.verify_project_links(project_id)
    }

    pub fn verify_project_links(&self, project_id: &str) -> Result<LinkSyncReport> {
        if project_id == "global" || !has_links_table(&self.conn) {
            return Ok(LinkSyncReport::default());
        }
        let memories = self.list_memories(Some(project_id), i64::MAX as usize)?;
        let now = Utc::now().to_rfc3339();

        // Collect all refs from active non-inactive memories + any previously persisted links
        let mut per_mem: Vec<(String, Vec<(String, String)>)> = Vec::new();
        let mut all_refs: Vec<(String, String)> = Vec::new();
        let mut ref_set: HashSet<(String, String)> = HashSet::new();

        for m in &memories {
            if crate::context::inactive(m) {
                continue;
            }
            let refs = extract_code_refs(&m.content, &m.tags);
            for r in &refs {
                if ref_set.insert(r.clone()) {
                    all_refs.push(r.clone());
                }
            }
            per_mem.push((m.id.clone(), refs));
        }

        // Preserve existing anchors on persisted links so edits don't overwrite them.
        type AnchorKey = (String, String, String);
        type AnchorVal = (Option<Vec<u8>>, Option<Vec<u8>>, String, u32);
        type ExistingLinkRow = (String, String, String, Option<Vec<u8>>, Option<Vec<u8>>, String, u32);
        let mut existing_stmt = self.conn.prepare(
            "SELECT l.memory_id, l.target_kind, l.target_key, l.anchor_norm_hash, l.anchor_shingles, l.resolved_file, l.resolved_line
             FROM memory_links l
             JOIN memories m ON m.id = l.memory_id
             WHERE l.project_id = ?1 AND m.deleted_at IS NULL",
        )?;
        let existing_rows: Vec<ExistingLinkRow> =
            existing_stmt
                .query_map([project_id], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                })?
                .collect::<rusqlite::Result<_>>()?;
        drop(existing_stmt);

        let mut existing_anchors: HashMap<AnchorKey, AnchorVal> = HashMap::new();
        for (mid, kind, key, norm, sh, rf, rl) in &existing_rows {
            let pair = (kind.clone(), key.clone());
            if ref_set.insert(pair.clone()) {
                all_refs.push(pair);
            }
            existing_anchors.insert(
                (mid.clone(), kind.clone(), key.clone()),
                (norm.clone(), sh.clone(), rf.clone(), *rl),
            );
        }

        let Some(resolved) = crate::graph::resolve_refs(project_id, &all_refs)? else {
            return Ok(LinkSyncReport::default());
        };
        let resolved_map: HashMap<(String, String), Option<(String, u32)>> = resolved
            .into_iter()
            .map(|(k, key, res)| ((k, key), res))
            .collect();

        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        // Clean links for deleted memories
        tx.execute(
            "DELETE FROM memory_links WHERE project_id = ?1 AND memory_id IN (SELECT id FROM memories WHERE deleted_at IS NOT NULL)",
            [project_id],
        )?;

        let mut ok_count = 0usize;
        let mut stale_count = 0usize;
        let mut relocated_count = 0usize;
        let mut drifted_count = 0usize;

        let mut ins_stmt = tx.prepare_cached(
            "INSERT INTO memory_links
             (memory_id, project_id, target_kind, target_key, resolved_file, resolved_line, status, verified_at, anchor_norm_hash, anchor_shingles, drift_score)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(memory_id, target_kind, target_key) DO UPDATE SET
               resolved_file = excluded.resolved_file,
               resolved_line = excluded.resolved_line,
               status = excluded.status,
               verified_at = excluded.verified_at,
               anchor_norm_hash = COALESCE(memory_links.anchor_norm_hash, excluded.anchor_norm_hash),
               anchor_shingles = COALESCE(memory_links.anchor_shingles, excluded.anchor_shingles),
               drift_score = excluded.drift_score",
        )?;
        let mut fresh_keys: HashSet<(String, String, String)> = HashSet::new();
        for (mem_id, refs) in per_mem {
            for pair in refs {
                if let Some(Some((file, line))) = resolved_map.get(&pair) {
                    let prev_anchor = existing_anchors.get(&(mem_id.clone(), pair.0.clone(), pair.1.clone()));
                    let (mut norm_opt, mut sh_opt) = prev_anchor
                        .map(|(n, s, _, _)| (n.clone(), s.clone()))
                        .unwrap_or((None, None));
                    let mut status = "ok";
                    let mut drift_score = 0.0f64;
                    if pair.0 == "symbol" {
                        if let Some((cur_norm, cur_sh)) =
                            crate::graph::fn_body_anchor(project_id, file, &pair.1)
                        {
                            if let (Some(ref an), Some(ref ash)) = (&norm_opt, &sh_opt) {
                                if an != &cur_norm && !ash.is_empty() && !cur_sh.is_empty() {
                                    let j = crate::graph::fn_body_shingle_jaccard(ash, &cur_sh);
                                    if j < 0.45 {
                                        status = "drifted";
                                        drift_score = (1.0 - j).clamp(0.0, 1.0);
                                        drifted_count += 1;
                                    }
                                }
                            } else {
                                norm_opt = Some(cur_norm);
                                sh_opt = Some(cur_sh);
                            }
                        }
                    }
                    ins_stmt.execute(params![
                        mem_id,
                        project_id,
                        pair.0,
                        pair.1,
                        file,
                        line,
                        status,
                        now,
                        norm_opt,
                        sh_opt,
                        drift_score
                    ])?;
                    fresh_keys.insert((mem_id.clone(), pair.0, pair.1));
                    if status == "ok" {
                        ok_count += 1;
                    }
                }
            }
        }
        drop(ins_stmt);

        // Re-verify persisted links that were not just processed as fresh rows above.
        type LinkCheckRow = (String, String, String, Option<Vec<u8>>, Option<Vec<u8>>);
        let mut check_stmt = tx.prepare(
            "SELECT memory_id, target_kind, target_key, anchor_norm_hash, anchor_shingles
             FROM memory_links WHERE project_id = ?1",
        )?;
        let all_links: Vec<LinkCheckRow> = check_stmt
            .query_map([project_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        drop(check_stmt);

        let mut upd_status = tx.prepare_cached(
            "UPDATE memory_links SET resolved_file = ?1, resolved_line = ?2, status = ?3, verified_at = ?4, drift_score = ?5
             WHERE memory_id = ?6 AND target_kind = ?7 AND target_key = ?8",
        )?;
        for (mem_id, kind, key, norm_opt, sh_opt) in all_links {
            if fresh_keys.contains(&(mem_id.clone(), kind.clone(), key.clone())) {
                continue;
            }
            match resolved_map.get(&(kind.clone(), key.clone())).and_then(|v| v.as_ref()) {
                Some((file, line)) => {
                    let mut status = "ok";
                    let mut drift_score = 0.0f64;
                    if kind == "symbol" {
                        if let (Some(ref an), Some(ref ash)) = (&norm_opt, &sh_opt) {
                            if let Some((cur_norm, cur_sh)) =
                                crate::graph::fn_body_anchor(project_id, file, &key)
                            {
                                if an != &cur_norm && !ash.is_empty() && !cur_sh.is_empty() {
                                    let j = crate::graph::fn_body_shingle_jaccard(ash, &cur_sh);
                                    if j < 0.45 {
                                        status = "drifted";
                                        drift_score = (1.0 - j).clamp(0.0, 1.0);
                                        drifted_count += 1;
                                    }
                                }
                            }
                        }
                    }
                    upd_status.execute(params![file, line, status, now, drift_score, mem_id, kind, key])?;
                    if status == "ok" {
                        ok_count += 1;
                    }
                }
                None => {
                    let relocated = if kind == "symbol" {
                        match (&norm_opt, &sh_opt) {
                            (Some(n), Some(s)) => {
                                crate::graph::relocate_fn_body(project_id, n, s)
                            }
                            (Some(n), None) => {
                                crate::graph::relocate_fn_body(project_id, n, &[])
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                    if let Some((new_file, new_name, new_line)) = relocated {
                        let conflict: bool = tx
                            .query_row(
                                "SELECT EXISTS(SELECT 1 FROM memory_links WHERE memory_id = ?1 AND target_kind = 'symbol' AND target_key = ?2)",
                                params![mem_id, new_name],
                                |r| r.get(0),
                            )
                            .unwrap_or(false);
                        if !conflict {
                            tx.execute(
                                "UPDATE memory_links SET target_key = ?1, resolved_file = ?2, resolved_line = ?3, status = 'relocated', verified_at = ?4, drift_score = 0.0
                                 WHERE memory_id = ?5 AND target_kind = ?6 AND target_key = ?7",
                                params![new_name, new_file, new_line, now, mem_id, kind, key],
                            )?;
                        } else {
                            upd_status.execute(params![new_file, new_line, "relocated", now, 0.0f64, mem_id, kind, key])?;
                        }
                        relocated_count += 1;
                    } else {
                        tx.execute(
                            "UPDATE memory_links SET status = 'stale', verified_at = ?1
                             WHERE memory_id = ?2 AND target_kind = ?3 AND target_key = ?4",
                            params![now, mem_id, kind, key],
                        )?;
                        stale_count += 1;
                    }
                }
            }
        }
        drop(upd_status);

        tx.commit()?;
        Ok(LinkSyncReport {
            links_ok: ok_count,
            links_stale: stale_count,
            links_relocated: relocated_count,
            links_drifted: drifted_count,
        })
    }

    pub fn memories_for_code(
        &self,
        project_id: &str,
        symbol: &str,
        files: &[String],
        limit: usize,
    ) -> Result<Vec<(Memory, String)>> {
        if project_id == "global" || !has_links_table(&self.conn) {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT m.id,m.project_id,m.kind,m.content,m.tags,m.source_agent,m.created_at,m.updated_at,m.deleted_at,
                    l.target_kind,l.target_key,l.resolved_file,l.status
             FROM memory_links l
             JOIN memories m ON m.id = l.memory_id
             WHERE l.project_id = ?1 AND m.deleted_at IS NULL AND l.status IN ('ok', 'relocated', 'drifted')
             ORDER BY m.updated_at DESC",
        )?;
        let rows = stmt.query_map([project_id], |r| {
            let mem = row_to_memory(r)?;
            let kind: String = r.get(9)?;
            let key: String = r.get(10)?;
            let rfile: String = r.get(11)?;
            let status: String = r.get(12)?;
            Ok((mem, kind, key, rfile, status))
        })?;

        let sym_low = symbol.trim().to_lowercase();
        let file_set: Vec<String> = files
            .iter()
            .map(|f| f.replace('\\', "/").to_lowercase())
            .collect();

        let mut scored: Vec<(u8, Memory, String)> = Vec::new();
        let mut seen_ids = HashSet::new();
        for row in rows {
            let (mem, kind, key, rfile, status) = row?;
            if crate::context::inactive(&mem) {
                continue;
            }
            let rfile_low = rfile.replace('\\', "/").to_lowercase();
            let key_low = key.replace('\\', "/").to_lowercase();
            let rank = if !sym_low.is_empty() && kind == "symbol" && key_low == sym_low {
                2u8
            } else if file_set
                .iter()
                .any(|f| !f.is_empty() && (rfile_low == *f || key_low == *f || f.ends_with(&format!("/{key_low}"))))
            {
                1u8
            } else {
                0u8
            };
            if rank > 0 && seen_ids.insert(mem.id.clone()) {
                let tag = if status == "drifted" {
                    format!("{kind}:{key} [DRIFTED]")
                } else {
                    format!("{kind}:{key}")
                };
                scored.push((rank, mem, tag));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.updated_at.cmp(&a.1.updated_at)));
        Ok(scored
            .into_iter()
            .take(limit)
            .map(|(_, m, reason)| (m, reason))
            .collect())
    }

    pub fn stale_links(&self, project_id: Option<&str>) -> Result<Vec<MemoryLink>> {
        if !has_links_table(&self.conn) {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT l.memory_id, l.project_id, l.target_kind, l.target_key, l.resolved_file, l.resolved_line, l.status, l.verified_at, l.drift_score,
                    m.tags
             FROM memory_links l
             JOIN memories m ON m.id = l.memory_id
             WHERE l.status IN ('stale', 'drifted') AND m.deleted_at IS NULL
               AND (?1 IS NULL OR l.project_id = ?1)
             ORDER BY l.verified_at DESC",
        )?;
        let rows = stmt.query_map([project_id], |r| {
            let link = MemoryLink {
                memory_id: r.get(0)?,
                project_id: r.get(1)?,
                target_kind: r.get(2)?,
                target_key: r.get(3)?,
                resolved_file: r.get(4)?,
                resolved_line: r.get(5)?,
                status: r.get(6)?,
                verified_at: r.get(7)?,
                drift_score: r.get::<_, f64>(8).unwrap_or(0.0),
            };
            let tags: String = r.get(9)?;
            Ok((link, tags))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (link, tags) = row?;
            if !crate::context::is_inactive_tags(&tags) {
                out.push(link);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_code_refs_across_languages_and_ignores_urls() {
        let content = "Fixed `search_memories` in Database::search_memories and crates/aimem-core/src/db/search.rs; ignored https://github.com/pirat786/ai-memory and camelCaseHelper.";
        let tags = "scope:crates/aimem-core/src/context.rs, sync";
        let refs = extract_code_refs(content, tags);
        assert!(refs.contains(&("file".into(), "crates/aimem-core/src/context.rs".into())));
        assert!(refs.contains(&("file".into(), "crates/aimem-core/src/db/search.rs".into())));
        assert!(refs.contains(&("symbol".into(), "search_memories".into())));
        assert!(refs.contains(&("symbol".into(), "camelCaseHelper".into())));
        assert!(!refs.iter().any(|(_, k)| k.contains("github.com")));
    }

    #[test]
    fn memory_edges_contradictions_and_drift_flags_work() {
        let dir = std::env::temp_dir().join(format!("aimem_w1_edges_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Database::open(&dir.join("memory.db")).unwrap();
        let m1 = db
            .add_memory("proj-a", "decision", "Always use synchronous queue worker for jobs", "", "test")
            .unwrap();
        let m2 = db
            .add_memory("proj-a", "decision", "Never use synchronous queue worker for jobs", "", "test")
            .unwrap();
        let conflicts = db.detect_write_contradictions(&m2).unwrap();
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        assert_eq!(conflicts[0].0.id, m1.id);
        let cids = db.conflicting_memory_ids("proj-a").unwrap();
        assert!(cids.contains(&m1.id) && cids.contains(&m2.id));

        let edges = db.memory_edges(&m2.id).unwrap();
        assert!(edges.iter().any(|e| e.rel == "contradicts" && e.dst_id == m1.id));

        let proj = db.ensure_project("proj-a", "proj-a", None).unwrap();
        let opts = crate::context::RenderOptions {
            conflict_ids: cids,
            drifted_ids: std::iter::once(m1.id.clone()).collect(),
            ..Default::default()
        };
        let rendered = crate::context::render_with_options(
            &proj,
            vec![],
            db.list_memories(Some("proj-a"), 10).unwrap(),
            "",
            10,
            4000,
            &opts,
        );
        assert!(rendered.rendered.contains("[CONFLICT]"), "{}", rendered.rendered);
        assert!(rendered.rendered.contains("[DRIFTED]"), "{}", rendered.rendered);

        // Verify supersedes also records a typed memory edge.
        let entry = InboxEntry::new(
            "proj-a".into(),
            "decision".into(),
            "Use async channel worker for jobs".into(),
            String::new(),
            "test".into(),
        );
        let (m3, created, sup) = db.add_entry_with_supersedes(&entry, std::slice::from_ref(&m1.id)).unwrap();
        assert!(created);
        assert_eq!(sup, vec![m1.id.clone()]);
        assert!(db
            .memory_edges(&m3.id)
            .unwrap()
            .iter()
            .any(|e| e.rel == "supersedes" && e.dst_id == m1.id));

        // Data-driven divergence catches value substitution without any negation words.
        let s1 = db
            .add_memory("proj-b", "decision", "Store sessions in Postgres with 30s timeout", "", "test")
            .unwrap();
        let s2 = db
            .add_memory("proj-b", "decision", "Store sessions in Redis with 5s timeout", "", "test")
            .unwrap();
        let sub_conflicts = db.detect_write_contradictions(&s2).unwrap();
        assert_eq!(sub_conflicts.len(), 1, "{sub_conflicts:?}");
        assert_eq!(sub_conflicts[0].0.id, s1.id);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
