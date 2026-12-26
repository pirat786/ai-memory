use super::*;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Default, Clone)]
pub struct SearchOptions {
    pub include_inactive: bool,
    pub kind: Option<String>,
    pub tag: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SearchResult {
    pub memories: Vec<Memory>,
    pub relaxed: bool,
    pub matched_terms: usize,
    pub total_terms: usize,
}

impl SearchResult {
    pub fn filter_briefing(&mut self, query: &str) {
        if self.relaxed {
            let aliases = load_config().aliases;
            let words = crate::context::tokenize_with_aliases(query, &aliases);
            let min_hits = words.len().div_ceil(2).clamp(1, 4);
            self.memories.retain(|m| {
                score_with_stems(m, query, &words, &aliases).1 >= min_hits
            });
        }
    }
}

pub fn content_tokens(s: &str) -> HashSet<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .map(|w| w.to_lowercase())
        .filter(|w| w.chars().count() >= 3)
        .collect()
}

pub fn jaccard_similarity(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let inter = small.iter().filter(|k| large.contains(*k)).count();
    let union = a.len() + b.len() - inter;
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

pub(crate) fn matches_filters(m: &Memory, opts: &SearchOptions) -> bool {
    if !opts.include_inactive && crate::context::inactive(m) {
        return false;
    }
    if let Some(ref k) = opts.kind {
        if !k.trim().is_empty() && !m.kind.eq_ignore_ascii_case(k.trim()) {
            return false;
        }
    }
    if let Some(ref t) = opts.tag {
        let tf = t.trim().to_lowercase();
        if !tf.is_empty()
            && !crate::context::tags(m)
                .any(|tag| tag.to_lowercase() == tf || tag.to_lowercase().contains(&tf))
        {
            return false;
        }
    }
    true
}

fn vec_cosine_quantized(a: &[u8], b: &[u8]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0i64;
    let mut na = 0i64;
    let mut nb = 0i64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xi = x as i8 as i64;
        let yi = y as i8 as i64;
        dot += xi * yi;
        na += xi * xi;
        nb += yi * yi;
    }
    if na == 0 || nb == 0 {
        0.0
    } else {
        (dot as f32 / ((na as f32).sqrt() * (nb as f32).sqrt())).clamp(0.0, 1.0)
    }
}

impl Database {
    /// Detect opposing statements against active memories in the same project and record `contradicts` edges.
    pub fn detect_write_contradictions(
        &self,
        memory: &Memory,
    ) -> Result<Vec<(Memory, f64, String)>> {
        let target_norm = crate::text::normalize_ws_lower(&memory.content);
        let target_tokens = content_tokens(&memory.content);
        if target_tokens.len() < 3 {
            return Ok(Vec::new());
        }
        let target_refs: HashSet<(String, String)> =
            crate::db::extract_code_refs(&memory.content, &memory.tags)
                .into_iter()
                .collect();

        let vec_map: HashMap<String, Vec<u8>> = if Self::has_table(&self.conn, "memory_vecs") {
            let fp = crate::semantic::model_fingerprint();
            if let Some(fp) = fp {
                let mut stmt = self.conn.prepare(
                    "SELECT memory_id, vec FROM memory_vecs WHERE model_fp = ?1",
                )?;
                let rows = stmt.query_map([fp], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.filter_map(|r| r.ok()).collect()
            } else {
                HashMap::new()
            }
        } else {
            HashMap::new()
        };
        let target_vec = vec_map.get(&memory.id);

        let items = self.list_memories(Some(&memory.project_id), i64::MAX as usize)?;
        let mut found: Vec<(Memory, f64, String)> = Vec::new();
        for other in items {
            if other.id == memory.id || crate::context::inactive(&other) {
                continue;
            }
            if crate::text::normalize_ws_lower(&other.content) == target_norm {
                continue;
            }
            let other_tokens = content_tokens(&other.content);
            let lex_sim = jaccard_similarity(&target_tokens, &other_tokens);
            let cos_sim = match (target_vec, vec_map.get(&other.id)) {
                (Some(a), Some(b)) => vec_cosine_quantized(a, b) as f64,
                _ => 0.0,
            };
            let shared_ref = !target_refs.is_empty()
                && crate::db::extract_code_refs(&other.content, &other.tags)
                    .iter()
                    .any(|r| target_refs.contains(r));
            let has_new_diff = target_tokens.iter().any(|t| !other_tokens.contains(t));
            let has_old_diff = other_tokens.iter().any(|t| !target_tokens.contains(t));
            let prescriptive =
                matches!(memory.kind.as_str(), "decision" | "arch" | "pref") && other.kind == memory.kind;
            let sim = lex_sim.max(cos_sim);

            let is_conflict = has_new_diff
                && has_old_diff
                && lex_sim < 0.95
                && ((shared_ref && sim >= 0.35) || (prescriptive && sim >= 0.45));
            if is_conflict {
                let reason = if shared_ref {
                    "diverging values on same code target".to_string()
                } else {
                    "diverging prescriptive facts on same topic".to_string()
                };
                found.push((other, sim, reason));
            }
        }
        found.sort_by(|a, b| b.1.total_cmp(&a.1));
        found.truncate(3);
        for (other, score, _) in &found {
            let _ = self.upsert_memory_edge(&memory.id, &other.id, "contradicts", *score);
        }
        Ok(found)
    }

    pub fn find_duplicates(&self, project_id: Option<&str>) -> Result<Vec<DuplicateGroup>> {
        let pid = project_id.filter(|s| !s.is_empty() && *s != "all");
        let items: Vec<Memory> = self
            .list_all_active_memories()?
            .into_iter()
            .filter(|m| pid.is_none_or(|p| m.project_id == p))
            .collect();

        let mut exact_map: HashMap<(String, String), Vec<Memory>> = HashMap::new();
        for m in &items {
            let key = (m.project_id.clone(), crate::text::normalize_ws_lower(&m.content));
            exact_map.entry(key).or_default().push(m.clone());
        }

        let mut groups = Vec::new();
        let mut grouped_ids: HashSet<String> = HashSet::new();

        for (_, group) in exact_map {
            if group.len() > 1 {
                for m in &group {
                    grouped_ids.insert(m.id.clone());
                }
                groups.push(DuplicateGroup {
                    reason: "exact".to_string(),
                    memories: group,
                });
            }
        }

        // Prefix / high token-overlap check within same project
        let mut by_project: HashMap<String, Vec<(&Memory, HashSet<String>)>> = HashMap::new();
        for m in &items {
            if grouped_ids.contains(&m.id) {
                continue;
            }
            let tokens = content_tokens(&m.content);
            if tokens.len() >= 4 {
                by_project
                    .entry(m.project_id.clone())
                    .or_default()
                    .push((m, tokens));
            }
        }

        for (_, list) in by_project {
            let mut used: HashSet<usize> = HashSet::new();
            for i in 0..list.len() {
                if used.contains(&i) {
                    continue;
                }
                let mut cluster = vec![list[i].0.clone()];
                for j in (i + 1)..list.len() {
                    if used.contains(&j) {
                        continue;
                    }
                    if jaccard_similarity(&list[i].1, &list[j].1) >= 0.72 {
                        used.insert(j);
                        cluster.push(list[j].0.clone());
                    }
                }
                if cluster.len() > 1 {
                    used.insert(i);
                    groups.push(DuplicateGroup {
                        reason: "similar".to_string(),
                        memories: cluster,
                    });
                }
            }
        }

        Ok(groups)
    }

    pub fn find_similar_memories(
        &self,
        project_id: &str,
        content: &str,
        exclude_id: Option<&str>,
        min_sim: f64,
        limit: usize,
    ) -> Result<Vec<(Memory, f64)>> {
        let target_tokens = content_tokens(content);
        if target_tokens.len() < 3 {
            return Ok(Vec::new());
        }
        let items = self.list_memories(Some(project_id), i64::MAX as usize)?;
        let mut scored: Vec<(Memory, f64)> = items
            .into_iter()
            .filter(|m| !crate::context::inactive(m))
            .filter(|m| exclude_id.is_none_or(|id| m.id != id))
            .filter_map(|m| {
                let sim = jaccard_similarity(&target_tokens, &content_tokens(&m.content));
                if sim >= min_sim {
                    Some((m, sim))
                } else {
                    None
                }
            })
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        scored.truncate(limit);
        Ok(scored)
    }

    pub fn search_memories(
        &self,
        query: &str,
        project_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Memory>> {
        Ok(self
            .search_memories_with_options(query, project_id, limit, &SearchOptions::default())?
            .memories)
    }

    pub fn search_memories_with_options(
        &self,
        query: &str,
        project_id: Option<&str>,
        limit: usize,
        opts: &SearchOptions,
    ) -> Result<SearchResult> {
        self.hybrid_search(query, project_id, limit, opts, false)
    }

    /// Require stronger evidence for unsolicited facts in a task briefing.
    pub fn task_memories(&self, query: &str, project_id: &str, limit: usize) -> Result<SearchResult> {
        let opts = SearchOptions { include_inactive: true, ..Default::default() };
        self.hybrid_search(query, Some(project_id), limit, &opts, true)
    }

    fn hybrid_search(
        &self,
        query: &str,
        project_id: Option<&str>,
        limit: usize,
        opts: &SearchOptions,
        briefing: bool,
    ) -> Result<SearchResult> {
        let mut result = self.lexical_search(query, project_id, limit, opts)?;
        if briefing {
            result.filter_briefing(query);
        }
        let trimmed = query.trim();
        if trimmed.is_empty() || limit == 0 || (!result.relaxed && result.memories.len() >= limit) {
            return Ok(result);
        }
        if let Some(mut semantic) = crate::semantic::Query::new(trimmed) {
            if semantic.confidence >= 0.35 {
                let mut candidates = self.list_memories(project_id, 500)?;
                if project_id.is_some_and(|id| id != "global") {
                    candidates.extend(self.list_memories(Some("global"), 500)?);
                }
                let mut seen_cand = HashSet::new();
                candidates.retain(|m| matches_filters(m, opts) && seen_cand.insert(m.id.clone()));

                let has_vecs = Self::has_table(&self.conn, "memory_vecs");
                let cached_vecs: HashMap<String, Vec<u8>> = if has_vecs {
                    let mut out = HashMap::new();
                    if let Ok(mut stmt) = self.conn.prepare(
                        "SELECT memory_id, vec FROM memory_vecs WHERE model_fp = ?1",
                    ) {
                        if let Ok(rows) =
                            stmt.query_map([semantic.fingerprint()], |r| {
                                Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
                            })
                        {
                            for row in rows.flatten() {
                                out.insert(row.0, row.1);
                            }
                        }
                    }
                    out
                } else {
                    HashMap::new()
                };

                let qvec = semantic.query_vector().to_vec();
                let mut cached_cands: Vec<(f32, Memory)> = Vec::new();
                let mut uncached_cands: Vec<Memory> = Vec::new();
                for m in candidates {
                    if let Some(blob) = cached_vecs.get(&m.id) {
                        let dot = crate::semantic::dot_quantized(&qvec, blob);
                        cached_cands.push((dot, m));
                    } else {
                        uncached_cands.push(m);
                    }
                }
                cached_cands.sort_by(|a, b| b.0.total_cmp(&a.0));
                cached_cands.truncate(40);

                let mut sem_hits: Vec<(f32, usize, Memory)> = Vec::new();
                for (_, m) in cached_cands {
                    let (eff, strong) = semantic.memory_similarity(&m);
                    let accepted = if briefing { eff >= 0.55 } else { eff > 0.0 };
                    if accepted {
                        sem_hits.push((eff, strong, m));
                    }
                }
                for m in uncached_cands {
                    let (eff, strong) = semantic.memory_similarity(&m);
                    let accepted = if briefing { eff >= 0.55 } else { eff > 0.0 };
                    if accepted {
                        sem_hits.push((eff, strong, m));
                    }
                }
                sem_hits.sort_by(|a, b| {
                    b.0.total_cmp(&a.0).then_with(|| b.1.cmp(&a.1))
                });
                sem_hits.truncate((limit.saturating_mul(2)).min(20));

                if result.memories.is_empty() {
                    if !sem_hits.is_empty() {
                        result.relaxed = true;
                        result.memories = sem_hits
                            .into_iter()
                            .take(limit.min(8))
                            .map(|(_, _, m)| m)
                            .collect();
                    }
                } else if !result.relaxed {
                    // Keep strict lexical hits first, append strong semantic extras up to limit.
                    let mut existing: HashSet<String> =
                        result.memories.iter().map(|m| m.id.clone()).collect();
                    for (_, _, m) in sem_hits.into_iter().take(5) {
                        if result.memories.len() >= limit {
                            break;
                        }
                        if existing.insert(m.id.clone()) {
                            result.memories.push(m);
                        }
                    }
                } else if !sem_hits.is_empty() {
                    // Fuse relaxed lexical and semantic hits with weighted Reciprocal Rank Fusion.
                    let mut by_id: HashMap<String, Memory> = HashMap::new();
                    let mut rrf: HashMap<String, f64> = HashMap::new();
                    for (rank, m) in result.memories.into_iter().enumerate() {
                        *rrf.entry(m.id.clone()).or_default() += 1.0 / (40.0 + rank as f64);
                        by_id.insert(m.id.clone(), m);
                    }
                    for (rank, (_, _, m)) in sem_hits.into_iter().enumerate() {
                        *rrf.entry(m.id.clone()).or_default() += 0.9 / (40.0 + rank as f64);
                        by_id.entry(m.id.clone()).or_insert(m);
                    }
                    let mut fused: Vec<(f64, Memory)> = by_id
                        .into_iter()
                        .map(|(id, m)| (rrf.get(&id).copied().unwrap_or(0.0), m))
                        .collect();
                    fused.sort_by(|a, b| b.0.total_cmp(&a.0));
                    fused.truncate(limit);
                    result.memories = fused.into_iter().map(|(_, m)| m).collect();
                }
            }
        }
        Ok(result)
    }

    fn lexical_search(
        &self,
        query: &str,
        project_id: Option<&str>,
        limit: usize,
        opts: &SearchOptions,
    ) -> Result<SearchResult> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            let mut items = self.list_memories(project_id, i64::MAX as usize)?;
            items.retain(|m| matches_filters(m, opts));
            items.truncate(limit);
            return Ok(SearchResult {
                memories: items,
                relaxed: false,
                matched_terms: 0,
                total_terms: 0,
            });
        }

        let custom_aliases = load_config().aliases;
        let tokens = crate::context::tokenize_with_aliases(trimmed, &custom_aliases);
        let sig_tokens: Vec<String> = {
            let filtered: Vec<String> = tokens
                .iter()
                .filter(|t| !crate::text::is_noise_token(t))
                .cloned()
                .collect();
            if filtered.is_empty() {
                tokens.clone()
            } else {
                filtered
            }
        };
        let total_terms = tokens.len();
        let ws_terms = trimmed.split_whitespace().count();
        let min_hits = if ws_terms == 1 && sig_tokens.len() > 2 {
            min_relaxed_hits(sig_tokens.len())
        } else {
            min_relaxed_hits(ws_terms)
        };
        let fetch_limit = (limit.saturating_mul(4)).max(40) as i64;

        // Stage 1: strict FTS5 AND with weighted bm25(content=1.0, tags=2.5, kind=0.5)
        let fts_and = build_fts_query_from_tokens(&sig_tokens, " AND ", &custom_aliases, false);
        if !fts_and.is_empty() {
            let mut rows = self.run_fts_query(&fts_and, project_id, trimmed, fetch_limit)?;
            rows.retain(|m| matches_filters(m, opts));
            if !rows.is_empty() {
                rows.truncate(limit);
                return Ok(SearchResult {
                    memories: rows,
                    relaxed: false,
                    matched_terms: total_terms,
                    total_terms,
                });
            }
        }

        // Stage 2: relaxed FTS5 OR (with secondary stemming) gated by minimum term coverage
        if sig_tokens.len() > 1 {
            let fts_or = build_fts_query_from_tokens(&sig_tokens, " OR ", &custom_aliases, true);
            if !fts_or.is_empty() {
                let mut rows = self.run_fts_query(&fts_or, project_id, trimmed, fetch_limit)?;
                rows.retain(|m| matches_filters(m, opts));
                let mut scored: Vec<(usize, i32, Memory)> = rows
                    .into_iter()
                    .filter_map(|m| {
                        let (score, hits) = score_with_stems(
                            &m,
                            trimmed,
                            &sig_tokens,
                            &custom_aliases,
                        );
                        (hits >= min_hits).then_some((hits, score, m))
                    })
                    .collect();
                if !scored.is_empty() {
                    let max_hits = scored.iter().map(|(h, _, _)| *h).max().unwrap_or(0);
                    scored.sort_by_key(|(hits, score, _)| std::cmp::Reverse((*hits, *score)));
                    scored.truncate(limit);
                    return Ok(SearchResult {
                        memories: scored.into_iter().map(|(_, _, m)| m).collect(),
                        relaxed: true,
                        matched_terms: max_hits.min(total_terms),
                        total_terms,
                    });
                }
            }
        }

        // Stage 3: literal LIKE fallback (preserves punctuation like AGENTS.md / E0308)
        let mut like_rows = self.run_like_query(trimmed, project_id, fetch_limit)?;
        like_rows.retain(|m| matches_filters(m, opts));
        if !like_rows.is_empty() {
            like_rows.truncate(limit);
            return Ok(SearchResult {
                memories: like_rows,
                relaxed: false,
                matched_terms: total_terms,
                total_terms,
            });
        }

        // Stage 4: per-token LIKE fallback gated by minimum term coverage
        if !sig_tokens.is_empty() {
            let mut seen = HashSet::new();
            let mut merged = Vec::new();
            for tok in &sig_tokens {
                for m in self.run_like_query(tok, project_id, fetch_limit)? {
                    if matches_filters(&m, opts) && seen.insert(m.id.clone()) {
                        merged.push(m);
                    }
                }
            }
            let mut scored: Vec<(usize, i32, Memory)> = merged
                .into_iter()
                .filter_map(|m| {
                    let (score, hits) =
                        score_with_stems(&m, trimmed, &sig_tokens, &custom_aliases);
                    (hits >= min_hits).then_some((hits, score, m))
                })
                .collect();
            if !scored.is_empty() {
                let max_hits = scored.iter().map(|(h, _, _)| *h).max().unwrap_or(0);
                scored.sort_by_key(|(hits, score, _)| std::cmp::Reverse((*hits, *score)));
                scored.truncate(limit);
                return Ok(SearchResult {
                    memories: scored.into_iter().map(|(_, _, m)| m).collect(),
                    relaxed: sig_tokens.len() > 1,
                    matched_terms: max_hits.min(total_terms),
                    total_terms,
                });
            }
        }

        // Stage 5: bounded Damerau-Levenshtein typo recovery when lexical stages found nothing
        let typo_terms: Vec<&str> = sig_tokens
            .iter()
            .map(String::as_str)
            .filter(|t| t.chars().count() >= 4)
            .collect();
        if !typo_terms.is_empty() {
            let mut candidates = self.list_memories(project_id, 1000)?;
            if project_id.is_some_and(|id| id != "global") {
                candidates.extend(self.list_memories(Some("global"), 1000)?);
            }
            let mut seen = HashSet::new();
            let mut scored: Vec<(usize, Memory)> = Vec::new();
            for m in candidates {
                if !matches_filters(&m, opts) || !seen.insert(m.id.clone()) {
                    continue;
                }
                let doc_words: HashSet<String> = format!("{} {}", m.content, m.tags)
                    .to_lowercase()
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|w| w.chars().count() >= 4)
                    .map(str::to_string)
                    .collect();
                let mut hits = 0usize;
                for tok in &typo_terms {
                    let max_d = if tok.chars().count() >= 7 { 2 } else { 1 };
                    if doc_words.contains(*tok)
                        || doc_words
                            .iter()
                            .any(|w| crate::text::damerau_levenshtein(tok, w, max_d).is_some())
                    {
                        hits += 1;
                    }
                }
                if hits >= min_relaxed_hits(typo_terms.len()) {
                    scored.push((hits, m));
                }
            }
            if !scored.is_empty() {
                let max_hits = scored.iter().map(|(h, _)| *h).max().unwrap_or(0);
                scored.sort_by_key(|(h, _)| std::cmp::Reverse(*h));
                scored.truncate(limit);
                return Ok(SearchResult {
                    memories: scored.into_iter().map(|(_, m)| m).collect(),
                    relaxed: true,
                    matched_terms: max_hits.min(total_terms),
                    total_terms,
                });
            }
        }

        Ok(SearchResult {
            memories: Vec::new(),
            relaxed: false,
            matched_terms: 0,
            total_terms,
        })
    }

    fn run_fts_query(
        &self,
        fts_query: &str,
        project_id: Option<&str>,
        raw_query: &str,
        limit: i64,
    ) -> Result<Vec<Memory>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id,m.project_id,m.kind,m.content,m.tags,m.source_agent,m.created_at,m.updated_at,m.deleted_at
             FROM memories_fts JOIN memories m ON m.rowid=memories_fts.rowid
             WHERE memories_fts MATCH ?1 AND m.deleted_at IS NULL
             AND (?2 IS NULL OR m.project_id=?2 OR m.project_id='global')
             ORDER BY (instr(lower(m.content),lower(?3))>0 OR instr(lower(m.tags),lower(?3))>0) DESC,
                      bm25(memories_fts, 1.0, 2.5, 0.5), m.updated_at DESC LIMIT ?4",
        )?;
        let rows = stmt
            .query_map(params![fts_query, project_id, raw_query, limit], row_to_memory)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn run_like_query(
        &self,
        term: &str,
        project_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Memory>> {
        let like = format!("%{}%", escape_like(term));
        let mut stmt = self.conn.prepare(
            "SELECT id, project_id, kind, content, tags, source_agent, created_at, updated_at, deleted_at
             FROM memories
             WHERE deleted_at IS NULL
               AND (?2 IS NULL OR project_id = ?2 OR project_id = 'global')
               AND (content LIKE ?1 ESCAPE '\\' OR tags LIKE ?1 ESCAPE '\\')
             ORDER BY updated_at DESC
             LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(params![like, project_id, limit], row_to_memory)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}

fn min_relaxed_hits(total: usize) -> usize {
    if total <= 2 {
        1
    } else {
        (total * 2).div_ceil(5).max(2)
    }
}

fn score_with_stems(
    m: &Memory,
    trimmed: &str,
    tokens: &[String],
    custom_aliases: &HashMap<String, String>,
) -> (i32, usize) {
    let (mut score, mut hits) = crate::context::score_memory_with_aliases(
        m,
        trimmed,
        tokens,
        &[],
        None,
        custom_aliases,
    );
    let text = format!("{} {}", m.content.to_lowercase(), m.tags.to_lowercase());
    let mut stem_hits = 0usize;
    for tok in tokens {
        if text.contains(tok.as_str()) {
            continue;
        }
        if let Some(stem) = crate::text::stem_prefix(tok) {
            if text.contains(&stem) {
                stem_hits += 1;
                score += 6;
            }
        }
    }
    hits += stem_hits;
    (score, hits)
}

fn build_fts_query_from_tokens(
    tokens: &[String],
    joiner: &str,
    custom: &HashMap<String, String>,
    include_stems: bool,
) -> String {
    tokens
        .iter()
        .filter(|s| s.chars().any(char::is_alphanumeric))
        .map(|s| {
            let term = format!("\"{}\"*", s.replace('"', "\"\""));
            let mut parts = vec![term];
            if include_stems {
                if let Some(stem) = crate::text::stem_prefix(s) {
                    parts.push(format!("\"{}\"*", stem.replace('"', "\"\"")));
                }
            }
            for a in crate::context::expand_aliases(s, custom) {
                parts.push(format!("\"{}\"*", a.replace('"', "\"\"")));
            }
            if parts.len() == 1 {
                parts.pop().unwrap()
            } else {
                format!("({})", parts.join(" OR "))
            }
        })
        .collect::<Vec<_>>()
        .join(joiner)
}
