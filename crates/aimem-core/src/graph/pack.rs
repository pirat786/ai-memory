//! Multi-LOD ("Level of Detail") Edit Capsule compiler packing target code,
//! referenced data contracts, call-site shapes, AST-folded skeletons, and
//! linked project invariants into a strict token budget.

use super::*;
use crate::db::Database;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
pub struct PackSection {
    pub lod: u8,
    pub label: String,
    pub path: String,
    pub line: u32,
    pub end_line: u32,
    pub content: String,
    pub est_tokens: usize,
    pub stubbed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PackCapsule {
    pub target: String,
    pub resolved_file: String,
    pub resolved_symbol: Option<String>,
    pub budget_tokens: usize,
    pub estimated_tokens: usize,
    pub omitted_items: usize,
    pub sections: Vec<PackSection>,
}

fn est_tokens(text: &str) -> usize {
    let chars = text.chars().count();
    chars.div_ceil(4).max(1)
}

fn parse_target(raw: &str) -> (Option<String>, Option<String>) {
    let trimmed = raw.trim();
    if let Some((file, sym)) = trimmed.rsplit_once('#') {
        let f = file.trim().replace('\\', "/");
        let s = sym.trim();
        if !f.is_empty() && !s.is_empty() {
            return (Some(f), Some(s.to_string()));
        }
    }
    if let Some((file, sym)) = trimmed.rsplit_once("::") {
        let f = file.trim().replace('\\', "/");
        let s = sym.trim();
        if f.contains('.') && !s.is_empty() {
            return (Some(f), Some(s.to_string()));
        }
    }
    (None, None)
}

fn slice_lines(source: &str, start: u32, end: u32) -> String {
    let lines: Vec<&str> = source.lines().collect();
    if lines.is_empty() {
        return String::new();
    }
    let lo = start.saturating_sub(1) as usize;
    let hi = (end.max(start) as usize).min(lines.len());
    if lo >= hi {
        return String::new();
    }
    let mut out = String::new();
    for (idx, line) in lines[lo..hi].iter().enumerate() {
        out.push_str(&format!("{}: {}\n", lo + idx + 1, line));
    }
    out
}

fn session_has_range(
    stamps: Option<&HashMap<String, String>>,
    path: &str,
    stamp: &str,
    start: u32,
    end: u32,
) -> bool {
    let Some(map) = stamps else {
        return false;
    };
    let norm = path.replace('\\', "/");
    let Some(stored) = map.get(&norm) else {
        return false;
    };
    let Some(rest) = stored.strip_prefix(&format!("{stamp}:")) else {
        return false;
    };
    if rest == "*" {
        return true;
    }
    let mut covered = start;
    let mut ranges: Vec<(u32, u32)> = rest
        .split(',')
        .filter_map(|seg| {
            let (a, b) = seg.split_once('-')?;
            Some((a.parse().ok()?, b.parse().ok()?))
        })
        .collect();
    ranges.sort_unstable();
    for (a, b) in ranges {
        if a <= covered && b >= covered {
            covered = b.saturating_add(1);
            if covered > end {
                return true;
            }
        }
    }
    false
}

#[derive(Clone)]
struct ResolvedTarget {
    file: String,
    name: String,
    label: String,
    line: u32,
    end_line: u32,
}

fn resolve_target_defs(
    c: &Connection,
    root: &Path,
    id: &str,
    target: &str,
) -> Result<Vec<ResolvedTarget>> {
    let (file_hint, sym_hint) = parse_target(target);
    let mut defs = Vec::new();
    if let (Some(fh), Some(sh)) = (file_hint, sym_hint) {
        if let Some(rel) = resolve_file_path(c, &fh)? {
            let mut stmt = c.prepare(
                "SELECT f.path, n.name, n.label, n.line, n.end_line
                 FROM nodes n JOIN files f ON f.id = n.file
                 WHERE f.path = ?1 AND (lower(n.label) = lower(?2) OR lower(n.name) = lower(?2))
                 ORDER BY (lower(n.label) = lower(?2)) DESC, (n.end_line - n.line) DESC
                 LIMIT 2",
            )?;
            for row in stmt.query_map(params![rel, sh], |r| {
                Ok(ResolvedTarget {
                    file: r.get(0)?,
                    name: r.get(1)?,
                    label: r.get(2)?,
                    line: r.get(3)?,
                    end_line: r.get(4)?,
                })
            })? {
                defs.push(row?);
            }
        }
        return Ok(defs);
    }

    if let Some(rel) = resolve_file_path(c, target)? {
        let mut stmt = c.prepare(
            "SELECT f.path, n.name, n.label, n.line, n.end_line
             FROM nodes n JOIN files f ON f.id = n.file
             WHERE f.path = ?1
             ORDER BY (n.end_line - n.line) DESC, n.line ASC
             LIMIT 2",
        )?;
        for row in stmt.query_map([rel], |r| {
            Ok(ResolvedTarget {
                file: r.get(0)?,
                name: r.get(1)?,
                label: r.get(2)?,
                line: r.get(3)?,
                end_line: r.get(4)?,
            })
        })? {
            defs.push(row?);
        }
        return Ok(defs);
    }

    let trimmed = target.trim();
    if !trimmed.is_empty() && !trimmed.contains(' ') {
        let mut stmt = c.prepare(
            "SELECT f.path, n.name, n.label, n.line, n.end_line
             FROM nodes n JOIN files f ON f.id = n.file
             WHERE lower(n.label) = lower(?1) OR lower(n.name) = lower(?1)
             LIMIT 8",
        )?;
        for row in stmt.query_map([trimmed], |r| {
            Ok(ResolvedTarget {
                file: r.get(0)?,
                name: r.get(1)?,
                label: r.get(2)?,
                line: r.get(3)?,
                end_line: r.get(4)?,
            })
        })? {
            defs.push(row?);
        }
        defs.sort_by_key(|t| {
            (
                !t.label.eq_ignore_ascii_case(trimmed),
                query::is_test_path(&t.file),
                std::cmp::Reverse(t.end_line.saturating_sub(t.line)),
            )
        });
        defs.truncate(2);
        if !defs.is_empty() {
            return Ok(defs);
        }
    }

    let rel = related_code(root, id, trimmed)?;
    for line in rel.definitions.iter().take(2) {
        let Some((loc, _)) = line.split_once(' ') else {
            continue;
        };
        let Some((path_part, ln_part)) = loc.rsplit_once(':') else {
            continue;
        };
        let Ok(ln) = ln_part.parse::<u32>() else {
            continue;
        };
        let row = c
            .query_row(
                "SELECT f.path, n.name, n.label, n.line, n.end_line
                 FROM nodes n JOIN files f ON f.id = n.file
                 WHERE f.path = ?1 AND n.line = ?2
                 LIMIT 1",
                params![path_part, ln],
                |r| {
                    Ok(ResolvedTarget {
                        file: r.get(0)?,
                        name: r.get(1)?,
                        label: r.get(2)?,
                        line: r.get(3)?,
                        end_line: r.get(4)?,
                    })
                },
            )
            .ok();
        if let Some(t) = row {
            defs.push(t);
        }
    }
    Ok(defs)
}

#[allow(clippy::too_many_arguments)]
pub fn pack(
    root: &Path,
    id: &str,
    db: Option<&Database>,
    target: &str,
    budget_tokens: usize,
    session_read_stamps: Option<&HashMap<String, String>>,
    force: bool,
) -> Result<PackCapsule> {
    let budget = budget_tokens.max(100);
    ensure_indexed(root, id)?;
    let c = read(&storage::path(id))?;
    let defs = resolve_target_defs(&c, root, id, target)?;
    let Some(primary) = defs.first().cloned() else {
        return Ok(PackCapsule {
            target: target.to_string(),
            resolved_file: String::new(),
            resolved_symbol: None,
            budget_tokens: budget,
            estimated_tokens: 0,
            omitted_items: 0,
            sections: Vec::new(),
        });
    };

    let has_contracts = table_exists(&c, "node_contracts");
    let has_type_refs = table_exists(&c, "type_refs");
    let mut lod0 = Vec::new();
    let mut lod1 = Vec::new();
    let mut lod2 = Vec::new();
    let mut lod3 = Vec::new();
    let mut source_cache: HashMap<String, String> = HashMap::new();
    let mut read_cached = |rel: &str| -> Option<String> {
        if let Some(s) = source_cache.get(rel) {
            return Some(s.clone());
        }
        let (_, text) = read_guarded_source(root, rel).ok()?;
        source_cache.insert(rel.to_string(), text.clone());
        Some(text)
    };

    // LOD 0: Full target symbol body (capped at 65% of budget so contracts and invariants fit).
    let lod0_char_cap = (budget * 65 / 100).max(120) * 4;
    for def in defs.iter().take(2) {
        let Some(src) = read_cached(&def.file) else {
            continue;
        };
        let total = src.lines().count() as u32;
        let end = def.end_line.max(def.line).min(def.line.saturating_add(160)).min(total.max(1));
        let stamp = inspect::source_stamp(&src);
        let (content, stubbed) = if !force && session_has_range(session_read_stamps, &def.file, &stamp, def.line, end) {
            (format!("[in-session: {}:L{}-L{} {}]", def.file, def.line, end, def.label), true)
        } else {
            let full = slice_lines(&src, def.line, end);
            if full.chars().count() > lod0_char_cap {
                let mut trimmed = String::new();
                let mut emitted = 0u32;
                for line in full.lines() {
                    if trimmed.chars().count() + line.chars().count() + 1 > lod0_char_cap && emitted > 0 {
                        break;
                    }
                    trimmed.push_str(line);
                    trimmed.push('\n');
                    emitted += 1;
                }
                let next_line = def.line.saturating_add(emitted);
                if next_line <= end {
                    trimmed.push_str(&format!(
                        "// ... [truncated; run code slice {}:{next_line}-{end} for remaining lines]\n",
                        def.file
                    ));
                }
                (trimmed, false)
            } else {
                (full, false)
            }
        };
        lod0.push(PackSection {
            lod: 0,
            label: def.label.clone(),
            path: def.file.clone(),
            line: def.line,
            end_line: end,
            est_tokens: est_tokens(&content),
            content,
            stubbed,
        });
    }

    // LOD 3: Linked memories + architecture refs (high signal, tiny cost).
    let files_vec = vec![primary.file.clone()];
    if let Some(database) = db {
        if let Ok(mems) = database.memories_for_code(id, &primary.name, &files_vec, 6) {
            for (m, via) in mems {
                let text = format!(
                    "[{}#{}] ({via}) {}",
                    m.kind,
                    crate::text::short_id(&m.id),
                    crate::text::truncate_chars(&m.content, 200)
                );
                lod3.push(PackSection {
                    lod: 3,
                    label: "memory".into(),
                    path: primary.file.clone(),
                    line: 0,
                    end_line: 0,
                    est_tokens: est_tokens(&text),
                    content: text,
                    stubbed: false,
                });
            }
        }
    }
    if table_exists(&c, "endpoints") {
        if let Ok(mut stmt) = c.prepare(
            "SELECT e.method, e.route, e.line FROM endpoints e JOIN files f ON f.id = e.file WHERE f.path = ?1 LIMIT 6",
        ) {
            if let Ok(rows) = stmt.query_map([&primary.file], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, u32>(2)?))
            }) {
                for (method, route, line) in rows.flatten() {
                    let text = format!("endpoint {method} {route} @ {}:L{line}", primary.file);
                    lod3.push(PackSection {
                        lod: 3,
                        label: "endpoint".into(),
                        path: primary.file.clone(),
                        line,
                        end_line: line,
                        est_tokens: est_tokens(&text),
                        content: text,
                        stubbed: false,
                    });
                }
            }
        }
    }
    if table_exists(&c, "config_refs") {
        if let Ok(mut stmt) = c.prepare(
            "SELECT DISTINCT r.key FROM config_refs r JOIN files f ON f.id = r.file WHERE f.path = ?1 LIMIT 8",
        ) {
            if let Ok(rows) = stmt.query_map([&primary.file], |r| r.get::<_, String>(0)) {
                let keys: Vec<String> = rows.flatten().collect();
                if !keys.is_empty() {
                    let text = format!("config keys: {}", keys.join(", "));
                    lod3.push(PackSection {
                        lod: 3,
                        label: "config".into(),
                        path: primary.file.clone(),
                        line: 0,
                        end_line: 0,
                        est_tokens: est_tokens(&text),
                        content: text,
                        stubbed: false,
                    });
                }
            }
        }
    }

    // LOD 1: Referenced data contracts (struct/enum/interface shapes) + top call-site excerpts.
    if has_type_refs && has_contracts {
        let mut seen_types = HashSet::new();
        if let Ok(mut stmt) = c.prepare(
            "SELECT DISTINCT t.dst_type
             FROM type_refs t JOIN files f ON f.id = t.file
             WHERE f.path = ?1 AND (lower(t.src) = lower(?2) OR lower(t.src) = lower(?3))
             LIMIT 12",
        ) {
            let names: Vec<String> = stmt
                .query_map(params![&primary.file, &primary.label, &primary.name], |r| {
                    r.get::<_, String>(0)
                })
                .ok()
                .map(|rows| rows.flatten().collect())
                .unwrap_or_default();
            if let Ok(mut cs) = c.prepare_cached(
                "SELECT f.path, nc.label, nc.line, nc.end_line, nc.signature, nc.shape
                 FROM node_contracts nc JOIN files f ON f.id = nc.file
                 WHERE lower(nc.name) = lower(?1) AND nc.shape != ''
                 ORDER BY (f.path = ?2) DESC, length(nc.shape) ASC
                 LIMIT 1",
            ) {
                for tname in names.into_iter().take(6) {
                    if !seen_types.insert(tname.to_lowercase()) {
                        continue;
                    }
                    if let Ok((fpath, lbl, ln, eln, sig, shape)) =
                        cs.query_row(params![&tname, &primary.file], |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, u32>(2)?,
                                r.get::<_, u32>(3)?,
                                r.get::<_, String>(4)?,
                                r.get::<_, String>(5)?,
                            ))
                        })
                    {
                        let text = format!("{sig} {{ {shape} }}");
                        lod1.push(PackSection {
                            lod: 1,
                            label: lbl,
                            path: fpath,
                            line: ln,
                            end_line: eln,
                            est_tokens: est_tokens(&text),
                            content: text,
                            stubbed: false,
                        });
                    }
                }
            }
        }
    }

    if let Ok(callers) = arch::callers_for_target(&c, &primary.file, &primary.name, 4) {
        for (cfile, clabel, cline) in callers.into_iter().take(4) {
            if let Some(src) = read_cached(&cfile) {
                let start = cline.saturating_sub(1).max(1);
                let end = cline.saturating_add(1);
                let excerpt = slice_lines(&src, start, end);
                if !excerpt.is_empty() {
                    lod1.push(PackSection {
                        lod: 1,
                        label: format!("caller {clabel}"),
                        path: cfile,
                        line: start,
                        end_line: end,
                        est_tokens: est_tokens(&excerpt),
                        content: excerpt,
                        stubbed: false,
                    });
                }
            }
        }
    }

    // LOD 2: AST-folded skeletons of 1-hop callees and same-file siblings.
    if has_contracts {
        let mut seen_skel = HashSet::new();
        seen_skel.insert((primary.file.clone(), primary.label.clone()));
        if let Ok(mut stmt) = c.prepare(
            "SELECT DISTINCT f.path, nc.label, nc.line, nc.end_line, nc.signature, nc.doc_lead
             FROM calls cl
             JOIN files cf ON cf.id = cl.file
             JOIN node_contracts nc ON lower(nc.name) = lower(cl.dst)
             JOIN files f ON f.id = nc.file
             WHERE cf.path = ?1 AND lower(cl.src) = lower(?2) AND nc.signature != ''
             ORDER BY (f.path = ?1) DESC, f.path, nc.line
             LIMIT 10",
        ) {
            if let Ok(rows) = stmt.query_map(params![&primary.file, &primary.name], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, u32>(2)?,
                    r.get::<_, u32>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            }) {
                for (fpath, lbl, ln, eln, sig, doc) in rows.flatten() {
                    if !seen_skel.insert((fpath.clone(), lbl.clone())) {
                        continue;
                    }
                    let span = eln.saturating_sub(ln).saturating_add(1);
                    let text = if doc.is_empty() {
                        format!("{sig} {{ /* {span}L */ }}")
                    } else {
                        format!("{sig} {{ /* {span}L */ }} // {doc}")
                    };
                    lod2.push(PackSection {
                        lod: 2,
                        label: lbl,
                        path: fpath,
                        line: ln,
                        end_line: eln,
                        est_tokens: est_tokens(&text),
                        content: text,
                        stubbed: false,
                    });
                }
            }
        }
        if let Ok(mut stmt) = c.prepare(
            "SELECT f.path, nc.label, nc.line, nc.end_line, nc.signature, nc.doc_lead
             FROM node_contracts nc JOIN files f ON f.id = nc.file
             WHERE f.path = ?1 AND nc.signature != ''
             ORDER BY nc.line ASC
             LIMIT 12",
        ) {
            if let Ok(rows) = stmt.query_map([&primary.file], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, u32>(2)?,
                    r.get::<_, u32>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            }) {
                for (fpath, lbl, ln, eln, sig, doc) in rows.flatten() {
                    if !seen_skel.insert((fpath.clone(), lbl.clone())) {
                        continue;
                    }
                    let span = eln.saturating_sub(ln).saturating_add(1);
                    let text = if doc.is_empty() {
                        format!("{sig} {{ /* {span}L */ }}")
                    } else {
                        format!("{sig} {{ /* {span}L */ }} // {doc}")
                    };
                    lod2.push(PackSection {
                        lod: 2,
                        label: lbl,
                        path: fpath,
                        line: ln,
                        end_line: eln,
                        est_tokens: est_tokens(&text),
                        content: text,
                        stubbed: false,
                    });
                }
            }
        }
    }

    // Priority pack: LOD 0 -> LOD 3 invariants -> LOD 1 contracts/call-sites -> LOD 2 skeletons.
    let mut used = 0usize;
    let mut omitted = 0usize;
    let mut sections = Vec::new();
    for group in [lod0, lod3, lod1, lod2] {
        for sec in group {
            if (sec.lod == 0 && sections.is_empty()) || used + sec.est_tokens <= budget {
                used += sec.est_tokens;
                sections.push(sec);
            } else {
                omitted += 1;
            }
        }
    }

    Ok(PackCapsule {
        target: target.to_string(),
        resolved_file: primary.file,
        resolved_symbol: Some(primary.label),
        budget_tokens: budget,
        estimated_tokens: used,
        omitted_items: omitted,
        sections,
    })
}

pub fn format_pack(cap: &PackCapsule) -> String {
    if cap.sections.is_empty() {
        return format!("No indexed symbol or file matched `{}`.", cap.target);
    }
    let mut out = String::new();
    let title = match &cap.resolved_symbol {
        Some(s) => format!("{}#{}", cap.resolved_file, s),
        None => cap.resolved_file.clone(),
    };
    out.push_str(&format!(
        "## Edit Capsule: {title} (~{}/{} tok, {} omitted)\n",
        cap.estimated_tokens, cap.budget_tokens, cap.omitted_items
    ));
    let titles = [
        (0u8, "### Target (LOD 0)"),
        (1u8, "### Contracts & Call Sites (LOD 1)"),
        (2u8, "### Skeletons (LOD 2)"),
        (3u8, "### Invariants & Memory (LOD 3)"),
    ];
    for (lod, heading) in titles {
        let items: Vec<&PackSection> = cap.sections.iter().filter(|s| s.lod == lod).collect();
        if items.is_empty() {
            continue;
        }
        out.push_str(heading);
        out.push('\n');
        for item in items {
            match lod {
                0 => {
                    if item.stubbed {
                        out.push_str(&item.content);
                        out.push('\n');
                    } else {
                        out.push_str(&format!(
                            "#### {}:L{}-L{} `{}`\n{}",
                            item.path, item.line, item.end_line, item.label, item.content
                        ));
                        if !item.content.ends_with('\n') {
                            out.push('\n');
                        }
                    }
                }
                1 if item.label.starts_with("caller ") => {
                    out.push_str(&format!(
                        "- {}:L{}-L{} ({})\n{}",
                        item.path, item.line, item.end_line, item.label, item.content
                    ));
                    if !item.content.ends_with('\n') {
                        out.push('\n');
                    }
                }
                _ => {
                    if item.line > 0 {
                        out.push_str(&format!("- {}:L{} {}\n", item.path, item.line, item.content));
                    } else {
                        out.push_str(&format!("- {}\n", item.content));
                    }
                }
            }
        }
    }
    out
}
