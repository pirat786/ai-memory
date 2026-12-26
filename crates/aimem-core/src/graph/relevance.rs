use super::*;
use crate::context::{expand_aliases, tokenize_with_aliases};
use std::collections::{BTreeMap, HashSet};

#[derive(Default)]
pub struct RelatedCode {
    pub definitions: Vec<String>,
    pub edges: Vec<String>,
    pub tests: Vec<String>,
    pub paths: Vec<String>,
}

struct Concept {
    aliases: Vec<String>,
    evidence: HashMap<String, i32>,
    occurrences: HashMap<String, Vec<u32>>,
    literals: HashMap<String, Vec<u32>>,
}

struct VocabInfo {
    file_count: usize,
    dfs: HashMap<String, usize>,
    has_vocab: bool,
}

fn load_vocab(
    c: &Connection,
    terms: &[String],
    mem: Option<&super::memcache::ProjectMemCache>,
) -> VocabInfo {
    if let Some(mc) = mem {
        if !mc.vocab.is_empty() {
            let mut dfs = HashMap::new();
            for t in terms {
                if let Some(&df) = mc.vocab.get(t) {
                    dfs.insert(t.clone(), df);
                }
            }
            return VocabInfo {
                file_count: mc.file_count,
                dfs,
                has_vocab: true,
            };
        }
    }
    let file_count = c
        .query_row("SELECT count(*) FROM files", [], |r| r.get::<_, usize>(0))
        .unwrap_or(0);
    let has_vocab = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='vocab')
             AND EXISTS(SELECT 1 FROM vocab LIMIT 1)",
            [],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false);
    let mut dfs = HashMap::new();
    if has_vocab {
        if let Ok(mut stmt) = c.prepare_cached("SELECT df FROM vocab WHERE term = ?1") {
            for t in terms {
                if let Ok(df) = stmt.query_row([t], |r| r.get::<_, usize>(0)) {
                    dfs.insert(t.clone(), df);
                }
            }
        }
    }
    VocabInfo {
        file_count,
        dfs,
        has_vocab,
    }
}

fn recover_typo(c: &Connection, term: &str) -> Option<String> {
    if !term.is_ascii() {
        return None;
    }
    let len = term.chars().count();
    if len < 4 {
        return None;
    }
    let first = term.chars().next()?.to_string();
    let max_dist = if len >= 7 { 2 } else { 1 };
    let lo = len.saturating_sub(max_dist) as i64;
    let hi = (len + max_dist) as i64;
    let mut stmt = c
        .prepare_cached(
            "SELECT term, df FROM vocab
             WHERE length(term) BETWEEN ?1 AND ?2 AND substr(term, 1, 1) = ?3
             ORDER BY df DESC LIMIT 250",
        )
        .ok()?;
    let rows = stmt
        .query_map(params![lo, hi, first], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?))
        })
        .ok()?;
    let mut best: Option<(usize, usize, String)> = None;
    for row in rows.flatten() {
        let (cand, df) = row;
        if let Some(d) = crate::text::damerau_levenshtein(term, &cand, max_dist) {
            let take = match &best {
                None => true,
                Some((bd, bdf, _)) => d < *bd || (d == *bd && df > *bdf),
            };
            if take {
                best = Some((d, df, cand));
            }
        }
    }
    best.map(|(_, _, w)| w)
}

fn fts_has_body_column(c: &Connection, mem: Option<&super::memcache::ProjectMemCache>) -> bool {
    if let Some(mc) = mem {
        return mc.has_fts_body;
    }
    c.query_row(
        "SELECT sql FROM sqlite_master WHERE type='table' AND name='files_fts'",
        [],
        |r| r.get::<_, String>(0),
    )
    .is_ok_and(|sql| sql.contains("body"))
}

fn needle_paths_from_fts(c: &Connection, needles: &[&str]) -> Vec<String> {
    let mut clauses = Vec::new();
    for needle in needles {
        let cleaned = needle.trim();
        if cleaned.is_empty() || !cleaned.chars().any(char::is_alphanumeric) {
            continue;
        }
        clauses.push(format!("\"{}\"*", cleaned.replace('"', "\"\"")));
    }
    if clauses.is_empty() {
        return Vec::new();
    }
    let query = clauses.join(" OR ");
    let Ok(mut stmt) = c.prepare_cached(
        "SELECT f.path FROM files_fts
         JOIN files f ON f.id = files_fts.file_id
         WHERE files_fts MATCH ?1
         ORDER BY bm25(files_fts, 0.0, 3.5, 2.5, 1.5, 0.9)
         LIMIT 48",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([query], |r| r.get::<_, String>(0)) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

fn build_concepts(
    c: &Connection,
    root: &Path,
    query: &str,
    mem: Option<&super::memcache::ProjectMemCache>,
) -> (Vec<Concept>, VocabInfo) {
    let custom = crate::db::load_config().aliases;
    let raw_terms = tokenize_with_aliases(query, &custom);
    let vocab = load_vocab(c, &raw_terms, mem);

    let mut groups: Vec<_> = raw_terms
        .into_iter()
        .map(|term| {
            let mut aliases = expand_aliases(&term, &custom);
            aliases.insert(0, term.clone());
            if let Some(stem) = crate::text::stem_prefix(&term) {
                if !aliases.contains(&stem) {
                    aliases.push(stem);
                }
            }
            if vocab.has_vocab
                && vocab.dfs.len() < 2
                && !vocab.dfs.contains_key(&term)
                && term.is_ascii()
                && term.chars().count() >= 4
            {
                if let Some(fixed) = recover_typo(c, &term) {
                    if !aliases.contains(&fixed) {
                        aliases.push(fixed);
                    }
                }
            }
            Concept {
                aliases,
                evidence: HashMap::new(),
                occurrences: HashMap::new(),
                literals: HashMap::new(),
            }
        })
        .collect();

    let prefixes: Vec<String> = groups
        .iter()
        .map(|group| {
            let word = &group.aliases[0];
            let length = word.chars().count();
            if length < 4 {
                return String::new();
            }
            // Permit inflected endings without mapping a stem to any domain-specific word.
            word.chars()
                .take(if word.is_ascii() {
                    length
                } else {
                    (length * 3 / 4).max(4)
                })
                .collect()
        })
        .collect();

    let mut ranked_needles: Vec<(usize, &str)> = prefixes
        .iter()
        .zip(&groups)
        .filter(|(p, _)| !p.is_empty())
        .map(|(p, g)| {
            let df = vocab.dfs.get(&g.aliases[0]).copied().unwrap_or(0);
            (df, p.as_str())
        })
        .collect();
    ranked_needles.sort_by_key(|(df, _)| *df);

    // Only grep rare needles; let files_fts + pre-indexed vectors handle broad matches.
    let active_needles: Vec<&str> = ranked_needles
        .iter()
        .filter(|(df, _)| !vocab.has_vocab || *df <= 32)
        .map(|(_, s)| *s)
        .collect();

    let paths = if active_needles.is_empty() {
        Vec::new()
    } else if vocab.has_vocab && fts_has_body_column(c, mem) {
        let fts_paths = needle_paths_from_fts(c, &active_needles);
        if !fts_paths.is_empty() {
            fts_paths
        } else {
            engine::matching_any(root, &active_needles)
        }
    } else {
        engine::matching_any(root, &active_needles)
    };

    if paths.len() > 64 && vocab.has_vocab {
        return (groups, vocab);
    }
    if paths.len() > 512 {
        return (groups, vocab);
    }

    for path in paths {
        if stamp(root, &path).is_none() {
            continue;
        }
        let Ok(source) = fs::read_to_string(root.join(&path)) else {
            continue;
        };
        let lower = source.to_lowercase();
        let source_lines: Vec<_> = lower.lines().collect();
        for (group, prefix) in groups.iter_mut().zip(&prefixes) {
            if prefix.is_empty() || !lower.contains(prefix) {
                continue;
            }
            let mut metadata = false;
            let mut literals = Vec::new();
            let lines: Vec<_> = source_lines
                .iter()
                .enumerate()
                .filter(|(_, line)| line.contains(prefix))
                .map(|(index, line)| {
                    // Decorators belong to the following definition, not the preceding body.
                    let mut position = index;
                    if path.ends_with(".py") && line.trim_start().starts_with('@') {
                        metadata = true;
                        while position + 1 < source_lines.len()
                            && source_lines[position].trim_start().starts_with('@')
                        {
                            position += 1;
                        }
                    }
                    if line
                        .split(|ch: char| !ch.is_alphanumeric())
                        .any(|word| word == group.aliases[0])
                    {
                        literals.push(position as u32 + 1);
                    }
                    position as u32 + 1
                })
                .take(512)
                .collect();
            let count = lines.len().min(4) as i32;
            group.occurrences.insert(path.clone(), lines);
            let exact = lower.contains(&group.aliases[0]);
            if !literals.is_empty() {
                group.literals.insert(path.clone(), literals);
            }
            group.evidence.insert(
                path.clone(),
                count + if exact { 4 } else { 1 } + if metadata { 5 } else { 0 },
            );
        }
    }
    for group in &mut groups {
        let frequency = group.evidence.len();
        let rarity = 5i32.saturating_sub(frequency.max(1).ilog2() as i32).max(0);
        for weight in group.evidence.values_mut() {
            *weight += rarity;
        }
    }
    (groups, vocab)
}

fn build_files_fts_scores(
    c: &Connection,
    concepts: &[Concept],
    mem: Option<&super::memcache::ProjectMemCache>,
) -> HashMap<i64, i32> {
    let mut scores = HashMap::new();
    let has_fts = if let Some(mc) = mem {
        mc.has_fts_body || !mc.vocab.is_empty()
    } else {
        c.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='files_fts')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false)
    };
    if !has_fts || concepts.is_empty() {
        return scores;
    }

    let clauses: Vec<String> = concepts
        .iter()
        .filter(|g| !crate::text::is_noise_token(&g.aliases[0]))
        .map(|g| {
            let mut parts: Vec<String> = Vec::new();
            for a in g.aliases.iter().take(4) {
                if a.chars().any(char::is_alphanumeric) {
                    parts.push(format!("\"{}\"*", a.replace('"', "\"\"")));
                }
            }
            if parts.len() == 1 {
                parts.pop().unwrap()
            } else {
                format!("({})", parts.join(" OR "))
            }
        })
        .collect();
    if clauses.is_empty() {
        return scores;
    }

    let has_body_col = fts_has_body_column(c, mem);
    let sql = if has_body_col {
        "SELECT file_id, bm25(files_fts, 0.0, 3.5, 2.5, 1.5, 0.9)
         FROM files_fts
         WHERE files_fts MATCH ?1
         ORDER BY bm25(files_fts, 0.0, 3.5, 2.5, 1.5, 0.9)
         LIMIT 80"
    } else {
        "SELECT file_id, bm25(files_fts, 0.0, 3.0, 2.0, 1.2)
         FROM files_fts
         WHERE files_fts MATCH ?1
         ORDER BY bm25(files_fts, 0.0, 3.0, 2.0, 1.2)
         LIMIT 80"
    };

    let run_query = |q: &str, bonus: i32, map: &mut HashMap<i64, i32>| {
        if let Ok(mut stmt) = c.prepare_cached(sql) {
            if let Ok(rows) = stmt.query_map([q], |r| r.get::<_, i64>(0)) {
                for (rank, fid) in rows.flatten().enumerate() {
                    let rrf = ((bonus as f32) * 35.0 / (25.0 + rank as f32)).round() as i32;
                    let slot = map.entry(fid).or_default();
                    *slot = (*slot).max(rrf);
                }
            }
        }
    };

    if clauses.len() > 1 {
        let and_q = clauses.join(" AND ");
        run_query(&and_q, 50, &mut scores);
    }
    let or_q = clauses.join(" OR ");
    run_query(&or_q, 26, &mut scores);
    scores
}

fn load_preindexed_vectors(
    c: &Connection,
    model: &crate::semantic::Query,
    mem: Option<&super::memcache::ProjectMemCache>,
) -> Option<(HashMap<i64, f32>, HashMap<i64, f32>)> {
    let qv = model.query_vector();
    if let Some(mc) = mem {
        if mc.vec_model == model.fingerprint() && !mc.file_vecs.is_empty() {
            let mut file_sims = HashMap::with_capacity(mc.file_vecs.len());
            for (id, blob) in &mc.file_vecs {
                file_sims.insert(*id, crate::semantic::dot_quantized(qv, blob));
            }
            let mut node_sims = HashMap::with_capacity(mc.node_vecs.len());
            for (id, blob) in &mc.node_vecs {
                node_sims.insert(*id, crate::semantic::dot_quantized(qv, blob));
            }
            return Some((file_sims, node_sims));
        }
        return None;
    }
    let stored_fp: String = c
        .query_row("SELECT value FROM meta_kv WHERE key='vec_model'", [], |r| {
            r.get(0)
        })
        .ok()?;
    if stored_fp != model.fingerprint() {
        return None;
    }
    let qv = model.query_vector();
    let mut file_sims = HashMap::new();
    {
        let mut stmt = c.prepare_cached("SELECT file, vec FROM file_vecs").ok()?;
        let mut rows = stmt.query([]).ok()?;
        while let Ok(Some(r)) = rows.next() {
            let id: i64 = r.get(0).ok()?;
            let blob = r.get_ref(1).ok()?.as_blob().ok()?;
            file_sims.insert(id, crate::semantic::dot_quantized(qv, blob));
        }
    }
    if file_sims.is_empty() {
        return None;
    }
    let mut node_sims = HashMap::new();
    {
        let mut stmt = c.prepare_cached("SELECT node_rowid, vec FROM node_vecs").ok()?;
        let mut rows = stmt.query([]).ok()?;
        while let Ok(Some(r)) = rows.next() {
            let id: i64 = r.get(0).ok()?;
            let blob = r.get_ref(1).ok()?.as_blob().ok()?;
            node_sims.insert(id, crate::semantic::dot_quantized(qv, blob));
        }
    }
    Some((file_sims, node_sims))
}

fn strength(text: &str, terms: &[String]) -> i32 {
    terms
        .iter()
        .map(|term| {
            if text == term {
                return 6;
            }
            if !text.contains(term) {
                return 0;
            }
            if text
                .split(|c: char| !c.is_alphanumeric())
                .any(|s| s == term)
            {
                4
            } else if term.chars().count() > 2 {
                2
            } else {
                0
            }
        })
        .max()
        .unwrap_or_default()
}

#[derive(Debug)]
struct Hit {
    score: i32,
    file: String,
    name: String,
    line: u32,
    test: bool,
}

fn compute_path_scores(file: &str, concepts: &[Concept]) -> Vec<i32> {
    let lower = file.to_lowercase();
    let stem = Path::new(&lower)
        .file_stem()
        .and_then(|v| v.to_str())
        .unwrap_or("");
    concepts
        .iter()
        .map(|group| {
            let exact_stem = stem.len() >= 3 && group.aliases.iter().any(|a| a == stem);
            let lexical = strength(stem, &group.aliases)
                .max(strength(&lower, &group.aliases).min(3))
                + if exact_stem { 6 } else { 0 };
            lexical + group.evidence.get(file).copied().unwrap_or_default()
        })
        .collect()
}

type PreindexedVecs = (HashMap<i64, f32>, HashMap<i64, f32>);

#[allow(clippy::too_many_arguments)]
fn score_node(
    file_id: i64,
    file: &str,
    node_rowid: i64,
    name: &str,
    lower: &str,
    line: u32,
    end: u32,
    path_scores: &[i32],
    concepts: &[Concept],
    fts_scores: &HashMap<i64, i32>,
    literal: &str,
    ambiguous: &HashSet<String>,
    file_count: usize,
    preindexed: Option<&PreindexedVecs>,
    semantic: Option<&mut crate::semantic::Query>,
    file_similarity: &mut HashMap<String, (f32, Vec<f32>)>,
) -> (i32, bool) {
    let mut score = 0;
    let mut coverage = 0;
    for (concept, path) in concepts.iter().zip(path_scores) {
        let label = strength(lower, &concept.aliases);
        if label + *path > 0 {
            coverage += 1;
        }
        let start_score = score;
        score += label * 3 + *path * 2;
        if let Some(lines) = concept.occurrences.get(file) {
            let first = lines.partition_point(|position| *position < line);
            if let Some(position) = lines.get(first).filter(|position| **position < end) {
                score += 12 + 8i32.saturating_sub((position - line) as i32).max(0);
            }
        }
        // A whole word in a small set of documents carries more evidence than a prefix.
        if let Some(positions) = concept.literals.get(file) {
            let first = positions.partition_point(|position| *position < line);
            if positions.get(first).is_some_and(|position| *position < end) {
                let ratio = (file_count + 1) as f32 / (concept.literals.len() + 1) as f32;
                score += (ratio.log2().max(0.) * 9.) as i32;
            }
        }
        // Attenuate evidence shared across many source files without discarding identifiers.
        if file_count > 1 && concept.evidence.len() > 1 {
            let fraction = concept.evidence.len() as f32 / file_count as f32;
            score = start_score + ((score - start_score) as f32 / (1. + fraction * 4.)) as i32;
        }
    }
    if let Some(&fts_bonus) = fts_scores.get(&file_id) {
        score += fts_bonus;
    }
    let exact_literal = lower == literal || file.eq_ignore_ascii_case(literal);
    if exact_literal {
        score += 200;
    }
    let mut cov_cand = false;
    if let Some((ref fvecs, ref nvecs)) = preindexed {
        let p_sim = fvecs.get(&file_id).copied().unwrap_or(0.0);
        let s_sim = nvecs.get(&node_rowid).copied().unwrap_or(0.0);
        let sim = (s_sim * 0.72 + p_sim * 0.28).max(p_sim * 0.88);
        if sim >= 0.33 {
            score += ((sim - 0.25) * 210.) as i32;
            cov_cand = true;
        } else if score > 0 && p_sim >= 0.25 {
            cov_cand = true;
        }
    } else if let Some(model) = semantic {
        let (path_sim, parts) = file_similarity.entry(file.to_string()).or_insert_with(|| {
            let path = Path::new(file).with_extension("");
            let parts: Vec<_> = path
                .iter()
                .rev()
                .take(3)
                .filter_map(|s| s.to_str())
                .collect();
            let label = parts.join(" ");
            (model.similarity(&label), model.coverage(&label, Vec::new()))
        });
        let symbol_sim = model.similarity(name);
        let similarity = (symbol_sim * 0.75 + *path_sim * 0.25).max(*path_sim * 0.85);
        let cov = model.coverage(name, parts.clone());
        let matching: Vec<_> = cov.iter().copied().filter(|value| *value >= 0.4).collect();
        if matching.len() >= 2 {
            score += (matching.iter().sum::<f32>() * 100. / cov.len() as f32) as i32;
        }
        if similarity >= 0.33 {
            score += ((similarity - 0.25) * 210.) as i32;
        }
    }
    score += coverage * 18;
    if !exact_literal {
        if ambiguous.contains(&lower.to_ascii_lowercase()) {
            score -= 10;
        }
        if lower.len() <= 3 {
            score -= 10;
        }
    }
    (score, cov_cand)
}

fn candidates(
    c: &Connection,
    concepts: &[Concept],
    vocab: &VocabInfo,
    fts_scores: &HashMap<i64, i32>,
    literal: &str,
    ambiguous: &HashSet<String>,
    mem: Option<&super::memcache::ProjectMemCache>,
) -> Result<Vec<Hit>> {
    let mut semantic = crate::semantic::Query::new(literal).filter(|q| q.confidence >= 0.35);
    let preindexed = semantic
        .as_ref()
        .and_then(|model| load_preindexed_vectors(c, model, mem));
    let mut file_similarity = HashMap::new();
    let file_count = vocab.file_count;
    let mut hits = Vec::new();
    let mut cov_candidates: Vec<usize> = Vec::new();

    if let Some(mc) = mem {
        let mut path_scores_vec: Vec<Option<Vec<i32>>> = vec![None; mc.files.len()];
        let mut next_line_vec: Vec<u32> = vec![u32::MAX; mc.files.len()];
        for node in &mc.nodes {
            let file = &mc.files[node.file_idx];
            // The index stores starts only. Stop at the next definition in this file.
            let end = std::mem::replace(&mut next_line_vec[node.file_idx], node.line);
            let path_scores = path_scores_vec[node.file_idx]
                .get_or_insert_with(|| compute_path_scores(file, concepts));
            let (score, cov_cand) = score_node(
                node.file_id,
                file,
                node.node_rowid,
                &node.name,
                &node.lower_name,
                node.line,
                end,
                path_scores,
                concepts,
                fts_scores,
                literal,
                ambiguous,
                file_count,
                preindexed.as_ref(),
                semantic.as_mut(),
                &mut file_similarity,
            );
            if cov_cand {
                cov_candidates.push(hits.len());
            }
            hits.push(Hit {
                score,
                file: file.clone(),
                name: node.name.clone(),
                line: node.line,
                test: node.is_test,
            });
        }
    } else {
        let mut current_file = String::new();
        let mut current_next_line = u32::MAX;
        let mut current_path_scores: Vec<i32> = Vec::new();
        let mut current_is_test = false;
        let mut stmt = c.prepare(
            "SELECT f.id, f.path, n.rowid, n.name, n.line
             FROM nodes n JOIN files f ON n.file = f.id
             ORDER BY f.path, n.line DESC, n.name",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, u32>(4)?,
            ))
        })?;
        for row in rows {
            let (file_id, file, node_rowid, name, line) = row?;
            // The query is ORDER BY f.path, n.line DESC; track current file instead of cloning into HashMaps.
            if file != current_file {
                current_path_scores = compute_path_scores(&file, concepts);
                current_is_test = query::is_test_path(&file);
                current_next_line = u32::MAX;
                current_file = file;
            }
            let end = current_next_line;
            current_next_line = line;
            let lower = name.to_lowercase();
            let (score, cov_cand) = score_node(
                file_id,
                &current_file,
                node_rowid,
                &name,
                &lower,
                line,
                end,
                &current_path_scores,
                concepts,
                fts_scores,
                literal,
                ambiguous,
                file_count,
                preindexed.as_ref(),
                semantic.as_mut(),
                &mut file_similarity,
            );
            if cov_cand {
                cov_candidates.push(hits.len());
            }
            hits.push(Hit {
                score,
                file: current_file.clone(),
                name,
                line,
                test: current_is_test,
            });
        }
    }

    // Apply late-interaction term coverage only to the top candidates on the pre-indexed fast path.
    if preindexed.is_some() {
        if let Some(model) = semantic.as_mut() {
            cov_candidates.sort_by_key(|&i| std::cmp::Reverse(hits[i].score));
            cov_candidates.truncate(120);
            let mut path_parts_cache: HashMap<String, Vec<f32>> = HashMap::new();
            for idx in cov_candidates {
                let hit = &mut hits[idx];
                let parts = path_parts_cache
                    .entry(hit.file.clone())
                    .or_insert_with(|| {
                        let path = Path::new(&hit.file).with_extension("");
                        let label = path
                            .iter()
                            .rev()
                            .take(3)
                            .filter_map(|s| s.to_str())
                            .collect::<Vec<_>>()
                            .join(" ");
                        model.ensure_words_cached(&label);
                        model.coverage(&label, Vec::new())
                    });
                model.ensure_words_cached(&hit.name);
                let cov = model.coverage(&hit.name, parts.clone());
                let matching: Vec<_> = cov.iter().copied().filter(|v| *v >= 0.4).collect();
                if matching.len() >= 2 {
                    hit.score += (matching.iter().sum::<f32>() * 100. / cov.len() as f32) as i32;
                }
            }
        }
    }

    hits.sort_by_key(|h| (std::cmp::Reverse(h.score), h.line));
    Ok(hits)
}

#[derive(Default)]
struct TestEvidence {
    modules: HashMap<String, i32>,
    calls: HashMap<&'static str, HashMap<String, i32>>,
}

fn test_evidence(
    c: &Connection,
    root: &Path,
    hits: &[Hit],
    concepts: &[Concept],
) -> Result<TestEvidence> {
    let mut evidence = TestEvidence::default();
    let mut calls = c.prepare_cached("SELECT DISTINCT dst FROM calls JOIN files ON calls.file=files.id WHERE path=?1 AND src=?2 LIMIT 64")?;
    for test in hits.iter().filter(|hit| hit.test && hit.score > 0).take(12) {
        for row in calls.query_map(params![test.file, test.name], |row| row.get::<_, String>(0))? {
            evidence
                .calls
                .entry(query::lang_family(&test.file))
                .or_default()
                .entry(row?)
                .or_insert(test.score);
        }
    }
    let mut seen = HashSet::new();
    let modules = &mut evidence.modules;
    for hit in hits
        .iter()
        .filter(|h| h.score > 0 && h.test && h.file.ends_with(".py"))
    {
        if !seen.insert(&hit.file) {
            continue;
        }
        if seen.len() > 6 {
            break;
        }
        if stamp(root, &hit.file).is_none() {
            continue;
        }
        let Ok(body) = fs::read_to_string(root.join(&hit.file)) else {
            continue;
        };
        let anchors: i32 = concepts
            .iter()
            .filter_map(|term| term.evidence.get(&hit.file))
            .sum();
        let weight = 10 + anchors * 2;
        let references: HashSet<_> = body
            .lines()
            .filter(|line| !line.trim_start().starts_with("from "))
            .flat_map(|line| line.split(|ch: char| !ch.is_alphanumeric() && ch != '_'))
            .collect();
        for line in body.lines().map(str::trim).take(200) {
            if let Some((package, items)) = line
                .strip_prefix("from ")
                .and_then(|s| s.split_once(" import "))
            {
                let package = package.replace('.', "/");
                for item in items
                    .split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                {
                    let (name, binding) = item.split_once(" as ").unwrap_or((item, item));
                    if !references.contains(binding) {
                        continue;
                    }
                    // A referenced submodule narrows the target more than a package import.
                    modules.entry(format!("/{package}.py")).or_insert(weight);
                    modules
                        .entry(format!("/{package}/{name}.py"))
                        .or_insert(weight + hit.score / 2);
                }
            }
        }
    }
    Ok(evidence)
}

fn dependency_coherence_neighbors(
    c: &Connection,
    hits: &[Hit],
    ambiguous: &HashSet<String>,
) -> HashSet<(String, &'static str)> {
    let mut neighbors = HashSet::new();
    let mut out_stmt = c
        .prepare_cached(
            "SELECT DISTINCT dst FROM calls JOIN files ON calls.file=files.id
             WHERE path=?1 AND src=?2 LIMIT 24",
        )
        .ok();
    let mut in_stmt = c
        .prepare_cached(
            "SELECT DISTINCT label FROM calls JOIN files ON calls.file=files.id
             WHERE dst=?1 AND path!=?2 LIMIT 24",
        )
        .ok();
    for seed in hits.iter().filter(|h| !h.test && h.score > 20).take(6) {
        let fam = query::lang_family(&seed.file);
        if let Some(stmt) = out_stmt.as_mut() {
            if let Ok(rows) = stmt.query_map(params![seed.file, seed.name], |r| r.get::<_, String>(0)) {
                for dst in rows.flatten() {
                    let key = dst.to_ascii_lowercase();
                    if !ambiguous.contains(&key) {
                        neighbors.insert((key, fam));
                    }
                }
            }
        }
        if !ambiguous.contains(&seed.name.to_ascii_lowercase()) {
            if let Some(stmt) = in_stmt.as_mut() {
                if let Ok(rows) = stmt.query_map(params![seed.name, seed.file], |r| r.get::<_, String>(0)) {
                    for src in rows.flatten() {
                        let key = src.to_ascii_lowercase();
                        if !ambiguous.contains(&key) {
                            neighbors.insert((key, fam));
                        }
                    }
                }
            }
        }
    }
    neighbors
}

fn links(
    c: &Connection,
    hit: &Hit,
    ambiguous: &HashSet<String>,
    related: &mut RelatedCode,
    tests: &mut BTreeMap<String, i32>,
) -> Result<()> {
    let mut test_edge = None;
    let previous = related.edges.len();
    let mut incoming = c.prepare_cached(
        "SELECT DISTINCT path,label FROM calls JOIN files ON calls.file=files.id
        WHERE dst=?1 AND path!=?2 ORDER BY path,label LIMIT 40",
    )?;
    for row in incoming.query_map(params![hit.name, hit.file], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let (path, caller) = row?;
        if query::lang_family(&path) != query::lang_family(&hit.file) {
            continue;
        }
        let qualifier = if ambiguous.contains(&hit.name.to_ascii_lowercase()) {
            " [ambiguous]"
        } else {
            ""
        };
        if query::is_test_path(&path) {
            test_edge
                .get_or_insert_with(|| format!("{caller} -> {} ({path}){qualifier}", hit.name));
            let score = tests.entry(path).or_default();
            *score = (*score).max((hit.score - 5).min(60));
        } else if related.edges.len() == previous
            && (qualifier.is_empty() || caller.to_lowercase().contains(&hit.name.to_lowercase()))
        {
            related
                .edges
                .push(format!("{caller} -> {} ({path}){qualifier}", hit.name));
        }
    }
    if related.edges.len() == previous {
        if let Some(edge) = test_edge {
            related.edges.push(edge)
        }
    }
    if related.edges.len() > previous {
        return Ok(());
    }
    let mut outgoing=c.prepare_cached("SELECT DISTINCT dst FROM calls JOIN files ON calls.file=files.id
        WHERE src=?1 AND path=?2 AND EXISTS(SELECT 1 FROM nodes WHERE name=dst) ORDER BY dst LIMIT 32")?;
    for row in outgoing.query_map(params![hit.name, hit.file], |r| r.get::<_, String>(0))? {
        let target = row?;
        if !ambiguous.contains(&target.to_ascii_lowercase()) && target != hit.name {
            related.edges.push(format!("{} -> {target}", hit.name));
            break;
        }
    }
    Ok(())
}

/// Rank files and symbols by independent signals (FTS5 docs/paths/symbols, pre-indexed vectors,
/// literal/decorator evidence, typo recovery, and graph coherence).
pub fn related_definitions(root: &Path, id: &str, query: &str) -> Result<RelatedCode> {
    retrieve(root, id, query, false)
}

pub fn related_code(root: &Path, id: &str, query: &str) -> Result<RelatedCode> {
    retrieve(root, id, query, true)
}

fn retrieve(root: &Path, id: &str, query: &str, details: bool) -> Result<RelatedCode> {
    let root = validate(root, id)?;
    let c = read(&storage::path(id))?;
    let mem = super::memcache::get_or_load(id, &c);
    let (concepts, vocab) = build_concepts(&c, &root, query, mem.as_deref());
    let fts_scores = build_files_fts_scores(&c, &concepts, mem.as_deref());
    let owned_ambiguous;
    let ambiguous = match mem.as_deref() {
        Some(mc) => &mc.ambiguous,
        None => {
            owned_ambiguous = query::ambiguous_names(&c)?;
            &owned_ambiguous
        }
    };
    let mut hits = candidates(
        &c,
        &concepts,
        &vocab,
        &fts_scores,
        &query.trim().to_lowercase(),
        ambiguous,
        mem.as_deref(),
    )?;
    let evidence = test_evidence(&c, &root, &hits, &concepts)?;
    let mut tests = BTreeMap::new();
    let mut module_scores = HashMap::new();
    for hit in &mut hits {
        if hit.test {
            if hit.score > 0 {
                tests.entry(hit.file.clone()).or_insert(hit.score);
            }
            continue;
        }
        let weight = *module_scores.entry(hit.file.clone()).or_insert_with(|| {
            evidence
                .modules
                .iter()
                .filter(|(suffix, _)| {
                    hit.file.ends_with(suffix.as_str()) || hit.file == suffix[1..]
                })
                .map(|(_, weight)| *weight)
                .max()
                .unwrap_or(0)
        });
        // Imported modules often share query text with the test. Avoid counting it twice.
        hit.score = hit.score.max(weight) + hit.score.min(weight) / 3;
        if let Some(score) = evidence
            .calls
            .get(query::lang_family(&hit.file))
            .and_then(|calls| calls.get(&hit.name))
        {
            if !ambiguous.contains(&hit.name.to_ascii_lowercase()) {
                hit.score += if weight > 0 {
                    18
                } else {
                    (*score * 2 / 3).min(80)
                };
            }
        }
    }

    // Mild 1-hop same-language coherence bonus for neighbors that already match the query.
    let coherence = dependency_coherence_neighbors(&c, &hits, ambiguous);
    if !coherence.is_empty() {
        for hit in &mut hits {
            if !hit.test
                && hit.score > 0
                && coherence.contains(&(hit.name.to_ascii_lowercase(), query::lang_family(&hit.file)))
            {
                hit.score += 12;
            }
        }
    }

    hits.retain(|hit| hit.score > 0);
    hits.sort_by_key(|h| std::cmp::Reverse(h.score));
    let mut related = RelatedCode::default();
    let mut per_file = HashMap::new();
    let mut seen = HashSet::new();
    let top = hits.iter().find(|h| !h.test).map_or(0, |h| h.score);
    // Pass 1: maximize distinct relevant files (1 top symbol per file, up to 5 files).
    for hit in hits.iter().filter(|h| !h.test && h.score * 5 >= top * 3) {
        if per_file.contains_key(&hit.file) || !seen.insert((&hit.file, &hit.name)) {
            continue;
        }
        per_file.insert(&hit.file, 1usize);
        related
            .definitions
            .push(format!("{}:{} {}", hit.file, hit.line, hit.name));
        related.paths.push(hit.file.clone());
        if details && related.definitions.len() <= 4 {
            links(&c, hit, ambiguous, &mut related, &mut tests)?
        }
        if related.definitions.len() >= 5 {
            break;
        }
    }
    // Pass 2: fill remaining slots (up to 6 total, max 2 per file) with strong secondary symbols.
    if related.definitions.len() < 6 {
        for hit in hits.iter().filter(|h| !h.test && h.score * 3 >= top * 2) {
            let count = per_file.entry(&hit.file).or_insert(0);
            if *count >= 2 || !seen.insert((&hit.file, &hit.name)) {
                continue;
            }
            *count += 1;
            related
                .definitions
                .push(format!("{}:{} {}", hit.file, hit.line, hit.name));
            related.paths.push(hit.file.clone());
            if details && related.definitions.len() <= 4 {
                links(&c, hit, ambiguous, &mut related, &mut tests)?
            }
            if related.definitions.len() >= 6 {
                break;
            }
        }
    }
    if !details { return Ok(related); }
    // Give tests named after a selected module a chance alongside high-frequency text hits.
    let modules: HashSet<_> = related
        .paths
        .iter()
        .flat_map(|path| Path::new(path).iter().rev().take(2))
        .filter_map(|part| Path::new(part).file_stem()?.to_str())
        .collect();
    for (path, score) in &mut tests {
        let stem = Path::new(path)
            .file_stem()
            .and_then(|part| part.to_str())
            .unwrap_or_default();
        if stem
            .split(|ch: char| !ch.is_alphanumeric())
            .any(|part| !part.is_empty() && modules.contains(part))
        {
            *score += top / 4;
        }
    }
    let mut tests: Vec<_> = tests.into_iter().collect();
    tests.sort_by_key(|(_, score)| std::cmp::Reverse(*score));
    let best_test = tests.first().map_or(0, |entry| entry.1);
    related.tests = tests
        .into_iter()
        .filter(|(_, score)| score * 3 >= best_test.min(75) * 2)
        .take(4)
        .map(|(path, _)| path)
        .collect();
    let mut unique = HashSet::new();
    related.edges.retain(|edge| unique.insert(edge.clone()));
    related.edges.truncate(5);
    Ok(related)
}
