use crate::db::{ContextPreview, ContextPreviewEntry, Memory, Project};
use chrono::{NaiveDate, Utc};
use std::cmp::Reverse;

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

/// Offline vocabulary shared between ranking, SQLite, mirror and symbol search.
pub fn alias(word: &str) -> Option<&'static str> {
    Some(match word.to_lowercase().as_str() {
        "остатки" | "остаток" | "остатков" | "запасы" | "запас" => {
            "stock"
        }
        "склад" | "склада" | "складе" | "инвентарь" | "инвентаризация" => {
            "inventory"
        }
        "компонент" | "компоненты" | "компонентов" | "компонента" => {
            "component"
        }
        "заказ" | "заказы" | "заказов" => "order",
        "товар" | "товары" => "product",
        "списание" | "списания" => "writeoff",
        "поиск" | "поиска" => "search",
        "навигация" | "навигации" | "переходы" => "navigation",
        "логирование" | "логи" => "log",
        "синхронизация" | "синхронизации" | "синк" => "sync",
        "ошибка" | "ошибки" => "error",
        "память" | "памяти" => "memory",
        "авторизация" | "вход" => "auth",
        "настройки" | "настроек" => "settings",
        "пользователи" | "пользователь" => "user",
        "права" | "разрешения" => "permission",
        "сохранение" | "сохранить" => "save",
        "удаление" | "удалить" => "delete",
        "миграции" | "миграция" => "migration",
        "резервирование" | "бэкап" | "бэкапы" => "backup",
        "часовой пояс" | "часовые пояса" => "timezone",
        _ => return None,
    })
}

pub fn rank(items: &mut [Memory], query: &str) {
    let query = query.trim().to_lowercase();
    let words: Vec<_> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
        .take(16)
        .collect();
    items.sort_by_cached_key(|m| {
        let text = format!("{} {}", m.content, m.tags).to_lowercase();
        let hits = words
            .iter()
            .filter(|w| text.contains(**w) || alias(w).is_some_and(|a| text.contains(a)))
            .count();
        let importance = tags(m)
            .find_map(|s| s.strip_prefix("importance:")?.parse::<u8>().ok())
            .unwrap_or(3)
            .clamp(1, 5);
        // Stable ordering retains recency for otherwise equal entries.
        Reverse((
            tags(m).any(|s| s == "pinned"),
            !query.is_empty() && text.contains(&query),
            hits,
            importance,
            m.kind == "pref",
        ))
    });
}

pub fn render(
    proj: &Project,
    mut global: Vec<Memory>,
    mut local: Vec<Memory>,
    query: &str,
    limit: usize,
    max: usize,
    full: bool,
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
    rank(&mut local, query);
    rank(&mut global, query);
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
    // Reserve the same entries as the full view: do not refill savings with extra text.
    let mut reserved = out.used_chars;
    let mut global_reserved = 0;
    for (is_global, items, header) in [
        (true, &mut global, "\n## Global Preferences & Rules\n"),
        (false, &mut local, "\n## Project Memory\n"),
    ] {
        let mut included = 0;
        let mut seen = std::collections::HashSet::new();
        for m in items {
            let mut snippet: String = m.content.chars().take(700).collect();
            let truncated = snippet.len() < m.content.len();
            if truncated {
                snippet.push('…');
            }
            let labels = if m.tags.is_empty() {
                String::new()
            } else {
                format!(" [tags: {}]", m.tags)
            };
            let origin = if is_global || m.project_id == proj.id {
                String::new()
            } else {
                format!(" [from: {}]", m.project_id)
            };
            let body = format!("- [{}] {}{}{}", m.kind, snippet, labels, origin);
            let attribution = format!(" _(id: {:.8}, by {})_", m.id, m.source_agent);
            let full_chars = body.chars().count() + attribution.chars().count() + 1;
            let line = if full {
                format!("{body}{attribution}\n")
            } else {
                format!("{body}\n")
            };
            let chars = line.chars().count();
            let header_len = if included == 0 { header.len() } else { 0 };
            let identity = (&m.project_id, &m.kind, &m.tags, &m.content);
            let reason = if inactive(m) {
                "inactive"
            } else if !full && seen.contains(&identity) {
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
                reserved += full_chars + header_len;
                out.used_chars += chars + header_len;
                out.saved_chars += full_chars - chars;
                out.truncated_count += usize::from(truncated);
                if is_global {
                    global_reserved += full_chars;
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
