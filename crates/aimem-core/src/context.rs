use crate::db::{ContextPreview, ContextPreviewEntry, Memory, Project};
use chrono::{DateTime, NaiveDate, Utc};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RenderMode {
    #[default]
    Compact,
    Index,
    Full,
}

#[derive(Debug, Clone, Default)]
pub struct RenderOptions {
    pub mode: RenderMode,
    pub strict_query: bool,
    pub git_hints: Vec<String>,
    pub current_branch: Option<String>,
    pub kind_filter: Option<String>,
    pub tag_filter: Option<String>,
}

pub fn tags(m: &Memory) -> impl Iterator<Item = &str> {
    m.tags.split([',', ' ']).filter(|t| !t.is_empty())
}

pub fn inactive(m: &Memory) -> bool {
    tags(m).any(|tag| {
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

/// Built-in generic dev stems + minimal legacy compatibility aliases (kept for existing tests).
/// Add domain-specific terms in `config.json` via `aimem alias --set <word>=<target>`.
pub fn alias(word: &str) -> Option<&'static str> {
    let w = word.trim().to_lowercase();
    // Legacy compatibility aliases (prefer `aimem alias --set` for new domain terms)
    let exact = match w.as_str() {
        "остатки" | "остаток" | "остатков" | "запасы" | "запас" => Some("stock"),
        "склад" | "склада" | "складе" | "инвентарь" | "инвентаризация" => Some("inventory"),
        "компонент" | "компоненты" | "компонентов" | "компонента" => Some("component"),
        "заказ" | "заказы" | "заказов" => Some("order"),
        "товар" | "товары" => Some("product"),
        "списание" | "списания" => Some("writeoff"),
        "часовой пояс" | "часовые пояса" => Some("timezone"),
        "переходы" => Some("navigation"),
        "логи" => Some("log"),
        "синк" => Some("sync"),
        "вход" | "логин" => Some("auth"),
        "бд" => Some("database"),
        "билд" => Some("build"),
        _ => None,
    };
    if exact.is_some() {
        return exact;
    }

    const STEMS: &[(&str, &str)] = &[
        ("ошибк", "error"),
        ("синхрониз", "sync"),
        ("авториз", "auth"),
        ("аутентиф", "auth"),
        ("настро", "settings"),
        ("памят", "memory"),
        ("поиск", "search"),
        ("удал", "delete"),
        ("сохран", "save"),
        ("миграц", "migration"),
        ("бэкап", "backup"),
        ("резерв", "backup"),
        ("пользоват", "user"),
        ("разреш", "permission"),
        ("прав", "permission"),
        ("навигац", "navigation"),
        ("логир", "log"),
        ("тест", "test"),
        ("сборк", "build"),
        ("депло", "deploy"),
        ("кеш", "cache"),
        ("кэш", "cache"),
        ("баз", "database"),
        ("граф", "graph"),
        ("хук", "hook"),
        ("песочн", "sandbox"),
        ("дубл", "duplicate"),
        ("контекст", "context"),
        ("конфиг", "config"),
        ("ветк", "branch"),
        ("файл", "file"),
        ("индекс", "index"),
        ("токен", "token"),
        ("секрет", "secret"),
        ("ключ", "key"),
    ];
    for (stem, target) in STEMS {
        if w.starts_with(stem) {
            return Some(target);
        }
    }
    None
}

pub fn expand_aliases(word: &str, custom: &HashMap<String, String>) -> Vec<String> {
    let lower = word.trim().to_lowercase();
    let mut out = Vec::new();
    if let Some(a) = alias(&lower) {
        out.push(a.to_string());
    }
    if let Some(c) = custom.get(&lower) {
        let c_low = c.trim().to_lowercase();
        if !c_low.is_empty() && !out.contains(&c_low) {
            out.push(c_low);
        }
    }
    out
}

fn is_stopword(w: &str) -> bool {
    matches!(
        w,
        "a" | "an"
            | "the"
            | "and"
            | "or"
            | "for"
            | "to"
            | "of"
            | "in"
            | "on"
            | "at"
            | "by"
            | "is"
            | "are"
            | "was"
            | "were"
            | "be"
            | "how"
            | "does"
            | "do"
            | "did"
            | "what"
            | "which"
            | "where"
            | "when"
            | "why"
            | "with"
            | "from"
            | "this"
            | "that"
            | "into"
            | "about"
            | "it"
            | "as"
            | "и"
            | "в"
            | "во"
            | "на"
            | "с"
            | "со"
            | "к"
            | "по"
            | "из"
            | "у"
            | "о"
            | "об"
            | "от"
            | "до"
            | "за"
            | "не"
            | "но"
            | "а"
            | "как"
            | "для"
            | "что"
            | "это"
            | "при"
            | "или"
            | "под"
            | "над"
            | "без"
            | "про"
            | "все"
            | "тут"
            | "ли"
            | "же"
    )
}

fn split_camel_and_snake(tok: &str) -> Vec<String> {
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
    let mut pre = raw.trim().to_lowercase();
    if pre.is_empty() {
        return Vec::new();
    }
    let mut multi_tokens = Vec::new();
    for (phrase, mapped) in [
        ("часовой пояс", "timezone"),
        ("часовые пояса", "timezone"),
    ] {
        if pre.contains(phrase) {
            pre = pre.replace(phrase, " ");
            multi_tokens.push(mapped.to_string());
        }
    }

    let mut raw_tokens = Vec::new();
    for chunk in pre.split(|c: char| !c.is_alphanumeric() && c != '_') {
        if chunk.is_empty() {
            continue;
        }
        let lower = chunk.to_lowercase();
        raw_tokens.push(lower.clone());
        // Preserve original casing from `raw` by scanning raw? Already lowercased in `pre`,
        // so camelCase splitting must inspect the original `raw` chunks as well.
        let _ = lower;
    }

    // Re-scan original `raw` for camelCase identifiers before lowercasing.
    let mut all_tokens = multi_tokens;
    for chunk in raw.split(|c: char| !c.is_alphanumeric() && c != '_') {
        if chunk.is_empty() {
            continue;
        }
        let lower = chunk.to_lowercase();
        if lower == "часовой" || lower == "пояс" || lower == "часовые" || lower == "пояса" {
            if all_tokens.iter().any(|t| t == "timezone") {
                continue;
            }
        }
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
        .filter(|t| !is_stopword(t) && t.chars().count() >= 2)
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

fn is_stale_unpinned_bug(m: &Memory) -> bool {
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
        if q_low.is_empty() { 80 } else { 60 }
    } else {
        0
    };

    (score, query_hits)
}

pub fn rank_with_hints(
    items: &mut [Memory],
    query: &str,
    git_hints: &[String],
    current_branch: Option<&str>,
) {
    let tokens = tokenize_query(query);
    let custom = crate::db::load_config().aliases;
    items.sort_by_cached_key(|m| {
        let (score, hits) =
            score_memory_with_aliases(m, query, &tokens, git_hints, current_branch, &custom);
        Reverse((score, hits))
    });
}

pub fn rank(items: &mut [Memory], query: &str) {
    rank_with_hints(items, query, &[], None);
}

fn clean_display_tags(raw: &str) -> String {
    raw.split(',')
        .map(|part| {
            part.trim()
                .split_whitespace()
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

fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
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

    let tokens = tokenize_query(query);
    let custom_aliases = crate::db::load_config().aliases;
    let q_non_empty = !query.trim().is_empty();
    rank_with_hints(&mut local, query, &opts.git_hints, opts.current_branch.as_deref());
    rank_with_hints(&mut global, query, &opts.git_hints, opts.current_branch.as_deref());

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

    for (is_global, items, header) in [
        (true, &mut global, "\n## Global Preferences & Rules\n"),
        (false, &mut local, "\n## Project Memory\n"),
    ] {
        let mut included = 0;
        let mut seen = HashSet::new();
        for m in items {
            if let Some(ref kf) = opts.kind_filter {
                if !m.kind.eq_ignore_ascii_case(kf.trim()) {
                    continue;
                }
            }
            if let Some(ref tf) = opts.tag_filter {
                let tf_low = tf.trim().to_lowercase();
                if !tags(m).any(|t| t.to_lowercase() == tf_low || t.to_lowercase().contains(&tf_low))
                {
                    continue;
                }
            }

            let (_, q_hits) = score_memory_with_aliases(
                m,
                query,
                &tokens,
                &opts.git_hints,
                opts.current_branch.as_deref(),
                &custom_aliases,
            );
            let is_pinned = tags(m).any(|t| t == "pinned");

            let is_index_headline = opts.mode == RenderMode::Index && !is_pinned && m.kind != "pref";
            let cap_len = if is_index_headline { 90 } else { 700 };
            let source_text: String = if is_index_headline {
                m.content
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or(&m.content)
                    .trim()
                    .chars()
                    .take(cap_len)
                    .collect()
            } else {
                m.content.chars().take(cap_len).collect()
            };
            let truncated = source_text.chars().count() < m.content.chars().count();
            let mut snippet = source_text;
            if truncated {
                snippet.push('…');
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

            let body = if opts.mode == RenderMode::Full {
                format!("- [{}] {}{}{}", m.kind, snippet, labels, origin)
            } else {
                format!(
                    "- [{}#{}] {}{}{}",
                    m.kind,
                    short_id(&m.id),
                    snippet,
                    labels,
                    origin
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
            let identity = (&m.project_id, &m.kind, &m.tags, &m.content);
            let reason = if inactive(m) {
                "inactive"
            } else if opts.strict_query && q_non_empty && q_hits == 0 && !is_pinned {
                "irrelevant"
            } else if opts.mode != RenderMode::Full && seen.contains(&identity) {
                "duplicate"
            } else if included >= limit {
                "limit"
            } else if reserved + full_chars + header_len > cap {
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
                out.rendered.push_str(&line);
                seen.insert(identity);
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
