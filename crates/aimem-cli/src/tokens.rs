use std::sync::atomic::{AtomicBool, Ordering};
use tiktoken_rs::o200k_base_singleton;

static LOADED: AtomicBool = AtomicBool::new(false);

pub fn is_loaded() -> bool {
    LOADED.load(Ordering::Relaxed)
}

pub fn mark_loaded() {
    LOADED.store(true, Ordering::Relaxed);
}

/// Fast deterministic token estimate used for telemetry when o200k_base is not yet loaded.
pub fn estimate(text: &str) -> usize {
    let mut ascii_bytes = 0usize;
    let mut non_ascii_chars = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii_bytes += 1;
        } else {
            non_ascii_chars += 1;
        }
    }
    ascii_bytes.div_ceil(4) + non_ascii_chars.div_ceil(2)
}

/// Return `(tokens, exact)` without triggering cold o200k_base initialization.
pub fn measure(text: &str) -> (usize, bool) {
    if text.is_empty() {
        return (0, true);
    }
    if is_loaded() {
        (count(text), true)
    } else {
        (estimate(text), false)
    }
}

/// Count ordinary text, including whitespace and special-token-looking user input.
pub fn count(text: &str) -> usize {
    LOADED.store(true, Ordering::Relaxed);
    o200k_base_singleton().count_ordinary(text)
}

#[allow(dead_code)]
pub fn emit(text: &str, stats: bool) {
    if stats {
        eprintln!("o200k_base: {} tokens", count(text))
    }
    crate::stats::record_output(text);
    print!("{text}");
}

/// Respect UTF-8 boundaries and count the final string, including headings and separators.
fn prefix(text: &str, limit: usize) -> &str {
    if limit == 0 {
        return "";
    }
    LOADED.store(true, Ordering::Relaxed);
    let encoder = o200k_base_singleton();
    let ids = encoder.encode_ordinary(text);
    if ids.len() <= limit {
        return text;
    }
    let mut end = limit;
    while end > 0 {
        if let Ok(bytes) = encoder.decode_bytes(&ids[..end]) {
            if let Some(part) = text.get(..bytes.len()) {
                if count(part) <= limit {
                    return part;
                }
            }
        }
        end -= 1;
    }
    ""
}

fn task_section_weight(heading: &str) -> usize {
    match heading {
        "Code" => 35,
        "Memory" => 25,
        "Bugs" => 15,
        "Tests" => 12,
        "Dependencies" => 8,
        "Git" => 5,
        _ => 10,
    }
}

pub fn task(sections: &[(&str, Vec<String>)], budget: usize) -> String {
    let mut out = String::new();
    let mut remaining = budget;
    if budget < 64 {
        let text = sections
            .iter()
            .filter_map(|(_, rows)| rows.first())
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        return prefix(&text, budget).to_owned();
    }
    let tight = budget <= 400;
    let total_weight: usize = sections
        .iter()
        .filter(|(_, rows)| !rows.is_empty())
        .map(|(h, _)| task_section_weight(h))
        .sum::<usize>()
        .max(1);
    let mut used_weight = 0usize;
    let mut active = sections.iter().filter(|(_, rows)| !rows.is_empty()).count();
    for (heading, rows) in sections {
        if rows.is_empty() {
            continue;
        }
        let w = task_section_weight(heading);
        let share = if tight {
            let rem_w = total_weight.saturating_sub(used_weight).max(w);
            remaining * w / rem_w
        } else {
            remaining / active
        };
        let first = format!("## {heading}\n{}\n", rows[0]);
        let allowance = share.max(count(&first).min(remaining));
        used_weight += w;
        active -= 1;
        let mut block = format!("## {heading}\n");
        let header_len = block.len();
        for row in rows {
            let next = format!("{block}{row}\n");
            if count(&next) > allowance {
                if !out.is_empty() && block.len() == header_len {
                    break;
                }
                if block.len() == header_len && allowance > count(&block) + 4 {
                    block = prefix(&next, allowance.saturating_sub(2))
                        .trim_end()
                        .to_owned();
                    block.push_str("…\n");
                }
                break;
            }
            block = next;
        }
        if block.len() > header_len {
            out.push_str(&block);
            remaining = budget.saturating_sub(count(&out));
        }
    }
    prefix(&out, budget).to_owned()
}

pub const DEFAULT_CONTEXT: usize = 1300;
pub const SMART_CONTEXT: usize = 500;

/// Strict token budget prioritizing `## Core Context` (up to 75%) before `## Additional Context`.
pub fn context_smart(
    preview: &aimem_core::db::ContextPreview,
    locations: &str,
    notice: &str,
    budget: usize,
) -> String {
    let rendered = &preview.rendered;
    let whole = format!("{rendered}{locations}{notice}");
    if count(&whole) <= budget {
        return whole;
    }
    let Some((first_is_core, first)) = preview.records.first() else {
        return prefix(&whole, budget).to_owned();
    };
    let headings = ["\n## Additional Context\n", "\n## Core Context\n"];
    let intro_end = first
        .start
        .saturating_sub(headings[*first_is_core as usize].len());
    let intro = &rendered[..intro_end];
    let code = prefix(locations, budget / 2);
    let suffix = "\n[Shortened. Use --query or --full.]\n";
    let available = budget.saturating_sub(count(code) + count(suffix));
    if available < 24 {
        return prefix(&whole, budget).to_owned();
    }
    let mut out = prefix(intro, available.min(budget / 5)).to_owned();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    let has_extra = preview.records.iter().any(|(is_core, _)| !*is_core);
    for is_core in [true, false] {
        let used = count(&out);
        let room = available.saturating_sub(used);
        if room < 8 {
            break;
        }
        let allowance = if is_core && has_extra {
            (room * 3 / 4).max(room.min(60))
        } else {
            room
        };
        let heading = headings[is_core as usize];
        let mut section = String::from(heading);
        let mut cost = count(heading);
        for (rec_core, range) in &preview.records {
            if *rec_core != is_core {
                continue;
            }
            let line = &rendered[range.clone()];
            let size = count(line);
            if cost + size <= allowance {
                section.push_str(line);
                cost += size;
            }
        }
        if section.len() > heading.len() {
            out.push_str(&section);
        }
    }
    out.push_str(code);
    if count(&out) + count(suffix) <= budget {
        out.push_str(suffix);
    }
    prefix(&out, budget).to_owned()
}

/// Keep complete ranked records and reserve space for project facts and requested code.
pub fn context(
    preview: &aimem_core::db::ContextPreview,
    locations: &str,
    notice: &str,
    budget: usize,
) -> String {
    let rendered = &preview.rendered;
    let whole = format!("{rendered}{locations}{notice}");
    if count(&whole) <= budget {
        return whole;
    }
    let Some((global, first)) = preview.records.first() else {
        return prefix(&whole, budget).to_owned();
    };
    let headings = ["\n## Project Memory\n", "\n## Global Preferences & Rules\n"];
    let intro = &rendered[..first.start - headings[*global as usize].len()];
    let code = prefix(locations, budget / 2);
    let suffix = "\n[Context shortened. Use --full or --query.]\n";
    let available = budget.saturating_sub(count(code) + count(suffix));
    if available < 20 {
        return prefix(&whole, budget).to_owned();
    }
    let mut out = prefix(intro, available.min(budget / 3)).to_owned();
    if !out.ends_with('\n') {
        out.push('\n')
    }
    let has_project = preview.records.iter().any(|(global, _)| !*global);
    for global in [true, false] {
        let used = count(&out);
        let room = available.saturating_sub(used);
        let allowance = if global && has_project {
            room * 3 / 5
        } else {
            room
        };
        let heading = headings[global as usize];
        let mut section = String::from(heading);
        let mut cost = count(heading);
        for (is_global, range) in &preview.records {
            if *is_global != global {
                continue;
            }
            let line = &rendered[range.clone()];
            let size = count(line);
            if cost + size <= allowance {
                section.push_str(line);
                cost += size;
            }
        }
        if section.len() > heading.len() {
            out.push_str(&section)
        }
    }
    out.push_str(code);
    if count(&out) + count(suffix) <= budget {
        out.push_str(suffix)
    }
    prefix(&out, budget).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordinary_text_matches_reference_o200k() {
        for (text, expected) in [
            ("Привет, мир!", 5),
            ("привет мир 🔧\nhello_world()", 9),
            ("<|endoftext|>", 7),
            ("Поиск по заказам и файлам", 8),
            ("\n\n✨你好🙂", 4),
            ("fn hello_world() { println!(\"Привет\"); }", 11),
            ("", 0),
        ] {
            assert_eq!(count(text), expected, "{text}");
            for budget in 0..=expected {
                let value = prefix(text, budget);
                assert!(text.starts_with(value) && count(value) <= budget)
            }
        }
    }

    #[test]
    fn every_budget_includes_headings_and_newlines() {
        let sections = [
            ("Code", vec!["日本語🚀 пример кода ".repeat(25)]),
            ("Tests", vec!["test_search()".to_owned()]),
        ];
        for size in [1, 2, 7, 30, 63, 64, 75, 92, 120, 169, 300, 450] {
            let result = task(&sections, size);
            assert!(count(&result) <= size);
        }
    }

    #[test]
    fn measure_uses_exact_count_once_loaded() {
        assert_eq!(measure(""), (0, true));
        assert!(estimate("hello world example") > 0);
        assert!(estimate("привет мир") > 0);
        let text = "fn hello_world() { println!(\"Привет\"); }";
        let expected = count(text);
        assert_eq!(measure(text), (expected, true));
    }

    #[test]
    fn tight_task_budget_prioritizes_code_and_memory() {
        let sections = [
            ("Code", vec!["src/a.rs:10 handle_request".into(), "src/b.rs:20 validate".into()]),
            ("Tests", vec!["tests/test_a.rs".into()]),
            ("Dependencies", vec!["main -> handle_request".into()]),
            ("Memory", vec!["[arch#11111111] Requests must validate auth before write.".into()]),
            ("Bugs", vec!["[bug#22222222] Fixed race on concurrent token refresh.".into()]),
            ("Git", vec!["src/a.rs".into()]),
        ];
        let out = task(&sections, 250);
        assert!(count(&out) <= 250, "got {} tokens", count(&out));
        assert!(out.contains("## Code"), "{out}");
        assert!(out.contains("## Memory"), "{out}");
    }
}
