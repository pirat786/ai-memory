use super::*;
use std::fs;

#[derive(Serialize, Default)]
pub struct Health {
    pub active: usize,
    pub untagged: usize,
    pub long: usize,
    pub inactive: usize,
    pub empty: usize,
    pub missing_summary: usize,
    pub duplicate_groups: usize,
    pub stale_bugs: usize,
    pub stale_code_links: usize,
    pub over_budget_projects: Vec<(String, usize)>,
    pub candidates: Vec<(String, String)>,
    pub links: HashMap<String, String>,
}

#[derive(Serialize, Default)]
pub struct ConsolidationItem {
    pub id: String,
    pub kind: String,
    pub chars: usize,
    pub snippet: String,
    pub tags: String,
}

#[derive(Serialize, Default)]
pub struct NearCluster {
    pub similarity: f64,
    pub items: Vec<ConsolidationItem>,
}

#[derive(Serialize, Default)]
pub struct ConsolidationPacket {
    pub project_id: String,
    pub active_count: usize,
    pub active_chars: usize,
    pub budget_chars: usize,
    pub missing_summary: bool,
    pub duplicate_groups: Vec<DuplicateGroup>,
    pub near_clusters: Vec<NearCluster>,
    pub oversized: Vec<ConsolidationItem>,
    pub stale_bugs: Vec<ConsolidationItem>,
    pub inactive_items: Vec<ConsolidationItem>,
    pub stale_code_links: Vec<MemoryLink>,
}

impl Database {
    pub fn health(&self) -> Result<Health> {
        let projects = self.list_projects_with_counts()?;
        let memories = self.list_all_active_memories()?;
        let budget = load_config().context_max_chars;
        let mut proj_chars: HashMap<String, usize> = HashMap::new();
        let mut stale_bugs = 0usize;
        for m in &memories {
            *proj_chars.entry(m.project_id.clone()).or_insert(0) += m.content.chars().count();
            if m.kind == "bug"
                && !crate::context::inactive(m)
                && !crate::context::tags(m).any(|t| t == "pinned")
                && chrono::DateTime::parse_from_rfc3339(&m.updated_at)
                    .map(|dt| (Utc::now() - dt.with_timezone(&Utc)).num_days() > 30)
                    .unwrap_or(false)
            {
                stale_bugs += 1;
            }
        }
        let mut over_budget: Vec<(String, usize)> = proj_chars
            .into_iter()
            .filter(|(_, chars)| budget > 0 && *chars > budget)
            .collect();
        over_budget.sort_by(|a, b| b.1.cmp(&a.1));

        let mut report = Health {
            active: memories.len(),
            untagged: memories.iter().filter(|m| m.tags.trim().is_empty()).count(),
            long: memories
                .iter()
                .filter(|m| m.content.chars().count() > 700)
                .count(),
            inactive: memories
                .iter()
                .filter(|m| crate::context::inactive(m))
                .count(),
            empty: projects.iter().filter(|(_, n)| *n == 0).count(),
            missing_summary: projects
                .iter()
                .filter(|(p, _)| p.summary.trim().is_empty())
                .count(),
            duplicate_groups: self.find_duplicates(None)?.len(),
            stale_bugs,
            stale_code_links: self.stale_links(None)?.len(),
            over_budget_projects: over_budget,
            links: load_config().context_links,
            ..Default::default()
        };
        for (p, n) in &projects {
            if *n == 0 || !p.id.starts_with("local/") || report.links.contains_key(&p.id) {
                continue;
            }
            for (other, _) in &projects {
                if other.git_remote.is_some()
                    && other.id != p.id
                    && other.name.eq_ignore_ascii_case(&p.name)
                {
                    report.candidates.push((p.id.clone(), other.id.clone()));
                }
            }
        }
        Ok(report)
    }

    pub fn consolidation_packet(
        &self,
        project_id: &str,
        max_chars: usize,
    ) -> Result<ConsolidationPacket> {
        let proj = self.get_project(project_id)?;
        let missing_summary = proj
            .as_ref()
            .is_none_or(|p| p.summary.trim().is_empty());
        let all = self.list_memories(Some(project_id), i64::MAX as usize)?;
        let active_items: Vec<&Memory> = all
            .iter()
            .filter(|m| !crate::context::inactive(m))
            .collect();
        let active_chars: usize = active_items
            .iter()
            .map(|m| m.content.chars().count())
            .sum();

        let to_item = |m: &Memory| ConsolidationItem {
            id: m.id.get(..8).unwrap_or(&m.id).to_string(),
            kind: m.kind.clone(),
            chars: m.content.chars().count(),
            snippet: m.content.chars().take(160).collect(),
            tags: m.tags.clone(),
        };

        let oversized: Vec<ConsolidationItem> = active_items
            .iter()
            .filter(|m| m.content.chars().count() > 700)
            .map(|m| to_item(m))
            .collect();

        let stale_bugs: Vec<ConsolidationItem> = active_items
            .iter()
            .filter(|m| {
                m.kind == "bug"
                    && !crate::context::tags(m).any(|t| t == "pinned")
                    && chrono::DateTime::parse_from_rfc3339(&m.updated_at)
                        .map(|dt| (Utc::now() - dt.with_timezone(&Utc)).num_days() > 30)
                        .unwrap_or(false)
            })
            .map(|m| to_item(m))
            .collect();

        let inactive_items: Vec<ConsolidationItem> = all
            .iter()
            .filter(|m| crate::context::inactive(m))
            .map(to_item)
            .collect();

        let duplicate_groups = self.find_duplicates(Some(project_id))?;
        let mut dup_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        for g in &duplicate_groups {
            for m in &g.memories {
                dup_ids.insert(m.id.clone());
            }
        }

        let tokenized: Vec<(&Memory, std::collections::HashSet<String>)> = active_items
            .iter()
            .filter(|m| !dup_ids.contains(&m.id))
            .map(|m| (*m, crate::db::search::content_tokens(&m.content)))
            .filter(|(_, t)| t.len() >= 4)
            .collect();
        let mut near_clusters = Vec::new();
        let mut used = std::collections::HashSet::new();
        for i in 0..tokenized.len() {
            if used.contains(&i) {
                continue;
            }
            let mut cluster = vec![to_item(tokenized[i].0)];
            let mut max_sim = 0.0f64;
            for j in (i + 1)..tokenized.len() {
                if used.contains(&j) {
                    continue;
                }
                let sim = crate::db::search::jaccard_similarity(&tokenized[i].1, &tokenized[j].1);
                if (0.40..0.72).contains(&sim) {
                    used.insert(j);
                    max_sim = max_sim.max(sim);
                    cluster.push(to_item(tokenized[j].0));
                }
            }
            if cluster.len() > 1 {
                used.insert(i);
                near_clusters.push(NearCluster {
                    similarity: (max_sim * 100.0).round() / 100.0,
                    items: cluster,
                });
            }
        }

        Ok(ConsolidationPacket {
            project_id: project_id.to_string(),
            active_count: active_items.len(),
            active_chars,
            budget_chars: if max_chars == 0 { 12_000 } else { max_chars },
            missing_summary,
            duplicate_groups,
            near_clusters,
            oversized,
            stale_bugs,
            inactive_items,
            stale_code_links: self.stale_links(Some(project_id))?,
        })
    }

    pub fn backup(&self, kind: &str) -> Result<PathBuf> {
        let (stamp, keep) = match kind {
            "daily" => (Utc::now().format("%Y-%m-%d").to_string(), 7),
            "weekly" => (Utc::now().format("%G-W%V").to_string(), 4),
            "bulk" | "migration" | "manual" => {
                (Utc::now().format("%Y%m%dT%H%M%S%f").to_string(), 7)
            }
            _ => return Err(DbError::InvalidInput("Unknown backup type".into())),
        };
        let path = Path::new(self.conn.path().unwrap_or(""));
        if path.as_os_str().is_empty() {
            return Err(DbError::InvalidInput("No database file".into()));
        }
        let dir = path.with_file_name("backups");
        fs::create_dir_all(&dir)?;
        let prefix = format!("{}-{kind}-", path.file_name().unwrap().to_string_lossy());
        let target = dir.join(format!("{prefix}{stamp}.db"));
        if target.is_file() {
            return Ok(target);
        }
        let tmp = dir.join(format!("{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| -> Result<()> {
            self.conn.backup(rusqlite::DatabaseName::Main, &tmp, None)?;
            let copy = Connection::open_with_flags(&tmp, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let check: String = copy.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
            if check != "ok" {
                return Err(DbError::InvalidInput(check));
            }
            drop(copy);
            fs::rename(&tmp, &target)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result?;
        if kind != "manual" {
            let mut files: Vec<_> = fs::read_dir(dir)?
                .flatten()
                .filter(|entry| {
                    let name = entry.file_name();
                    let Some(s) = name
                        .to_str()
                        .and_then(|n| n.strip_prefix(&prefix))
                        .and_then(|n| n.strip_suffix(".db"))
                    else {
                        return false;
                    };
                    s.len() == stamp.len()
                        && s.bytes().zip(stamp.bytes()).all(|(a, b)| {
                            if b.is_ascii_digit() {
                                a.is_ascii_digit()
                            } else {
                                a == b
                            }
                        })
                })
                .map(|e| e.path())
                .collect();
            files.sort();
            for old in files.iter().rev().skip(keep) {
                fs::remove_file(old)?;
            }
        }
        Ok(target)
    }
}
