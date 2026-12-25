use super::*;

impl Database {
    pub fn find_duplicates(&self, project_id: Option<&str>) -> Result<Vec<DuplicateGroup>> {
        use std::collections::{HashMap, HashSet};
        let pid = project_id.filter(|s| !s.is_empty() && *s != "all");
        let items: Vec<Memory> = self
            .list_all_active_memories()?
            .into_iter()
            .filter(|m| pid.is_none_or(|p| m.project_id == p))
            .collect();

        let normalize = |s: &str| -> String {
            s.split_whitespace()
                .map(|w| w.to_lowercase())
                .collect::<Vec<_>>()
                .join(" ")
        };

        let mut exact_map: HashMap<(String, String), Vec<Memory>> = HashMap::new();
        for m in &items {
            let key = (m.project_id.clone(), normalize(&m.content));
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
            let tokens: HashSet<String> = m
                .content
                .split(|c: char| !c.is_alphanumeric())
                .map(|w| w.to_lowercase())
                .filter(|w| w.chars().count() >= 3)
                .collect();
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
                    let inter = list[i].1.intersection(&list[j].1).count();
                    let union = list[i].1.union(&list[j].1).count();
                    if union > 0 && (inter as f64 / union as f64) >= 0.72 {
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

    pub fn search_memories(
        &self,
        query: &str,
        project_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Memory>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.list_memories(project_id, limit);
        }
        let fts_query = build_fts_query(trimmed);
        let limit_i = limit as i64;
        let mut results = Vec::new();

        if !fts_query.is_empty() {
            let mut stmt = self.conn.prepare(
                "SELECT m.id,m.project_id,m.kind,m.content,m.tags,m.source_agent,m.created_at,m.updated_at,m.deleted_at
                 FROM memories_fts JOIN memories m ON m.rowid=memories_fts.rowid
                 WHERE memories_fts MATCH ?1 AND m.deleted_at IS NULL
                 AND (?2 IS NULL OR m.project_id=?2 OR m.project_id='global')
                 ORDER BY (instr(lower(m.content),lower(?3))>0 OR instr(lower(m.tags),lower(?3))>0) DESC,
                          bm25(memories_fts),m.updated_at DESC LIMIT ?4")?;
            results = stmt
                .query_map(
                    params![fts_query, project_id, trimmed, limit_i],
                    row_to_memory,
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if !results.is_empty() {
                return Ok(results);
            }
        }

        // Fallback LIKE search when query has no indexed matches
        let like = format!("%{}%", escape_like(trimmed));
        if let Some(pid) = project_id {
            let mut stmt = self.conn.prepare(
                "SELECT id, project_id, kind, content, tags, source_agent, created_at, updated_at, deleted_at
                 FROM memories
                 WHERE deleted_at IS NULL
                   AND (project_id = ?2 OR project_id = 'global')
                   AND (content LIKE ?1 ESCAPE '\\' OR tags LIKE ?1 ESCAPE '\\')
                 ORDER BY updated_at DESC
                 LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![like, pid, limit_i], row_to_memory)?;
            for r in rows {
                results.push(r?);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, project_id, kind, content, tags, source_agent, created_at, updated_at, deleted_at
                 FROM memories
                 WHERE deleted_at IS NULL
                   AND (content LIKE ?1 ESCAPE '\\' OR tags LIKE ?1 ESCAPE '\\')
                 ORDER BY updated_at DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![like, limit_i], row_to_memory)?;
            for r in rows {
                results.push(r?);
            }
        }
        Ok(results)
    }
}

fn build_fts_query(raw: &str) -> String {
    raw.split_whitespace()
        .filter(|s| s.chars().any(char::is_alphanumeric))
        .map(|s| {
            let term = format!("\"{}\"*", s.replace('"', "\"\""));
            match crate::context::alias(s) {
                Some(alias) => format!("({term} OR \"{alias}\"*)"),
                None => term,
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}
