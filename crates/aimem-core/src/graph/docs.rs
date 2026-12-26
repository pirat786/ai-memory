//! Universal comment/docstring extractor and project-vocabulary term builder.

use crate::context::split_camel_and_snake;
use std::collections::HashSet;
use std::path::Path;

const MAX_DOC_CHARS: usize = 1800;

fn clean_doc_line(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_start_matches(['/', '*', '#', '!', ' '])
        .trim_end_matches("*/")
        .trim();
    if trimmed.len() < 4 {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("copyright ")
        || lower.starts_with("spdx-license")
        || lower.starts_with("licensed under")
        || lower.starts_with("eslint-")
        || lower.starts_with("type: ignore")
        || lower.starts_with("noqa")
        || lower.starts_with("pragma:")
        || lower.starts_with("allow(")
        || lower.starts_with("![")
        || lower.starts_with("fmt:")
    {
        return None;
    }
    let alnum = trimmed.chars().filter(|c| c.is_alphanumeric()).count();
    if alnum < 3 || alnum * 3 < trimmed.chars().count() {
        return None;
    }
    let flat = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(flat)
}

fn push_line(
    out: &mut String,
    out_chars: &mut usize,
    seen: &mut HashSet<String>,
    line: &str,
) -> bool {
    let Some(clean) = clean_doc_line(line) else {
        return true;
    };
    let key = clean.to_lowercase();
    if !seen.insert(key) {
        return true;
    }
    let sep = usize::from(*out_chars > 0);
    let added = clean.chars().count() + sep;
    if *out_chars + added > MAX_DOC_CHARS {
        return false;
    }
    if sep > 0 {
        out.push(' ');
    }
    out.push_str(&clean);
    *out_chars += added;
    true
}

/// Extract normalized comments and docstrings from any supported source file.
pub(super) fn extract_docs(path: &str, source: &str) -> String {
    let ext = Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let hash_comments = matches!(ext.as_str(), "py" | "rb" | "php");
    let py_docstrings = ext == "py";

    let mut out = String::new();
    let mut out_chars = 0usize;
    let mut seen = HashSet::new();
    let mut in_block = false;
    let mut py_quote: Option<&str> = None;

    for raw in source.lines() {
        let trimmed = raw.trim();
        if let Some(q) = py_quote {
            if let Some(end) = trimmed.find(q) {
                if !push_line(&mut out, &mut out_chars, &mut seen, &trimmed[..end]) {
                    break;
                }
                py_quote = None;
            } else if !push_line(&mut out, &mut out_chars, &mut seen, trimmed) {
                break;
            }
            continue;
        }
        if in_block {
            if let Some(end) = trimmed.find("*/") {
                if !push_line(&mut out, &mut out_chars, &mut seen, &trimmed[..end]) {
                    break;
                }
                in_block = false;
            } else if !push_line(&mut out, &mut out_chars, &mut seen, trimmed) {
                break;
            }
            continue;
        }
        if trimmed.starts_with("#!") {
            continue;
        }
        if py_docstrings {
            for q in ["\"\"\"", "'''"] {
                if let Some(rest) = trimmed.strip_prefix(q) {
                    if let Some(end) = rest.find(q) {
                        if !push_line(&mut out, &mut out_chars, &mut seen, &rest[..end]) {
                            return out;
                        }
                    } else {
                        if !push_line(&mut out, &mut out_chars, &mut seen, rest) {
                            return out;
                        }
                        py_quote = Some(q);
                    }
                    break;
                }
            }
            if py_quote.is_some() {
                continue;
            }
        }
        if hash_comments && trimmed.starts_with('#') {
            if !push_line(&mut out, &mut out_chars, &mut seen, trimmed) {
                break;
            }
            continue;
        }
        if trimmed.starts_with("//") {
            if !push_line(&mut out, &mut out_chars, &mut seen, trimmed) {
                break;
            }
            continue;
        }
        if let Some(pos) = trimmed.find("/*") {
            let after = &trimmed[pos + 2..];
            if let Some(end) = after.find("*/") {
                if !push_line(&mut out, &mut out_chars, &mut seen, &after[..end]) {
                    break;
                }
            } else {
                if !push_line(&mut out, &mut out_chars, &mut seen, after) {
                    break;
                }
                in_block = true;
            }
        }
    }
    out
}

/// Extract normalized lowercase terms from file path, symbol names, and docs for per-project vocab DF.
pub(super) fn extract_terms(path: &str, symbols: &[String], docs: &str) -> HashSet<String> {
    let mut terms = HashSet::new();
    let mut push_text = |text: &str| {
        for raw in text.split(|c: char| !c.is_alphanumeric()) {
            if raw.is_empty() || raw.len() > 64 {
                continue;
            }
            let lower = raw.to_lowercase();
            let lc = lower.chars().count();
            if (3..=48).contains(&lc) && lower.chars().any(char::is_alphabetic) {
                terms.insert(lower);
            }
            for part in split_camel_and_snake(raw) {
                let pc = part.chars().count();
                if (3..=48).contains(&pc) && part.chars().any(char::is_alphabetic) {
                    terms.insert(part);
                }
            }
        }
    };
    let clean_path = Path::new(path).with_extension("");
    push_text(&clean_path.to_string_lossy());
    for sym in symbols {
        push_text(sym);
    }
    push_text(docs);
    terms
}

/// Build a compact text representation of a file for embedding pre-indexing.
pub(super) fn file_embed_text(path: &str, symbols: &[String], docs: &str) -> String {
    let no_ext = Path::new(path).with_extension("");
    let path_parts: Vec<&str> = no_ext
        .iter()
        .rev()
        .take(3)
        .filter_map(|s| s.to_str())
        .collect();
    let mut out = path_parts.join(" ");
    let mut seen = HashSet::new();
    let mut added = 0usize;
    for sym in symbols {
        let key = sym.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(' ');
            out.push_str(sym);
            added += 1;
            if added >= 32 {
                break;
            }
        }
    }
    if !docs.is_empty() {
        out.push(' ');
        out.extend(docs.chars().take(600));
    }
    out
}

const MAX_BODY_CHARS: usize = 2400;

/// Extract unique normalized identifier/word tokens from source code for FTS5 body search.
pub(super) fn extract_body_terms(source: &str) -> String {
    let mut out = String::new();
    let mut seen = HashSet::new();
    for raw in source.split(|c: char| !c.is_alphanumeric() && c != '_') {
        if raw.is_empty() || raw.len() > 64 {
            continue;
        }
        let mut push_tok = |tok: &str| {
            let lower = tok.to_lowercase();
            let lc = lower.chars().count();
            if !(3..=40).contains(&lc) || crate::text::is_noise_token(&lower) {
                return true;
            }
            if !lower.chars().any(char::is_alphabetic) {
                return true;
            }
            if !seen.insert(lower.clone()) {
                return true;
            }
            let need = lower.len() + usize::from(!out.is_empty());
            if out.len() + need > MAX_BODY_CHARS {
                return false;
            }
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&lower);
            true
        };
        if !push_tok(raw) {
            break;
        }
        for part in split_camel_and_snake(raw) {
            if !push_tok(&part) {
                return out;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_comments_and_docstrings_across_languages() {
        let py = "#!/usr/bin/env python\n\"\"\"Reconcile warehouse inventory rows.\"\"\"\n# Handle duplicate batches safely\ndef run():\n    pass\n";
        let py_docs = extract_docs("src/sync.py", py);
        assert!(py_docs.contains("Reconcile warehouse inventory"));
        assert!(py_docs.contains("Handle duplicate batches"));
        assert!(!py_docs.contains("python"));

        let rs = "/// Computes percentile latency rankings.\n// SPDX-License-Identifier: MIT\npub fn rank() {}\n";
        let rs_docs = extract_docs("src/stats.rs", rs);
        assert!(rs_docs.contains("Computes percentile latency"));
        assert!(!rs_docs.contains("SPDX"));

        let ts = "/** Formats API validation errors for forms. */\nexport function fmt() {}\n";
        let ts_docs = extract_docs("shared/err.ts", ts);
        assert!(ts_docs.contains("Formats API validation errors"));
    }
}
