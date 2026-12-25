use super::*;

impl Database {
    pub fn export_snapshot(&self, device_name: &str) -> Result<SyncSnapshot> {
        let tx = self.conn.unchecked_transaction()?;
        let mut projects = self.list_projects()?;
        projects.sort_by(|a, b| a.id.cmp(&b.id));
        let mut stmt = tx.prepare(
            "SELECT id, project_id, kind, content, tags, source_agent, created_at, updated_at, deleted_at
             FROM memories ORDER BY id",
        )?;
        let memories = stmt
            .query_map([], row_to_memory)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        drop(stmt);
        tx.commit()?;
        Ok(SyncSnapshot {
            version: 1,
            exported_at: Utc::now().to_rfc3339(),
            device_name: device_name.to_string(),
            projects,
            memories,
        })
    }

    pub fn merge_snapshot(&mut self, snap: &SyncSnapshot) -> Result<MergeStats> {
        let tx = self.conn.transaction()?;
        let mut stats = MergeStats::default();

        let existing_projects: HashMap<String, String> = {
            let mut stmt = tx.prepare("SELECT id, updated_at FROM projects")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            rows.collect::<std::result::Result<HashMap<_, _>, _>>()?
        };

        {
            let mut ins_proj = tx.prepare_cached(
                "INSERT INTO projects (id, name, git_remote, summary, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut upd_proj = tx.prepare_cached(
                "UPDATE projects SET name = ?1, git_remote = COALESCE(?2, git_remote), summary = ?3, updated_at = ?4
                 WHERE id = ?5",
            )?;

            for p in &snap.projects {
                match existing_projects.get(&p.id) {
                    None => {
                        ins_proj.execute(params![
                            p.id,
                            p.name,
                            p.git_remote,
                            p.summary,
                            p.created_at,
                            p.updated_at
                        ])?;
                        stats.projects_merged += 1;
                    }
                    Some(ts) if p.updated_at > *ts => {
                        upd_proj.execute(params![
                            p.name,
                            p.git_remote,
                            p.summary,
                            p.updated_at,
                            p.id
                        ])?;
                        stats.projects_merged += 1;
                    }
                    _ => {}
                }
            }
        }

        let existing_memories: HashMap<String, String> = {
            let mut stmt = tx.prepare("SELECT id, updated_at FROM memories")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            rows.collect::<std::result::Result<HashMap<_, _>, _>>()?
        };

        {
            let mut ins_mem = tx.prepare_cached(
                "INSERT INTO memories (id, project_id, kind, content, tags, source_agent, created_at, updated_at, deleted_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            let mut upd_mem = tx.prepare_cached(
                "UPDATE memories
                 SET project_id = ?1, kind = ?2, content = ?3, tags = ?4, source_agent = ?5, updated_at = ?6, deleted_at = ?7
                 WHERE id = ?8",
            )?;

            for m in &snap.memories {
                match existing_memories.get(&m.id) {
                    None => {
                        ins_mem.execute(params![
                            m.id,
                            m.project_id,
                            m.kind,
                            m.content,
                            m.tags,
                            m.source_agent,
                            m.created_at,
                            m.updated_at,
                            m.deleted_at
                        ])?;
                        stats.memories_added += 1;
                    }
                    Some(ts) if m.updated_at > *ts => {
                        upd_mem.execute(params![
                            m.project_id,
                            m.kind,
                            m.content,
                            m.tags,
                            m.source_agent,
                            m.updated_at,
                            m.deleted_at,
                            m.id
                        ])?;
                        stats.memories_updated += 1;
                    }
                    _ => {}
                }
            }
        }

        tx.commit()?;
        Ok(stats)
    }
}
