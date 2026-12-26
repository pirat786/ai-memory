use crate::db::{ContextPreview, ContextPreviewEntry, Memory, Project};
use crate::text::short_id;
use chrono::{DateTime, NaiveDate, Utc};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RenderMode {
    #[default]
    Compact,
    Index,
    Full,
    Smart,
}

#[derive(Debug, Clone, Default)]
pub struct RenderOptions {
    pub mode: RenderMode,
    pub strict_query: bool,
    pub git_hints: Vec<String>,
    pub current_branch: Option<String>,
    pub kind_filter: Option<String>,
    pub tag_filter: Option<String>,
    /// `memory_id -> updated_at` already delivered in the active session (`--delta`).
    pub exclude_seen: HashMap<String, String>,
    /// Remove cross-section near-duplicate entries (Jaccard >= 0.72).
    pub deduplicate_semantic: bool,
    /// Memory IDs whose anchored code changed significantly since link creation.
    pub drifted_ids: HashSet<String>,
    /// Memory IDs participating in an active `contradicts` edge.
    pub conflict_ids: HashSet<String>,
}

pub fn tags(m: &Memory) -> impl Iterator<Item = &str> {
    m.tags.split([',', ' ']).filter(|t| !t.is_empty())
}

pub(crate) fn is_inactive_tags(raw_tags: &str) -> bool {
    raw_tags
        .split([',', ' '])
        .filter(|t| !t.is_empty())
        .any(|tag| {
            matches!(
                tag,
                "status:resolved" | "status:archived" | "status:obsolete"
            ) || tag.starts_with("superseded_by:")
                || tag
                    .strip_prefix("expires:")
                    .and_then(|d| d.parse::<NaiveDate>().ok())
                    .is_some_and(|date| date < Utc::now().date_naive())
        })
}

pub fn inactive(m: &Memory) -> bool {
    is_inactive_tags(&m.tags)
}

/// Only explicitly configured translations are shared between queries.
pub fn expand_aliases(word: &str, custom: &HashMap<String, String>) -> Vec<String> {
    let lower = word.trim().to_lowercase();
    custom
        .get(&lower)
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty() && *value != lower)
        .into_iter()
        .collect()
}

pub fn split_camel_and_snake(tok: &str) -> Vec<String> {
    let mut parts = Vec::new();
    for seg in tok.split('_').filter(|s| !s.is_empty()) {
        let mut cur = String::new();
        let chars: Vec<char> = seg.chars().collect();
        for (i, &c) in chars.iter().enumerate() {
            let prev_lower = i > 0 && chars[i - 1].is_lowercase();
            let next_lower = i + 1 < chars.len() && chars[i + 1].is_lowercase();
            if c.is_uppercase() && !cur.is_empty() && (prev_lower || next_lower) {
                parts.push(cur.to_lowercase());
                cur.clear();
            }
            cur.push(c);
        }
        if !cur.is_empty() {
            parts.push(cur.to_lowercase());
        }
    }
    parts
}

pub fn tokenize_query(raw: &str) -> Vec<String> {
    tokenize_with_aliases(raw, &HashMap::new())
}

pub(crate) fn tokenize_with_aliases(raw: &str, custom: &HashMap<String, String>) -> Vec<String> {
    let mut all_tokens = Vec::new();
    if custom.keys().any(|key| key.contains(' ')) {
        let words: Vec<_> = raw
            .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
            .filter(|word| !word.is_empty())
            .map(str::to_lowercase)
            .collect();
        for phrase in custom.keys().filter(|key| key.contains(' ')) {
            let parts: Vec<_> = phrase.split_whitespace().collect();
            if parts.len() > 1 && words.windows(parts.len()).any(|window| window == parts) {
                all_tokens.push(phrase.clone());
            }
        }
        all_tokens.sort();
    }
    for chunk in raw.split(|c: char| !c.is_alphanumeric() && c != '_') {
        if chunk.is_empty() {
            continue;
        }
        let lower = chunk.to_lowercase();
        if lower.chars().count() <= 40 && !all_tokens.contains(&lower) {
            all_tokens.push(lower.clone());
        }
        for sub in split_camel_and_snake(chunk) {
            if sub.chars().count() >= 2 && !all_tokens.contains(&sub) {
                all_tokens.push(sub);
            }
        }
    }

    let filtered: Vec<String> = all_tokens
        .iter()
        .filter(|t| t.chars().count() >= 2)
        .cloned()
        .collect();
    let mut out = if filtered.is_empty() {
        all_tokens
    } else {
        filtered
    };
    out.truncate(16);
    out
}

fn contains_word_boundary(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let end = abs + needle.len();
        let left_ok = abs == 0
            || !haystack[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
        let right_ok = end >= bytes.len()
            || !haystack[end..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
        if left_ok && right_ok {
            return true;
        }
        start = abs + needle.chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn recency_bonus(updated_at: &str) -> i32 {
    let Ok(dt) = DateTime::parse_from_rfc3339(updated_at) else {
        return 0;
    };
    let age_days = (Utc::now() - dt.with_timezone(&Utc)).num_days();
    if age_days <= 7 {
        5
    } else if age_days <= 30 {
        3
    } else if age_days <= 90 {
        1
    } else {
        0
    }
}

pub(crate) fn is_stale_unpinned_bug(m: &Memory) -> bool {
    if m.kind != "bug" || tags(m).any(|t| t == "pinned") {
        return false;
    }
    DateTime::parse_from_rfc3339(&m.updated_at)
        .map(|dt| (Utc::now() - dt.with_timezone(&Utc)).num_days() > 30)
        .unwrap_or(false)
}

pub fn score_memory(
    m: &Memory,
    query: &str,
    tokens: &[String],
    git_hints: &[String],
    current_branch: Option<&str>,
) -> (i32, usize) {
    let custom = HashMap::new();
    score_memory_with_aliases(m, query, tokens, git_hints, current_branch, &custom)
}

pub fn score_memory_with_aliases(
    m: &Memory,
    query: &str,
    tokens: &[String],
    git_hints: &[String],
    current_branch: Option<&str>,
    custom_aliases: &HashMap<String, String>,
) -> (i32, usize) {
    let q_low = query.trim().to_lowercase();
    let content_low = m.content.to_lowercase();
    let tags_low = m.tags.to_lowercase();
    let text = format!("{content_low} {tags_low}");
    let is_pinned = tags(m).any(|s| s == "pinned");
    let importance = tags(m)
        .find_map(|s| s.strip_prefix("importance:")?.parse::<i32>().ok())
        .unwrap_or(3)
        .clamp(1, 5);

    let mut score: i32 = (importance - 3) * 6;
    if inactive(m) {
        score -= 1000;
    }
    score += match m.kind.as_str() {
        "pref" | "decision" | "arch" => 4,
        _ => 0,
    };
    if is_stale_unpinned_bug(m) {
        score -= 6;
    }
    score += recency_bonus(&m.updated_at);

    let mut query_hits = 0usize;
    if !q_low.is_empty() && text.contains(&q_low) {
        score += 40;
        query_hits += 1;
    }

    for tok in tokens {
        let mut matched = false;
        if contains_word_boundary(&text, tok) {
            score += 12;
            matched = true;
        } else if text.contains(tok.as_str()) {
            score += 7;
            matched = true;
        } else {
            for a in expand_aliases(tok, custom_aliases) {
                if contains_word_boundary(&text, &a) || text.contains(a.as_str()) {
                    score += 9;
                    matched = true;
                    break;
                }
            }
        }
        if tags_low.contains(tok.as_str()) {
            score += 4;
        }
        if matched {
            query_hits += 1;
        }
    }

    for tag in tags(m) {
        let tag_low = tag.to_lowercase();
        if let Some(scope) = tag_low.strip_prefix("scope:") {
            if (!q_low.is_empty() && (q_low.contains(scope) || tokens.iter().any(|t| scope.contains(t.as_str()))))
                || git_hints.iter().any(|h| h.contains(scope) || scope.contains(h.as_str()))
            {
                score += 18;
            }
        } else if let Some(br) = tag_low.strip_prefix("branch:") {
            if let Some(cur) = current_branch {
                if cur.eq_ignore_ascii_case(br) {
                    score += 12;
                } else {
                    score -= 6;
                }
            }
        }
    }

    let mut git_bonus = 0;
    for hint in git_hints {
        if text.contains(hint.as_str()) {
            git_bonus += 5;
            if git_bonus >= 15 {
                break;
            }
        }
    }
    score += git_bonus;

    score += if is_pinned {
        if q_low.is_empty() { 140 } else { 120 }
    } else {
        0
    };

    (score, query_hits)
}

fn rank_with_hints_shared(
    items: &mut [Memory],
    query: &str,
    git_hints: &[String],
    current_branch: Option<&str>,
    custom: &HashMap<String, String>,
    drifted_ids: &HashSet<String>,
    mut semantic: Option<&mut crate::semantic::Query>,
) {
    let tokens = tokenize_with_aliases(query, custom);
    items.sort_by_cached_key(|m| {
        let (score, hits) =
            score_memory_with_aliases(m, query, &tokens, git_hints, current_branch, custom);
        let bonus = semantic.as_mut().map_or(0, |model| model.memory_score(m));
        let drift_penalty = if drifted_ids.contains(&m.id) { -25 } else { 0 };
        Reverse((score + bonus + drift_penalty, hits))
    });
}

pub fn rank_with_hints(
    items: &mut [Memory],
    query: &str,
    git_hints: &[String],
    current_branch: Option<&str>,
) {
    let custom = crate::db::load_config().aliases;
    let empty = HashSet::new();
    let mut semantic = crate::semantic::Query::new(query);
    rank_with_hints_shared(items, query, git_hints, current_branch, &custom, &empty, semantic.as_mut());
}

pub fn rank(items: &mut [Memory], query: &str) {
    rank_with_hints(items, query, &[], None);
}

fn clean_display_tags(raw: &str) -> String {
    raw.split(',')
        .map(|part| {
            part.split_whitespace()
                .filter(|t| {
                    !matches!(*t, "status:active" | "importance:3" | "imported")
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn render(
    proj: &Project,
    global: Vec<Memory>,
    local: Vec<Memory>,
    query: &str,
    limit: usize,
    max: usize,
    full: bool,
) -> ContextPreview {
    let opts = RenderOptions {
        mode: if full {
            RenderMode::Full
        } else {
            RenderMode::Compact
        },
        ..Default::default()
    };
    render_with_options(proj, global, local, query, limit, max, &opts)
}

fn truncate_word_boundary(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let prefix: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    if let Some(pos) = prefix.rfind(|c: char| c.is_whitespace()) {
        if pos * 3 >= prefix.len() {
            return format!("{}…", prefix[..pos].trim_end());
        }
    }
    format!("{}…", prefix.trim_end())
}

/// Compress long memories to sentence/clause boundaries, favoring query-relevant clauses.
fn compress_memory(content: &str, max_chars: usize, query_tokens: &[String]) -> (String, bool) {
    let flat = content.trim();
    if flat.chars().count() <= max_chars {
        return (flat.to_string(), false);
    }
    if !query_tokens.is_empty() {
        let chunks = crate::text::split_chunks(flat);
        if chunks.len() > 1 {
            let mut scored: Vec<(usize, usize, &str)> = chunks
                .into_iter()
                .enumerate()
                .map(|(idx, ch)| {
                    let low = ch.to_lowercase();
                    let hits = query_tokens.iter().filter(|t| low.contains(t.as_str())).count();
                    (hits, idx, ch)
                })
                .collect();
            scored.sort_by_key(|(hits, idx, _)| (Reverse(*hits), *idx));
            let mut picked = String::new();
            for (_, _, ch) in scored {
                let need = ch.chars().count() + usize::from(!picked.is_empty()) * 2;
                if picked.is_empty() {
                    picked.push_str(&truncate_word_boundary(ch, max_chars));
                    break;
                } else if picked.chars().count() + need <= max_chars {
                    picked.push_str(". ");
                    picked.push_str(ch);
                } else {
                    break;
                }
            }
            if !picked.is_empty() {
                return (picked, true);
            }
        }
    }
    let first_line = flat
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or(flat)
        .trim();
    (truncate_word_boundary(first_line, max_chars), true)
}

fn is_semantic_dup(
    m_tokens: &HashSet<String>,
    seen_sets: &[HashSet<String>],
) -> bool {
    if m_tokens.len() < 4 {
        return false;
    }
    seen_sets
        .iter()
        .any(|prev| crate::db::jaccard_similarity(m_tokens, prev) >= 0.72)
}

fn matches_kind_and_tag(m: &Memory, opts: &RenderOptions) -> bool {
    if let Some(ref kf) = opts.kind_filter {
        if !m.kind.eq_ignore_ascii_case(kf.trim()) {
            return false;
        }
    }
    if let Some(ref tf) = opts.tag_filter {
        let tf_low = tf.trim().to_lowercase();
        if !tags(m).any(|t| t.to_lowercase() == tf_low || t.to_lowercase().contains(&tf_low)) {
            return false;
        }
    }
    true
}

pub fn render_with_options(
    proj: &Project,
    mut global: Vec<Memory>,
    mut local: Vec<Memory>,
    query: &str,
    limit: usize,
    max: usize,
    opts: &RenderOptions,
) -> ContextPreview {
    let cap = if max == 0 { usize::MAX } else { max };
    let mut out = ContextPreview {
        limit_chars: cap,
        ..Default::default()
    };
    out.rendered = format!(
        "# AI Memory Context\nProject: **{}** (`{}`)\n",
        proj.name, proj.id
    );
    if !proj.summary.is_empty() {
        out.rendered.push_str(&format!(
            "Summary: {}\n",
            proj.summary.chars().take(1500).collect::<String>()
        ));
    }
    out.rendered = out.rendered.chars().take(cap).collect();
    out.used_chars = out.rendered.chars().count();

    let custom_aliases = crate::db::load_config().aliases;
    let tokens = tokenize_with_aliases(query, &custom_aliases);
    let q_non_empty = !query.trim().is_empty();
    let mut semantic = if q_non_empty {
        crate::semantic::Query::new(query)
    } else {
        None
    };
    let mut local_hits = HashMap::with_capacity(local.len());
    for m in &local {
        let (_, q_hits) = score_memory_with_aliases(
            m,
            query,
            &tokens,
            &opts.git_hints,
            opts.current_branch.as_deref(),
            &custom_aliases,
        );
        local_hits.insert(m.id.clone(), q_hits);
    }
    let mut global_hits = HashMap::with_capacity(global.len());
    for m in &global {
        let (_, q_hits) = score_memory_with_aliases(
            m,
            query,
            &tokens,
            &opts.git_hints,
            opts.current_branch.as_deref(),
            &custom_aliases,
        );
        global_hits.insert(m.id.clone(), q_hits);
    }
    rank_with_hints_shared(
        &mut local,
        query,
        &opts.git_hints,
        opts.current_branch.as_deref(),
        &custom_aliases,
        &opts.drifted_ids,
        semantic.as_mut(),
    );
    rank_with_hints_shared(
        &mut global,
        query,
        &opts.git_hints,
        opts.current_branch.as_deref(),
        &custom_aliases,
        &opts.drifted_ids,
        semantic.as_mut(),
    );
    if !opts.strict_query {
        semantic = None;
    }

    if opts.mode == RenderMode::Smart {
        return render_smart(
            proj,
            global,
            local,
            &local_hits,
            &global_hits,
            query,
            limit,
            cap,
            opts,
            &tokens,
            semantic.as_mut(),
            out,
        );
    }

    let project_need = local
        .iter()
        .filter(|m| !inactive(m))
        .take(limit)
        .map(|m| {
            m.content.chars().count().min(700)
                + m.tags.chars().count()
                + m.source_agent.chars().count()
                + m.kind.len()
                + 56
        })
        .sum::<usize>();
    let global_budget =
        (cap / 100 * 35).max(cap.saturating_sub(out.used_chars + project_need + 64));

    let mut reserved = out.used_chars;
    let mut global_reserved = 0;
    let mut seen_exact: HashSet<String> = HashSet::new();
    let mut seen_token_sets: Vec<HashSet<String>> = Vec::new();
    let use_sem_dedup = opts.deduplicate_semantic || opts.mode == RenderMode::Compact;

    for (is_global, items, hits_map, header) in [
        (true, &mut global, &global_hits, "\n## Global Preferences & Rules\n"),
        (false, &mut local, &local_hits, "\n## Project Memory\n"),
    ] {
        let mut included = 0;
        let mut section_seen = HashSet::new();
        for m in items {
            if !matches_kind_and_tag(m, opts) {
                continue;
            }
            let q_hits = *hits_map.get(&m.id).unwrap_or(&0);
            let is_pinned = tags(m).any(|t| t == "pinned");
            let is_inactive = inactive(m);
            let already_seen = opts
                .exclude_seen
                .get(&m.id)
                .is_some_and(|prev_ts| prev_ts == &m.updated_at);

            // Fast-path omission before formatting snippets, tags, and token sets.
            let early_reason = if is_inactive {
                "inactive"
            } else if already_seen {
                "seen"
            } else if opts.strict_query
                && q_non_empty
                && q_hits == 0
                && !is_pinned
                && !semantic
                    .as_mut()
                    .is_some_and(|model| model.memory_score(m) > 0)
            {
                "irrelevant"
            } else {
                ""
            };
            if already_seen && opts.mode != RenderMode::Full {
                seen_exact.insert(crate::text::normalize_ws_lower(&m.content));
                if use_sem_dedup && !is_pinned {
                    let toks = crate::db::content_tokens(&m.content);
                    if toks.len() >= 4 {
                        seen_token_sets.push(toks);
                    }
                }
            }

            let is_index_headline = opts.mode == RenderMode::Index && !is_pinned && m.kind != "pref";
            let cap_len = if is_index_headline { 90 } else { 700 };
            let (snippet, truncated) = if !early_reason.is_empty() {
                (m.content.chars().take(cap_len).collect::<String>(), m.content.chars().count() > cap_len)
            } else if is_index_headline {
                let first_line = m
                    .content
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or(&m.content)
                    .trim();
                let mut s: String = first_line.chars().take(cap_len).collect();
                let trunc = first_line.chars().count() > cap_len
                    || s.chars().count() < m.content.chars().count();
                if trunc {
                    s.push('…');
                }
                (s, trunc)
            } else {
                let s: String = m.content.chars().take(cap_len).collect();
                let trunc = s.chars().count() < m.content.chars().count();
                let mut out_s = s;
                if trunc {
                    out_s.push('…');
                }
                (out_s, trunc)
            };

            if !early_reason.is_empty() {
                out.omitted_count += 1;
                out.entries.push(ContextPreviewEntry {
                    id: m.id.clone(),
                    project_id: m.project_id.clone(),
                    kind: m.kind.clone(),
                    chars: 0,
                    truncated,
                    omitted: true,
                    snippet,
                    reason: early_reason.into(),
                });
                continue;
            }

            let identity = (&m.project_id, &m.kind, &m.tags, &m.content);
            let norm_content = crate::text::normalize_ws_lower(&m.content);
            let content_toks = if use_sem_dedup && !is_pinned {
                crate::db::content_tokens(&m.content)
            } else {
                HashSet::new()
            };
            let is_conflict = opts.conflict_ids.contains(&m.id);
            let is_dup = opts.mode != RenderMode::Full
                && (section_seen.contains(&identity)
                    || (!is_pinned && seen_exact.contains(&norm_content))
                    || (use_sem_dedup
                        && !is_pinned
                        && !is_conflict
                        && is_semantic_dup(&content_toks, &seen_token_sets)));

            if is_dup || included >= limit {
                out.omitted_count += 1;
                out.entries.push(ContextPreviewEntry {
                    id: m.id.clone(),
                    project_id: m.project_id.clone(),
                    kind: m.kind.clone(),
                    chars: 0,
                    truncated,
                    omitted: true,
                    snippet,
                    reason: if is_dup { "duplicate" } else { "limit" }.into(),
                });
                continue;
            }

            let display_tags = if opts.mode == RenderMode::Full {
                m.tags.clone()
            } else {
                clean_display_tags(&m.tags)
            };
            let labels = if display_tags.is_empty() {
                String::new()
            } else {
                format!(" [tags: {display_tags}]")
            };
            let origin = if is_global || m.project_id == proj.id {
                String::new()
            } else {
                format!(" [from: {}]", m.project_id)
            };
            let mut flags = String::new();
            if opts.drifted_ids.contains(&m.id) {
                flags.push_str(" [DRIFTED]");
            }
            if opts.conflict_ids.contains(&m.id) {
                flags.push_str(" [CONFLICT]");
            }

            let body = if opts.mode == RenderMode::Full {
                format!("- [{}] {}{}{}{}", m.kind, snippet, labels, origin, flags)
            } else {
                format!(
                    "- [{}#{}] {}{}{}{}",
                    m.kind,
                    short_id(&m.id),
                    snippet,
                    labels,
                    origin,
                    flags
                )
            };
            let attribution = format!(" _(id: {:.8}, by {})_", m.id, m.source_agent);
            let full_chars = body.chars().count() + attribution.chars().count() + 1;
            let line = if opts.mode == RenderMode::Full {
                format!("{body}{attribution}\n")
            } else {
                format!("{body}\n")
            };
            let chars = line.chars().count();
            let header_len = if included == 0 { header.len() } else { 0 };
            let reason = if reserved + full_chars + header_len > cap {
                "budget"
            } else if is_global && project_need > 0 && global_reserved + full_chars > global_budget
            {
                "globalBudget"
            } else {
                ""
            };
            let omitted = !reason.is_empty();
            if omitted {
                out.omitted_count += 1;
            } else {
                if included == 0 {
                    out.rendered.push_str(header);
                }
                let start = out.rendered.len();
                out.rendered.push_str(&line);
                out.records.push((is_global, start..out.rendered.len()));
                out.delivered_ids.push((m.id.clone(), m.updated_at.clone()));
                section_seen.insert(identity);
                seen_exact.insert(norm_content);
                if use_sem_dedup {
                    let toks = if content_toks.is_empty() {
                        crate::db::content_tokens(&m.content)
                    } else {
                        content_toks
                    };
                    if toks.len() >= 4 {
                        seen_token_sets.push(toks);
                    }
                }
                reserved += if opts.mode == RenderMode::Full {
                    full_chars + header_len
                } else {
                    chars + header_len
                };
                out.used_chars += chars + header_len;
                out.saved_chars += full_chars.saturating_sub(chars);
                out.truncated_count += usize::from(truncated);
                if q_hits > 0 {
                    out.query_hits += 1;
                }
                if is_global {
                    global_reserved += chars;
                    out.global_used_chars += chars;
                } else {
                    out.project_used_chars += chars;
                }
                included += 1;
            }
            out.entries.push(ContextPreviewEntry {
                id: m.id.clone(),
                project_id: m.project_id.clone(),
                kind: m.kind.clone(),
                chars,
                truncated,
                omitted,
                snippet,
                reason: reason.into(),
            });
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn render_smart(
    proj: &Project,
    global: Vec<Memory>,
    local: Vec<Memory>,
    local_hits: &HashMap<String, usize>,
    global_hits: &HashMap<String, usize>,
    query: &str,
    limit: usize,
    cap: usize,
    opts: &RenderOptions,
    tokens: &[String],
    mut semantic: Option<&mut crate::semantic::Query>,
    mut out: ContextPreview,
) -> ContextPreview {
    let q_non_empty = !query.trim().is_empty();
    let mut core_items: Vec<(bool, Memory, usize, bool)> = Vec::new();
    let mut extra_items: Vec<(bool, Memory, usize, bool)> = Vec::new();

    for (is_global, items, hits_map) in [(false, local, local_hits), (true, global, global_hits)] {
        let mut local_core = 0usize;
        for m in items {
            if !matches_kind_and_tag(&m, opts) {
                continue;
            }
            let q_hits = *hits_map.get(&m.id).unwrap_or(&0);
            let is_pinned = tags(&m).any(|t| t == "pinned");
            if inactive(&m) {
                out.omitted_count += 1;
                continue;
            }
            let to_core = is_pinned || q_hits > 0 || (!is_global && local_core < 5);
            if to_core {
                if !is_global {
                    local_core += 1;
                }
                core_items.push((is_global, m, q_hits, is_pinned));
            } else {
                extra_items.push((is_global, m, q_hits, is_pinned));
            }
        }
    }

    let mut seen_exact: HashSet<String> = HashSet::new();
    let mut seen_token_sets: Vec<HashSet<String>> = Vec::new();
    let mut reserved = out.used_chars;

    // `records` flag marks `true` for Core Context, `false` for Additional Context in Smart mode.
    for (is_core, items, header) in [
        (true, core_items, "\n## Core Context\n"),
        (false, extra_items, "\n## Additional Context\n"),
    ] {
        let mut included = 0usize;
        for (is_global, m, q_hits, is_pinned) in items {
            let already_seen = opts
                .exclude_seen
                .get(&m.id)
                .is_some_and(|prev_ts| prev_ts == &m.updated_at);
            if already_seen {
                let norm_content = crate::text::normalize_ws_lower(&m.content);
                seen_exact.insert(norm_content);
                let content_toks = crate::db::content_tokens(&m.content);
                if content_toks.len() >= 4 {
                    seen_token_sets.push(content_toks);
                }
                out.omitted_count += 1;
                out.entries.push(ContextPreviewEntry {
                    id: m.id,
                    project_id: m.project_id,
                    kind: m.kind,
                    chars: 0,
                    truncated: false,
                    omitted: true,
                    snippet: String::new(),
                    reason: "seen".into(),
                });
                continue;
            }
            let irrelevant = opts.strict_query
                && q_non_empty
                && q_hits == 0
                && !is_pinned
                && !semantic
                    .as_mut()
                    .is_some_and(|model| model.memory_score(&m) > 0);
            if irrelevant || included >= limit {
                out.omitted_count += 1;
                out.entries.push(ContextPreviewEntry {
                    id: m.id,
                    project_id: m.project_id,
                    kind: m.kind,
                    chars: 0,
                    truncated: false,
                    omitted: true,
                    snippet: String::new(),
                    reason: if irrelevant { "irrelevant" } else { "limit" }.into(),
                });
                continue;
            }
            let norm_content = crate::text::normalize_ws_lower(&m.content);
            let content_toks = crate::db::content_tokens(&m.content);
            let is_conflict = opts.conflict_ids.contains(&m.id);
            let is_dup = !is_pinned
                && (seen_exact.contains(&norm_content)
                    || (!is_conflict && is_semantic_dup(&content_toks, &seen_token_sets)));
            if is_dup {
                out.omitted_count += 1;
                out.entries.push(ContextPreviewEntry {
                    id: m.id,
                    project_id: m.project_id,
                    kind: m.kind,
                    chars: 0,
                    truncated: false,
                    omitted: true,
                    snippet: String::new(),
                    reason: "duplicate".into(),
                });
                continue;
            }
            let cap_len = if is_core {
                if is_pinned && m.content.chars().count() <= 300 {
                    300
                } else {
                    180
                }
            } else {
                90
            };
            let (snippet, truncated) = compress_memory(&m.content, cap_len, tokens);
            let origin = if is_global || m.project_id == proj.id {
                String::new()
            } else {
                format!(" [from: {}]", m.project_id)
            };
            let mut flags = String::new();
            if opts.drifted_ids.contains(&m.id) {
                flags.push_str(" [DRIFTED]");
            }
            if opts.conflict_ids.contains(&m.id) {
                flags.push_str(" [CONFLICT]");
            }
            let line = format!("- [{}#{}] {}{}{}\n", m.kind, short_id(&m.id), snippet, origin, flags);
            let chars = line.chars().count();
            let header_len = if included == 0 { header.len() } else { 0 };
            let reason = if reserved + chars + header_len > cap {
                "budget"
            } else {
                ""
            };
            let omitted = !reason.is_empty();
            if omitted {
                out.omitted_count += 1;
            } else {
                if included == 0 {
                    out.rendered.push_str(header);
                }
                let start = out.rendered.len();
                out.rendered.push_str(&line);
                out.records.push((is_core, start..out.rendered.len()));
                out.delivered_ids.push((m.id.clone(), m.updated_at.clone()));
                seen_exact.insert(norm_content);
                if content_toks.len() >= 4 {
                    seen_token_sets.push(content_toks);
                }
                reserved += chars + header_len;
                out.used_chars += chars + header_len;
                out.truncated_count += usize::from(truncated);
                if q_hits > 0 {
                    out.query_hits += 1;
                }
                if is_global {
                    out.global_used_chars += chars;
                } else {
                    out.project_used_chars += chars;
                }
                included += 1;
            }
            out.entries.push(ContextPreviewEntry {
                id: m.id,
                project_id: m.project_id,
                kind: m.kind,
                chars,
                truncated,
                omitted,
                snippet,
                reason: reason.into(),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem(id: &str, pid: &str, kind: &str, content: &str, tags: &str) -> Memory {
        Memory {
            id: id.into(),
            project_id: pid.into(),
            kind: kind.into(),
            content: content.into(),
            tags: tags.into(),
            source_agent: "test".into(),
            created_at: "2026-12-26T00:00:00+00:00".into(),
            updated_at: "2026-12-26T00:00:00+00:00".into(),
            deleted_at: None,
        }
    }

    #[test]
    fn compress_memory_prefers_query_clause_and_word_boundary() {
        let long = "General intro text about repository setup. Database rollback uses transactional snapshots safely. Extra unrelated appendix notes here.";
        let (out, trunc) = compress_memory(long, 60, &["rollback".into()]);
        assert!(trunc);
        assert!(out.contains("rollback"), "{out}");
        assert!(out.chars().count() <= 60, "{out}");
    }

    #[test]
    fn smart_mode_separates_core_additional_dedups_and_applies_delta() {
        let proj = Project {
            id: "demo".into(),
            name: "demo".into(),
            git_remote: None,
            summary: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let global = vec![
            mem("g1111111", "global", "pref", "Always reply concisely in Russian without fluff", "pinned"),
            mem("g2222222", "global", "note", "Always store timestamps in UTC format across backend services", ""),
        ];
        let local = vec![
            mem("l1111111", "demo", "arch", "Always store timestamps in UTC format across backend services", ""),
            mem("l2222222", "demo", "arch", "Calendar recurrence stores one parent row and builds virtual occurrences", ""),
        ];
        let opts = RenderOptions {
            mode: RenderMode::Smart,
            deduplicate_semantic: true,
            ..Default::default()
        };
        let first = render_with_options(&proj, global.clone(), local.clone(), "", 30, 4000, &opts);
        assert!(first.rendered.contains("## Core Context"), "{}", first.rendered);
        assert_eq!(first.rendered.matches("timestamps in UTC").count(), 1, "{}", first.rendered);
        assert!(first.delivered_ids.len() >= 3);

        let mut delta_opts = opts.clone();
        for (id, ts) in &first.delivered_ids {
            delta_opts.exclude_seen.insert(id.clone(), ts.clone());
        }
        let second = render_with_options(&proj, global, local, "", 30, 4000, &delta_opts);
        assert!(second.delivered_ids.is_empty(), "{:?}", second.delivered_ids);
    }
}
