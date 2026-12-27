//! Fast multi-file code inspection primitives: symbol outlines with line ranges,
//! batched literal/regex search, and budgeted multi-range file slicing.

use super::*;
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutlineSymbol {
    pub name: String,
    pub label: String,
    pub kind: String,
    pub line: u32,
    pub end_line: u32,
    pub lines: u32,
    pub incoming: usize,
    pub outgoing: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileOutline {
    pub path: String,
    pub total_lines: usize,
    pub symbols: Vec<OutlineSymbol>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum SearchMode {
    #[default]
    Content,
    Files,
    Count,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeSearchQuery {
    pub pattern: String,
    #[serde(default)]
    pub regex: bool,
    #[serde(default)]
    pub ignore_case: bool,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub ext: Option<String>,
    #[serde(default)]
    pub glob: Option<String>,
    #[serde(default)]
    pub exclude: Option<String>,
    #[serde(default)]
    pub mode: SearchMode,
    #[serde(default)]
    pub context: usize,
    #[serde(default = "default_max_results")]
    pub max_results: usize,
}

fn default_max_results() -> usize {
    40
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeSearchMatch {
    pub file: String,
    pub line: usize,
    pub text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub context_before: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub context_after: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeSearchResult {
    pub pattern: String,
    pub mode: SearchMode,
    pub files_matched: usize,
    pub total_matches: usize,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<CodeSearchMatch>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub file_counts: Vec<(String, usize)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchSearchReport {
    pub results: Vec<CodeSearchResult>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SliceSpec {
    pub path: String,
    pub ranges: Vec<(usize, usize)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SliceChunk {
    pub start: usize,
    pub end: usize,
    pub lines: Vec<(usize, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileSlice {
    pub path: String,
    pub total_lines: usize,
    pub chunks: Vec<SliceChunk>,
    #[serde(skip)]
    pub stamp: String,
    #[serde(skip)]
    pub skipped: bool,
    #[serde(skip)]
    pub remaining: Option<String>,
}

fn is_forbidden_rel(rel: &str) -> bool {
    let lower = rel.replace('\\', "/").to_ascii_lowercase();
    lower
        .split('/')
        .any(|part| matches!(part, ".." | ".git" | "secrets"))
}

fn resolve_safe_file(canon_root: &Path, raw: &str) -> Result<(PathBuf, String)> {
    let trimmed = raw.trim().replace('\\', "/");
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) || is_forbidden_rel(&trimmed) {
        return Err(fail(format!("Invalid or disallowed path: {raw}")));
    }
    let candidate = Path::new(&trimmed);
    let abs_input = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        canon_root.join(candidate)
    };
    let abs = abs_input
        .canonicalize()
        .map_err(|_| fail(format!("File not found: {raw}")))?;
    if !abs.starts_with(canon_root) || !abs.is_file() {
        return Err(fail(format!("Path escapes project root: {raw}")));
    }
    let rel = abs
        .strip_prefix(canon_root)
        .map_err(|_| fail(format!("Path escapes project root: {raw}")))?
        .to_string_lossy()
        .replace('\\', "/");
    if is_forbidden_rel(&rel) {
        return Err(fail(format!("Access to sensitive path denied: {rel}")));
    }
    Ok((abs, rel))
}

fn load_call_counts(
    c: &Connection,
    file_id: i64,
) -> (HashMap<String, usize>, HashMap<String, usize>) {
    let mut incoming_map = HashMap::new();
    if let Ok(mut stmt) = c.prepare_cached(
        "SELECT calls.dst, count(*) FROM calls
         WHERE calls.dst IN (SELECT name FROM nodes WHERE file=?1)
         GROUP BY calls.dst",
    ) {
        if let Ok(rows) =
            stmt.query_map([file_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?)))
        {
            for r in rows.flatten() {
                incoming_map.insert(r.0, r.1);
            }
        }
    }
    let mut outgoing_map = HashMap::new();
    if let Ok(mut stmt) = c.prepare_cached(
        "SELECT calls.src, count(*) FROM calls
         WHERE calls.file=?1 AND calls.src IN (SELECT name FROM nodes WHERE file=?1)
         GROUP BY calls.src",
    ) {
        if let Ok(rows) =
            stmt.query_map([file_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?)))
        {
            for r in rows.flatten() {
                outgoing_map.insert(r.0, r.1);
            }
        }
    }
    (incoming_map, outgoing_map)
}

pub(super) fn outline_from_source(
    parsers: &mut HashMap<parser::Lang, tree_sitter::Parser>,
    rel: &str,
    source: &str,
    incoming_map: &HashMap<String, usize>,
    outgoing_map: &HashMap<String, usize>,
    min_lines: usize,
) -> Vec<OutlineSymbol> {
    let Some(parsed) = parser::parse_with_cache(parsers, rel, source) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(parsed.nodes.len());
    for (idx, (name, label, kind, line)) in parsed.nodes.into_iter().enumerate() {
        let end_line = parsed
            .node_ends
            .get(idx)
            .copied()
            .filter(|&e| e >= line)
            .unwrap_or(line);
        let lines = end_line.saturating_sub(line).saturating_add(1);
        if (lines as usize) < min_lines {
            continue;
        }
        let incoming = *incoming_map.get(&name).unwrap_or(&0);
        let outgoing = *outgoing_map.get(&name).unwrap_or(&0);
        out.push(OutlineSymbol {
            name,
            label,
            kind,
            line,
            end_line,
            lines,
            incoming,
            outgoing,
        });
    }
    out.sort_by_key(|s| (s.line, std::cmp::Reverse(s.lines)));
    out
}

/// Produce symbol outlines with line ranges (`line..=end_line`) for specific files,
/// or list the longest symbols across the project when `paths` is empty.
pub fn outline(
    root: &Path,
    id: &str,
    paths: &[String],
    min_lines: usize,
    limit: usize,
) -> Result<Vec<FileOutline>> {
    let canon_root = root.canonicalize().map_err(DbError::from)?;
    let db_path = storage::path(id);
    let conn = db_path.is_file().then(|| read(&db_path).ok()).flatten();
    let has_end_line = conn.as_ref().is_some_and(nodes_has_end_line);
    let mut parsers = HashMap::new();
    let max_items = limit.clamp(1, 200);

    if paths.is_empty() {
        let Some(c) = conn.as_ref() else {
            return Err(fail("No code index found. Run `aimem code index` or pass file paths."));
        };
        if !has_end_line {
            return Err(fail("Code index predates end_line metadata. Run `aimem code index --rebuild`."));
        }
        let min_l = min_lines.max(1) as i64;
        let mut stmt = c.prepare(
            "SELECT f.path, n.name, n.label, n.kind, n.line, n.end_line,
                    (CASE WHEN n.end_line >= n.line THEN n.end_line - n.line + 1 ELSE 1 END) AS span
             FROM nodes n JOIN files f ON f.id = n.file
             WHERE n.end_line >= n.line AND (n.end_line - n.line + 1) >= ?1
             ORDER BY span DESC, f.path, n.line
             LIMIT ?2",
        )?;
        let mut by_file: BTreeMap<String, Vec<OutlineSymbol>> = BTreeMap::new();
        let mut order: Vec<String> = Vec::new();
        for row in stmt.query_map(params![min_l, max_items as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, u32>(4)?,
                r.get::<_, u32>(5)?,
                r.get::<_, u32>(6)?,
            ))
        })? {
            let (path, name, label, kind, line, end_line, lines) = row?;
            if !by_file.contains_key(&path) {
                order.push(path.clone());
            }
            by_file.entry(path).or_default().push(OutlineSymbol {
                name,
                label,
                kind,
                line,
                end_line,
                lines,
                incoming: 0,
                outgoing: 0,
            });
        }
        let mut out = Vec::new();
        for path in order {
            let total_lines = fs::read_to_string(canon_root.join(&path))
                .map(|s| s.lines().count())
                .unwrap_or(0);
            if let Some(symbols) = by_file.remove(&path) {
                out.push(FileOutline {
                    path,
                    total_lines,
                    symbols,
                });
            }
        }
        return Ok(out);
    }

    let mut out = Vec::new();
    for raw in paths.iter().take(40) {
        let resolved_rel = conn
            .as_ref()
            .and_then(|c| resolve_file_path(c, raw).ok().flatten());
        let (abs, rel) = match resolved_rel {
            Some(r) => resolve_safe_file(&canon_root, &r)?,
            None => resolve_safe_file(&canon_root, raw)?,
        };
        let source = fs::read_to_string(&abs).ok();
        let total_lines = source.as_deref().map(|s| s.lines().count()).unwrap_or(0);

        let mut symbols: Vec<OutlineSymbol> = Vec::new();
        let mut incoming_map = HashMap::new();
        let mut outgoing_map = HashMap::new();
        let mut needs_reparse = true;

        if let Some(c) = conn.as_ref() {
            let file_id: Option<i64> = c
                .query_row("SELECT id FROM files WHERE path=?1", [&rel], |r| r.get(0))
                .optional()
                .ok()
                .flatten();
            if let Some(fid) = file_id {
                let (inc, out_m) = load_call_counts(c, fid);
                incoming_map = inc;
                outgoing_map = out_m;
                if has_end_line {
                    let mut stmt = c.prepare(
                        "SELECT name, label, kind, line, end_line
                         FROM nodes WHERE file=?1 ORDER BY line ASC, name ASC",
                    )?;
                    let rows: Vec<(String, String, String, u32, u32)> = stmt
                        .query_map([fid], |r| {
                            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    if !rows.is_empty() && rows.iter().all(|(_, _, _, _, end)| *end > 0) {
                        needs_reparse = false;
                        for (name, label, kind, line, end_line) in rows {
                            let end = end_line.max(line);
                            let lines = end.saturating_sub(line).saturating_add(1);
                            if (lines as usize) < min_lines {
                                continue;
                            }
                            let incoming = *incoming_map.get(&name).unwrap_or(&0);
                            let outgoing = *outgoing_map.get(&name).unwrap_or(&0);
                            symbols.push(OutlineSymbol {
                                name,
                                label,
                                kind,
                                line,
                                end_line: end,
                                lines,
                                incoming,
                                outgoing,
                            });
                        }
                    }
                }
            }
        }

        if needs_reparse {
            if let Some(src) = source.as_deref() {
                symbols = outline_from_source(
                    &mut parsers,
                    &rel,
                    src,
                    &incoming_map,
                    &outgoing_map,
                    min_lines,
                );
            }
        }
        symbols.truncate(max_items);
        out.push(FileOutline {
            path: rel,
            total_lines,
            symbols,
        });
    }
    Ok(out)
}

pub fn format_outline(outlines: &[FileOutline], max_chars: usize) -> String {
    let mut out = String::new();
    let cap = max_chars.max(200);
    for file in outlines {
        let header = format!("## Outline: {} ({} lines)\n", file.path, file.total_lines);
        if out.len() + header.len() > cap && !out.is_empty() {
            out.push_str("[truncated]\n");
            break;
        }
        out.push_str(&header);
        if file.symbols.is_empty() {
            out.push_str("  (no matching symbols)\n");
            continue;
        }
        for s in &file.symbols {
            let calls = if s.incoming > 0 || s.outgoing > 0 {
                format!(", in {}, out {}", s.incoming, s.outgoing)
            } else {
                String::new()
            };
            let line = format!(
                "  L{}-L{} [{}] {} ({}L{calls})\n",
                s.line, s.end_line, s.kind, s.label, s.lines
            );
            if out.len() + line.len() > cap {
                out.push_str("  [truncated]\n");
                return out;
            }
            out.push_str(&line);
        }
    }
    out
}

enum CompiledMatcher {
    Regex(regex::Regex),
    Literal(String, bool),
}

impl CompiledMatcher {
    fn is_match(&self, line: &str) -> bool {
        match self {
            Self::Regex(re) => re.is_match(line),
            Self::Literal(needle, ignore_case) => {
                if *ignore_case {
                    line.to_lowercase().contains(needle)
                } else {
                    line.contains(needle.as_str())
                }
            }
        }
    }
}

struct PreparedQuery<'a> {
    spec: &'a CodeSearchQuery,
    matcher: CompiledMatcher,
    path_prefix: Option<String>,
    ext_filter: Option<String>,
    glob_patterns: Vec<String>,
    exclude_patterns: Vec<String>,
    max_results: usize,
    ctx_lines: usize,
    matched_files: HashSet<String>,
    counts: BTreeMap<String, usize>,
    matches: Vec<CodeSearchMatch>,
    total_matches: usize,
    truncated: bool,
}

fn parse_pattern_list(raw: Option<&str>) -> Vec<String> {
    raw.map(|s| {
        s.split(',')
            .map(|p| p.trim().replace('\\', "/").to_ascii_lowercase())
            .filter(|p| !p.is_empty())
            .collect()
    })
    .unwrap_or_default()
}

fn matches_any_glob(patterns: &[String], rel_lower: &str) -> bool {
    let base = rel_lower.rsplit('/').next().unwrap_or(rel_lower);
    patterns.iter().any(|pat| {
        if pat.contains('/') {
            engine::wildcard_match(pat, rel_lower)
        } else {
            engine::wildcard_match(pat, base)
        }
    })
}

impl<'a> PreparedQuery<'a> {
    fn accepts_file(&self, rel: &str) -> bool {
        let lower = rel.to_ascii_lowercase();
        if let Some(ref prefix) = self.path_prefix {
            if !lower.starts_with(prefix) && !lower.contains(&format!("/{prefix}")) {
                return false;
            }
        }
        if let Some(ref ext) = self.ext_filter {
            let actual = lower.rsplit('.').next().unwrap_or("");
            if actual != *ext {
                return false;
            }
        }
        if !self.glob_patterns.is_empty() && !matches_any_glob(&self.glob_patterns, &lower) {
            return false;
        }
        if !self.exclude_patterns.is_empty() && matches_any_glob(&self.exclude_patterns, &lower) {
            return false;
        }
        true
    }
}

/// Execute up to 20 literal/regex queries across the repository in a single file-read pass.
pub fn batch_search(root: &Path, queries: &[CodeSearchQuery]) -> Result<BatchSearchReport> {
    if queries.is_empty() {
        return Err(fail("Provide at least one search pattern"));
    }
    if queries.len() > 20 {
        return Err(fail("At most 20 queries are supported per batch search"));
    }
    let canon_root = root.canonicalize().map_err(DbError::from)?;
    let mut prepared = Vec::with_capacity(queries.len());
    for q in queries {
        if q.pattern.is_empty() {
            return Err(fail("Search pattern cannot be empty"));
        }
        let matcher = if q.regex {
            let re = RegexBuilder::new(&q.pattern)
                .case_insensitive(q.ignore_case)
                .size_limit(2 * 1024 * 1024)
                .build()
                .map_err(|e| fail(format!("Invalid regex '{}': {e}", q.pattern)))?;
            CompiledMatcher::Regex(re)
        } else if q.ignore_case {
            CompiledMatcher::Literal(q.pattern.to_lowercase(), true)
        } else {
            CompiledMatcher::Literal(q.pattern.clone(), false)
        };
        let path_prefix = q
            .path
            .as_deref()
            .map(|p| p.trim().replace('\\', "/").trim_matches('/').to_ascii_lowercase())
            .filter(|p| !p.is_empty());
        let ext_filter = q
            .ext
            .as_deref()
            .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|e| !e.is_empty());
        prepared.push(PreparedQuery {
            spec: q,
            matcher,
            path_prefix,
            ext_filter,
            glob_patterns: parse_pattern_list(q.glob.as_deref()),
            exclude_patterns: parse_pattern_list(q.exclude.as_deref()),
            max_results: q.max_results.clamp(1, 200),
            ctx_lines: q.context.min(5),
            matched_files: HashSet::new(),
            counts: BTreeMap::new(),
            matches: Vec::new(),
            total_matches: 0,
            truncated: false,
        });
    }

    let files = engine::searchable_files(&canon_root)?;
    for rel in files {
        let active: Vec<usize> = prepared
            .iter()
            .enumerate()
            .filter(|(_, pq)| pq.accepts_file(&rel))
            .map(|(i, _)| i)
            .collect();
        if active.is_empty() {
            continue;
        }
        let full = canon_root.join(&rel);
        let Ok(meta) = fs::metadata(&full) else {
            continue;
        };
        if !meta.is_file() || meta.len() > 1024 * 1024 {
            continue;
        }
        let Ok(bytes) = fs::read(&full) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        for qi in active {
            let pq = &mut prepared[qi];
            for (idx, line) in lines.iter().enumerate() {
                if !pq.matcher.is_match(line) {
                    continue;
                }
                pq.total_matches += 1;
                pq.matched_files.insert(rel.clone());
                *pq.counts.entry(rel.clone()).or_insert(0) += 1;
                if pq.spec.mode == SearchMode::Content {
                    if pq.matches.len() < pq.max_results {
                        let start = idx.saturating_sub(pq.ctx_lines);
                        let end = (idx + 1 + pq.ctx_lines).min(lines.len());
                        let context_before = lines[start..idx]
                            .iter()
                            .map(|s| crate::text::truncate_chars(s, 200))
                            .collect();
                        let context_after = lines[(idx + 1)..end]
                            .iter()
                            .map(|s| crate::text::truncate_chars(s, 200))
                            .collect();
                        pq.matches.push(CodeSearchMatch {
                            file: rel.clone(),
                            line: idx + 1,
                            text: crate::text::truncate_chars(line, 240),
                            context_before,
                            context_after,
                        });
                    } else {
                        pq.truncated = true;
                    }
                }
            }
        }
    }

    let mut any_truncated = false;
    let results = prepared
        .into_iter()
        .map(|pq| {
            let mut file_counts: Vec<(String, usize)> = if pq.spec.mode == SearchMode::Content {
                Vec::new()
            } else {
                let mut v: Vec<(String, usize)> = pq.counts.into_iter().collect();
                if pq.spec.mode == SearchMode::Count {
                    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                }
                v
            };
            let mut truncated = pq.truncated;
            if pq.spec.mode != SearchMode::Content && file_counts.len() > pq.max_results {
                file_counts.truncate(pq.max_results);
                truncated = true;
            }
            any_truncated |= truncated;
            CodeSearchResult {
                pattern: pq.spec.pattern.clone(),
                mode: pq.spec.mode,
                files_matched: pq.matched_files.len(),
                total_matches: pq.total_matches,
                truncated,
                matches: pq.matches,
                file_counts,
            }
        })
        .collect();
    Ok(BatchSearchReport {
        results,
        truncated: any_truncated,
    })
}

pub fn format_batch_search(report: &BatchSearchReport, max_chars: usize) -> String {
    let mut out = String::new();
    let cap = max_chars.max(200);
    for (idx, res) in report.results.iter().enumerate() {
        let mode_label = match res.mode {
            SearchMode::Content => "content",
            SearchMode::Files => "files",
            SearchMode::Count => "count",
        };
        let head = format!(
            "## Query {} [{mode_label}] `{}` ({} matches in {} files)\n",
            idx + 1,
            res.pattern,
            res.total_matches,
            res.files_matched
        );
        if out.len() + head.len() > cap && !out.is_empty() {
            out.push_str("[truncated]\n");
            break;
        }
        out.push_str(&head);
        match res.mode {
            SearchMode::Files => {
                for (file, _) in &res.file_counts {
                    let row = format!("  {file}\n");
                    if out.len() + row.len() > cap {
                        out.push_str("  [truncated]\n");
                        return out;
                    }
                    out.push_str(&row);
                }
            }
            SearchMode::Count => {
                for (file, cnt) in &res.file_counts {
                    let row = format!("  {cnt:>4}  {file}\n");
                    if out.len() + row.len() > cap {
                        out.push_str("  [truncated]\n");
                        return out;
                    }
                    out.push_str(&row);
                }
            }
            SearchMode::Content => {
                for m in &res.matches {
                    let row = format!("  {}:{}: {}\n", m.file, m.line, m.text);
                    if out.len() + row.len() > cap {
                        out.push_str("  [truncated]\n");
                        return out;
                    }
                    out.push_str(&row);
                }
            }
        }
        if res.truncated {
            out.push_str("  [more matches omitted]\n");
        }
    }
    out
}

fn parse_range_list(raw: &str) -> Option<Vec<(usize, usize)>> {
    let mut ranges = Vec::new();
    for part in raw.split(',') {
        let p = part.trim();
        if p.is_empty() {
            return None;
        }
        if let Some((a, b)) = p.split_once('-') {
            let start = a.trim().parse::<usize>().ok()?;
            let end = b.trim().parse::<usize>().ok()?;
            if start == 0 || end == 0 {
                return None;
            }
            ranges.push((start.min(end), start.max(end)));
        } else {
            let line = p.parse::<usize>().ok()?;
            if line == 0 {
                return None;
            }
            ranges.push((line, line));
        }
    }
    (!ranges.is_empty()).then_some(ranges)
}

/// Parse `"path:start-end,s2-e2"` safely (preserving Windows drive letters like `C:\...`).
pub fn parse_slice_spec(raw: &str) -> Result<SliceSpec> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(fail("Slice spec cannot be empty"));
    }
    if let Some((left, right)) = trimmed.rsplit_once(':') {
        if !left.is_empty() && !(left.len() == 1 && left.as_bytes()[0].is_ascii_alphabetic()) {
            if let Some(ranges) = parse_range_list(right) {
                return Ok(SliceSpec {
                    path: left.to_string(),
                    ranges,
                });
            }
        }
    }
    Ok(SliceSpec {
        path: trimmed.to_string(),
        ranges: vec![(1, 120)],
    })
}

fn merge_ranges(mut ranges: Vec<(usize, usize)>, total_lines: usize) -> Vec<(usize, usize)> {
    if total_lines == 0 {
        return Vec::new();
    }
    ranges = ranges
        .into_iter()
        .filter_map(|(s, e)| {
            let start = s.max(1);
            let end = e.min(total_lines);
            (start <= end).then_some((start, end))
        })
        .collect();
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in ranges {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 + 1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }
    merged
}

pub fn read_guarded_source(root: &Path, raw: &str) -> Result<(String, String)> {
    let (abs, rel) = resolve_safe_file(&root.canonicalize()?, raw)?;
    if fs::metadata(&abs)?.len() > 2 * 1024 * 1024 {
        return Err(fail(format!("File too large for slice (>2 MiB): {rel}")));
    }
    Ok((rel, fs::read_to_string(abs)?))
}

fn subtract_ranges(requests: &[(usize, usize)], seen: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut missing = Vec::new();
    let mut index = 0;
    for &(start, end) in requests {
        let mut next = start;
        while index < seen.len() && seen[index].0 <= end {
            let (lo, hi) = seen[index];
            if lo > next {
                missing.push((next, lo - 1));
            }
            next = next.max(hi + 1);
            if hi >= end {
                break;
            }
            index += 1;
        }
        if next <= end {
            missing.push((next, end));
        }
    }
    missing
}

fn range_list(ranges: &[(usize, usize)]) -> String {
    ranges.iter().map(|(s, e)| format!("{s}-{e}")).collect::<Vec<_>>().join(",")
}

pub(super) fn source_stamp(source: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(source.as_bytes()))
}

pub(super) fn stamp_covers_range(stored: &str, stamp: &str, start: usize, end: usize) -> bool {
    if stored == stamp {
        return true;
    }
    let Some(rest) = stored
        .strip_prefix(stamp)
        .and_then(|s| s.strip_prefix(':'))
    else {
        return false;
    };
    if rest == "*" {
        return true;
    }
    let max_line = end.max(start);
    let Some(seen) = parse_range_list(rest).map(|r| merge_ranges(r, max_line)) else {
        return false;
    };
    let req = merge_ranges(vec![(start.max(1), max_line)], max_line);
    !req.is_empty() && subtract_ranges(&req, &seen).is_empty()
}

fn slice_header(path: &str, start: usize, end: usize, total: usize) -> String {
    format!("## {path}:{start}-{end} (of {total} lines)\n")
}

fn slice_row(n: usize, text: &str) -> String {
    format!("{n:>4}: {text}\n")
}

impl FileSlice {
    pub fn full_read_stamp(root: &Path, path: &str) -> Result<(String, String)> {
        let (rel, text) = read_guarded_source(root, path)?;
        Ok((rel, source_stamp(&text)))
    }

    /// Build the page and its receipts from the same source snapshot. The formatter
    /// uses the same headers and rows so it cannot silently drop a recorded line.
    pub fn read_page(
        root: &Path,
        specs: &[SliceSpec],
        max_chars: usize,
        history: &HashMap<String, String>,
        force: bool,
    ) -> Result<Vec<Self>> {
        if specs.is_empty() || specs.len() > 30 {
            return Err(fail("Provide between 1 and 30 slice specs"));
        }
        let canon = root.canonicalize()?;
        let mut files: Vec<SliceSpec> = Vec::new();
        for spec in specs {
            let (_, rel) = resolve_safe_file(&canon, &spec.path)?;
            if let Some(first) = files.iter_mut().find(|f| f.path == rel) {
                first.ranges.extend_from_slice(&spec.ranges);
            } else {
                files.push(SliceSpec { path: rel, ranges: spec.ranges.clone() });
            }
        }
        let mut budget = max_chars.max(200);
        let mut page = Vec::new();
        for spec in files {
            let (path, text) = read_guarded_source(&canon, &spec.path)?;
            let version = source_stamp(&text);
            let all_lines: Vec<_> = text.lines().collect();
            let total_lines = all_lines.len();
            let requested = merge_ranges(spec.ranges, total_lines);
            let mut seen = match history.get(&path) {
                Some(st) if *st == version => vec![(1, total_lines)],
                Some(st) => st.strip_prefix(&version)
                    .and_then(|s| s.strip_prefix(':'))
                    .and_then(parse_range_list)
                    .map(|r| merge_ranges(r, total_lines))
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            let missing = if force { requested.clone() } else { subtract_ranges(&requested, &seen) };
            let skipped = !requested.is_empty() && missing.is_empty();
            let mut chunks = Vec::new();
            let mut remaining = Vec::new();
            for (start, end) in missing {
                let mut lines = Vec::new();
                // Reserve the largest possible heading, including the end line number.
                let head = slice_header(&path, start, end, total_lines).len();
                let mut available = budget.saturating_sub(head);
                for n in start..=end {
                    let content = all_lines[n - 1];
                    let cost = slice_row(n, content).len();
                    if cost > available {
                        remaining.push((n, end));
                        break;
                    }
                    available -= cost;
                    lines.push((n, content.to_owned()));
                }
                if let Some(&(last, _)) = lines.last() {
                    let spent = budget.saturating_sub(head) - available;
                    budget -= spent + slice_header(&path, start, last, total_lines).len();
                    seen.push((start, last));
                    chunks.push(SliceChunk { start, end: last, lines });
                }
            }
            let seen = merge_ranges(seen, total_lines);
            let stamp = if seen == [(1, total_lines)] {
                version
            } else {
                format!("{version}:{}", range_list(&seen))
            };
            let remaining = (!remaining.is_empty()).then(|| format!("{path}:{}", range_list(&remaining)));
            page.push(FileSlice { path, total_lines, chunks, stamp, skipped, remaining });
        }
        Ok(page)
    }
}

/// Read budgeted line slices from multiple project files while enforcing root and secret guards.
pub fn read_slices(root: &Path, specs: &[SliceSpec], max_chars: usize) -> Result<Vec<FileSlice>> {
    FileSlice::read_page(root, specs, max_chars, &HashMap::new(), false)
}

pub fn format_slices(slices: &[FileSlice], max_chars: usize) -> String {
    let mut out = String::new();
    let cap = max_chars.max(200);
    for fs in slices {
        for chunk in &fs.chunks {
            let head = slice_header(&fs.path, chunk.start, chunk.end, fs.total_lines);
            if out.len() + head.len() > cap {
                out.push_str("[truncated]\n");
                return out;
            }
            out.push_str(&head);
            for (n, text) in &chunk.lines {
                let row = slice_row(*n, text);
                if out.len() + row.len() > cap {
                    out.push_str("[truncated]\n");
                    return out;
                }
                out.push_str(&row);
            }
        }
    }
    for file in slices {
        if file.chunks.is_empty() && file.remaining.is_none() && !file.skipped {
            out.push_str(&format!("## {} ({} lines, empty range)\n", file.path, file.total_lines));
        }
        if let Some(spec) = &file.remaining {
            out.push_str(&format!("[continue: {spec}]\n"));
        }
    }
    if slices.iter().all(|s| s.chunks.is_empty()) && slices.iter().any(|s| s.remaining.is_some()) {
        out.push_str("[increase max_chars to fit the next line]\n");
    }
    out
}
