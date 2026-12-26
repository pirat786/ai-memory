use super::*;

impl Database {
    pub fn get_analytics(
        &self,
        project_id: Option<&str>,
        db_path: &Path,
        context_limit_chars: usize,
    ) -> Result<MemoryAnalytics> {
        use std::collections::HashMap;
        let limit_chars = if context_limit_chars == 0 {
            12_000
        } else {
            context_limit_chars
        };

        let pid = project_id.filter(|s| !s.is_empty() && *s != "all");
        let deleted_count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE deleted_at IS NOT NULL",
            [],
            |r| r.get(0),
        )?;
        let db_size_bytes = std::fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);

        let all = self.list_all_active_memories()?;
        let mut active_count = 0usize;
        let mut total_chars = 0usize;
        let mut kind_map: HashMap<String, (usize, usize)> = HashMap::new();
        let mut agent_map: HashMap<String, (usize, usize)> = HashMap::new();
        let mut project_map: HashMap<String, (usize, usize)> = HashMap::new();

        for m in &all {
            let chars = m.content.chars().count();
            let pe = project_map.entry(m.project_id.clone()).or_insert((0, 0));
            pe.0 += 1;
            pe.1 += chars;

            if let Some(target) = pid {
                if m.project_id != target {
                    continue;
                }
            }
            active_count += 1;
            total_chars += chars;
            let ke = kind_map.entry(m.kind.clone()).or_insert((0, 0));
            ke.0 += 1;
            ke.1 += chars;
            let ae = agent_map.entry(m.source_agent.clone()).or_insert((0, 0));
            ae.0 += 1;
            ae.1 += chars;
        }

        let to_sorted = |map: HashMap<String, (usize, usize)>| -> Vec<CategoryStat> {
            let mut v: Vec<CategoryStat> = map
                .into_iter()
                .map(|(key, (count, chars))| CategoryStat { key, count, chars })
                .collect();
            v.sort_by(|a, b| b.chars.cmp(&a.chars).then_with(|| b.count.cmp(&a.count)));
            v
        };

        let target_pid = pid.unwrap_or("global");
        let proj = self.get_project(target_pid)?.unwrap_or(Project {
            id: target_pid.into(),
            name: target_pid.into(),
            git_remote: None,
            summary: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
        });
        let sources = load_config().sources_for(target_pid);
        let global: Vec<Memory> = all
            .iter()
            .filter(|m| m.project_id == "global")
            .cloned()
            .collect();
        let mut local: Vec<Memory> = if target_pid == "global" || target_pid == "all" {
            Vec::new()
        } else {
            all.iter()
                .filter(|m| m.project_id == target_pid || sources.iter().any(|s| s == &m.project_id))
                .cloned()
                .collect()
        };
        local.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        let preview = crate::context::render(&proj, global, local, "", 30, limit_chars, false);
        let global_context_chars = preview.global_used_chars;
        let project_context_chars = preview.project_used_chars;
        let context_omitted = preview.omitted_count;

        let mut top_projects = to_sorted(project_map);
        top_projects.truncate(6);

        Ok(MemoryAnalytics {
            active_count,
            deleted_count: deleted_count as usize,
            total_chars,
            db_size_bytes,
            context_limit_chars: limit_chars,
            used_chars: preview.used_chars,
            saved_chars: preview.saved_chars,
            global_context_chars,
            project_context_chars,
            context_omitted,
            by_kind: to_sorted(kind_map),
            by_agent: to_sorted(agent_map),
            top_projects,
        })
    }

    pub fn build_context_preview(
        &self,
        project_id: &str,
        max_chars: usize,
    ) -> Result<ContextPreview> {
        self.context_for_query(project_id, max_chars, "")
    }

    pub fn context_for_query(
        &self,
        project_id: &str,
        max_chars: usize,
        query: &str,
    ) -> Result<ContextPreview> {
        let proj = self.get_project(project_id)?.unwrap_or(Project {
            id: project_id.into(),
            name: project_id.into(),
            git_remote: None,
            summary: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
        });
        let global = self.list_memories(Some("global"), i64::MAX as usize)?;
        let mut local = if project_id == "global" || project_id == "all" {
            Vec::new()
        } else {
            self.list_memories(Some(project_id), i64::MAX as usize)?
        };
        for source in load_config().sources_for(project_id) {
            local.extend(self.list_memories(Some(&source), i64::MAX as usize)?);
        }
        local.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        let opts = crate::context::RenderOptions {
            drifted_ids: self.drifted_memory_ids(project_id).unwrap_or_default(),
            conflict_ids: self.conflicting_memory_ids(project_id).unwrap_or_default(),
            ..Default::default()
        };
        Ok(crate::context::render_with_options(
            &proj, global, local, query, 30, max_chars, &opts,
        ))
    }
}
