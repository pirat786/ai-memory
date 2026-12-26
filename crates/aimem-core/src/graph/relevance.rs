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

// Use the local corpus, including comments and docstrings. Rare matches carry more weight.
fn concepts(root: &Path, query: &str) -> Vec<Concept> {
    let custom = crate::db::load_config().aliases;
    let mut groups: Vec<_> = tokenize_with_aliases(query, &custom)
        .into_iter()
        .map(|term| {
            let mut aliases = expand_aliases(&term, &custom);
            aliases.insert(0, term);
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
    let needles: Vec<_> = prefixes
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect();
    let paths = engine::matching_any(root, &needles);
    if paths.len() > 512 {
        return groups;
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
    groups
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

fn candidates(
    c: &Connection,
    concepts: &[Concept],
    literal: &str,
    ambiguous: &HashSet<String>,
) -> Result<Vec<Hit>> {
    let mut semantic = crate::semantic::Query::new(literal);
    let mut file_similarity = HashMap::new();
    let mut scores = HashMap::new();
    let mut next_line = HashMap::new();
    let mut stmt = c.prepare(
        "SELECT path,name,line FROM nodes JOIN files ON nodes.file=files.id ORDER BY path,line DESC,name",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, u32>(2)?,
        ))
    })?;
    let file_count = c.query_row("SELECT count(*) FROM files", [], |row| {
        row.get::<_, usize>(0)
    })?;
    let mut hits = Vec::new();
    for row in rows {
        let (file, name, line) = row?;
        // The index stores starts only. Stop at the next definition in this file.
        let end = next_line.insert(file.clone(), line).unwrap_or(u32::MAX);
        let path_scores = scores.entry(file.clone()).or_insert_with(|| {
            let lower = file.to_lowercase();
            let stem = Path::new(&lower)
                .file_stem()
                .and_then(|v| v.to_str())
                .unwrap_or("");
            concepts
                .iter()
                .map(|group| {
                    let lexical =
                        strength(stem, &group.aliases).max(strength(&lower, &group.aliases).min(3));
                    lexical + group.evidence.get(&file).copied().unwrap_or_default()
                })
                .collect::<Vec<_>>()
        });
        let lower = name.to_lowercase();
        let mut score = 0;
        let mut coverage = 0;
        for (concept, path) in concepts.iter().zip(path_scores) {
            let label = strength(&lower, &concept.aliases);
            if label + *path > 0 {
                coverage += 1;
            }
            let start_score = score;
            score += label * 3 + *path * 2;
            if let Some(lines) = concept.occurrences.get(&file) {
                let first = lines.partition_point(|position| *position < line);
                if let Some(position) = lines.get(first).filter(|position| **position < end) {
                    score += 12 + 8i32.saturating_sub((position - line) as i32).max(0);
                }
            }
            // A whole word in a small set of documents carries more evidence than a prefix.
            if let Some(positions) = concept.literals.get(&file) {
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
        if lower == literal || file.eq_ignore_ascii_case(literal) {
            score += 200
        }
        if let Some(model) = semantic.as_mut() {
            let (path, parts) = file_similarity.entry(file.clone()).or_insert_with(|| {
                let path = Path::new(&file).with_extension("");
                let parts: Vec<_> = path
                    .iter()
                    .rev()
                    .take(3)
                    .filter_map(|s| s.to_str())
                    .collect();
                let label = parts.join(" ");
                (model.similarity(&label), model.coverage(&label, Vec::new()))
            });
            let symbol = model.similarity(&name);
            let similarity = (symbol * 0.75 + *path * 0.25).max(*path * 0.85);
            let coverage = model.coverage(&name, parts.clone());
            let matching: Vec<_> = coverage
                .iter()
                .copied()
                .filter(|value| *value >= 0.4)
                .collect();
            if matching.len() >= 2 {
                score += (matching.iter().sum::<f32>() * 100. / coverage.len() as f32) as i32;
            }
            if similarity >= 0.33 {
                score += ((similarity - 0.25) * 210.) as i32;
            }
        }
        score += coverage * 18;
        if ambiguous.contains(&lower.to_ascii_lowercase()) {
            score -= 5
        }
        let test = query::is_test_path(&file);
        hits.push(Hit {
            score,
            file,
            name,
            line,
            test,
        });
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

/// Rank files and symbols by independent concepts, then expand through imports and call sites.
pub fn related_code(root: &Path, id: &str, query: &str) -> Result<RelatedCode> {
    let root = validate(root, id)?;
    let c = read(&storage::path(id))?;
    let concepts = concepts(&root, query);
    let ambiguous = query::ambiguous_names(&c)?;
    let mut hits = candidates(&c, &concepts, &query.trim().to_lowercase(), &ambiguous)?;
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
    hits.retain(|hit| hit.score > 0);
    hits.sort_by_key(|h| std::cmp::Reverse(h.score));
    let mut related = RelatedCode::default();
    let mut per_file = HashMap::new();
    let mut seen = HashSet::new();
    let top = hits.iter().find(|h| !h.test).map_or(0, |h| h.score);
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
        if related.definitions.len() <= 4 {
            links(&c, hit, &ambiguous, &mut related, &mut tests)?
        }
        if related.definitions.len() >= 6 {
            break;
        }
    }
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
