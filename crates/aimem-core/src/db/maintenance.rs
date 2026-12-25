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
    pub candidates: Vec<(String, String)>,
    pub links: HashMap<String, String>,
}

impl Database {
    pub fn health(&self) -> Result<Health> {
        let projects = self.list_projects_with_counts()?;
        let memories = self.list_all_active_memories()?;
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
