//! Project-scoped handoffs. Only hashes, never snapshots of source text, enter telemetry.
use super::{escape_like_prefix, handoff_row, insert_handoff, open_db, telemetry_db_path, Handoff};
use crate::{
    graph,
    project::{git_head_rev, DetectedProject},
};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Default, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct HandoffNotes {
    pub symbols: Vec<String>,
    pub facts: Vec<String>,
    pub decisions: Vec<String>,
    pub attempts: Vec<String>,
    pub tests: Vec<String>,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Evidence {
    revision: Option<String>,
    notes: HandoffNotes,
    anchors: Vec<Anchor>,
}

#[derive(Serialize, Deserialize)]
struct Anchor {
    path: String,
    symbol: Option<String>,
    line: usize,
    hashes: Vec<u64>,
}

#[derive(Serialize)]
pub struct HandoffReport {
    pub ok: bool,
    #[serde(flatten)]
    pub task: Handoff,
    pub notes: HandoffNotes,
    pub revision: Option<String>,
    pub current_revision: Option<String>,
    pub changes: Vec<Change>,
    pub conflicts: Vec<Conflict>,
    pub verified_targets: usize,
}

#[derive(Serialize)]
pub struct Change {
    target: String,
    status: String,
    old_start: usize,
    removed_lines: usize,
    new_start: usize,
    added_lines: usize,
    preview: Vec<String>,
}

#[derive(Serialize, Debug)]
pub struct Conflict {
    id: String,
    owner: String,
    path: String,
    symbols: Vec<String>,
}

type Result<T> = std::result::Result<T, String>;

fn connect(path: &Path) -> rusqlite::Result<Connection> {
    let conn = open_db(path)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS handoff_evidence (
        id TEXT PRIMARY KEY REFERENCES handoffs(id) ON DELETE CASCADE,
        context TEXT NOT NULL
    )",
    )?;
    Ok(conn)
}

fn snapshot(root: &Path, file: &str, symbol: Option<&str>) -> Result<(Anchor, Vec<String>)> {
    let (path, source) = graph::read_guarded_source(root, file).map_err(|e| e.to_string())?;
    let (line, end, label) = if let Some(name) = symbol {
        let symbols = graph::source_symbols(&path, &source);
        let mut found = symbols.iter().filter(|s| s.name == name || s.label == name);
        let item = found
            .next()
            .ok_or_else(|| format!("Symbol not found: {path}#{name}"))?;
        if found.next().is_some() {
            return Err(format!(
                "Ambiguous symbol: {path}#{name}. Use a qualified name."
            ));
        }
        (
            item.line as usize,
            item.end_line as usize,
            Some(item.label.clone()),
        )
    } else {
        (1, usize::MAX, None)
    };
    let start = line.saturating_sub(1);
    let lines: Vec<_> = source
        .lines()
        .skip(start)
        .take(end.saturating_sub(start))
        .map(str::to_owned)
        .collect();
    if lines.len() > 50_000 {
        return Err(format!("Too many lines in {path}, select a symbol instead"));
    }
    let hashes = lines
        .iter()
        .map(|s| {
            let digest = Sha256::digest(s.as_bytes());
            u64::from_le_bytes(digest[..8].try_into().unwrap())
        })
        .collect();
    Ok((
        Anchor {
            path,
            symbol: label,
            line,
            hashes,
        },
        lines,
    ))
}

impl Anchor {
    fn target(&self) -> String {
        match &self.symbol {
            Some(s) => format!("{}#{s}", self.path),
            None => self.path.clone(),
        }
    }

    fn compare(&self, root: &Path) -> Option<Change> {
        let Ok((new, lines)) = snapshot(root, &self.path, self.symbol.as_deref()) else {
            return Some(Change {
                target: self.target(),
                status: "unavailable".into(),
                old_start: self.line,
                new_start: 0,
                removed_lines: 0,
                added_lines: 0,
                preview: vec![],
            });
        };
        if self.hashes == new.hashes && self.path == new.path {
            return None;
        }
        let prefix = self
            .hashes
            .iter()
            .zip(&new.hashes)
            .take_while(|(a, b)| a == b)
            .count();
        let suffix = self.hashes[prefix..]
            .iter()
            .rev()
            .zip(new.hashes[prefix..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let end = new.hashes.len() - suffix;
        Some(Change {
            target: self.target(),
            status: "changed".into(),
            old_start: self.line + prefix,
            removed_lines: self.hashes.len() - prefix - suffix,
            new_start: new.line + prefix,
            added_lines: end - prefix,
            preview: lines[prefix..end]
                .iter()
                .take(6)
                .map(|s| s.chars().take(160).collect())
                .collect(),
        })
    }
}

fn lookup(conn: &Connection, project: &str, prefix: &str) -> Result<Handoff> {
    let prefix = prefix.trim();
    if prefix.is_empty() {
        return Err("Missing handoff id".into());
    }
    let mut stmt = conn.prepare(
        "SELECT id,project_id,title,summary,next_steps,files_json,status,from_agent,claimed_by,created_at,updated_at
         FROM handoffs WHERE project_id=?1 AND id LIKE ?2 ESCAPE '\\' LIMIT 2"
    ).map_err(|e| e.to_string())?;
    let mut rows = stmt
        .query_map(params![project, escape_like_prefix(prefix)], handoff_row)
        .map_err(|e| e.to_string())?;
    let h = rows
        .next()
        .ok_or_else(|| format!("Handoff not found in this project: {prefix}"))?
        .map_err(|e| e.to_string())?;
    if rows.next().is_some() {
        return Err(format!("Ambiguous handoff prefix: {prefix}"));
    }
    Ok(h)
}

fn evidence(conn: &Connection, id: &str) -> Result<Evidence> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT context FROM handoff_evidence WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    match raw {
        None => Ok(Evidence::default()),
        Some(s) => serde_json::from_str(&s).map_err(|e| e.to_string()),
    }
}

fn conflicts(conn: &Connection, h: &Handoff, notes: &HandoffNotes) -> Result<Vec<Conflict>> {
    let mut stmt = conn
        .prepare(
            "SELECT h.id,h.claimed_by,h.files_json,json_extract(e.context,'$.notes.symbols')
         FROM handoffs h LEFT JOIN handoff_evidence e ON e.id=h.id
         WHERE h.project_id=?1 AND h.status='claimed' AND h.id!=?2 ORDER BY h.id",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![h.project_id, h.id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut found = Vec::new();
    for row in rows {
        let (id, owner, raw, other) = row.map_err(|e| e.to_string())?;
        let files: Vec<String> = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let names: Vec<String> =
            serde_json::from_str(other.as_deref().unwrap_or("[]")).map_err(|e| e.to_string())?;
        for file in h.files.iter().filter(|f| files.contains(f)) {
            let prefix = format!("{file}#");
            let symbols = notes
                .symbols
                .iter()
                .filter(|n| n.starts_with(&prefix) && names.contains(n))
                .cloned()
                .collect();
            found.push(Conflict {
                id: id.clone(),
                owner: owner.clone(),
                path: file.to_owned(),
                symbols,
            });
        }
    }
    Ok(found)
}

fn report(
    root: &Path,
    task: Handoff,
    evidence: Evidence,
    conflicts: Vec<Conflict>,
) -> HandoffReport {
    let mut changes = Vec::new();
    let mut verified_targets = 0;
    for anchor in &evidence.anchors {
        if let Some(change) = anchor.compare(root) {
            changes.push(change);
        } else {
            verified_targets += 1;
        }
    }
    for file in &task.files {
        if !evidence.anchors.iter().any(|a| a.path == *file) {
            changes.push(Change {
                target: file.clone(),
                status: "no_baseline".into(),
                old_start: 0,
                removed_lines: 0,
                new_start: 0,
                added_lines: 0,
                preview: vec![],
            });
        }
    }
    HandoffReport {
        ok: true,
        task,
        notes: evidence.notes,
        revision: evidence.revision,
        current_revision: git_head_rev(root),
        changes,
        conflicts,
        verified_targets,
    }
}

#[allow(clippy::too_many_arguments)]
fn save_verified_handoff_at(
    db_path: &Path,
    project: &DetectedProject,
    title: &str,
    summary: &str,
    next: &str,
    files: &[String],
    agent: &str,
    mut notes: HandoffNotes,
) -> Result<HandoffReport> {
    if title.trim().is_empty() || agent.trim().is_empty() {
        return Err("Missing handoff title or agent".into());
    }
    if files.len() + notes.symbols.len() > 30 {
        return Err("At most 30 handoff targets".into());
    }
    let mut anchors = Vec::new();
    let mut paths = Vec::new();
    let mut seen_targets = std::collections::HashSet::new();
    let mut count = 0;
    let symbols = std::mem::take(&mut notes.symbols);
    for (raw, is_symbol) in files
        .iter()
        .map(|s| (s, false))
        .chain(symbols.iter().map(|s| (s, true)))
    {
        let (file, name) = if is_symbol {
            let (f, n) = raw.rsplit_once('#').ok_or("Expected path#symbol")?;
            (f, Some(n))
        } else {
            (raw.as_str(), None)
        };
        let (anchor, _) = snapshot(&project.root_path, file, name)?;
        if !seen_targets.insert((anchor.path.clone(), anchor.symbol.clone())) {
            continue;
        }
        count += anchor.hashes.len();
        if count > 100_000 {
            return Err("Too many lines, select fewer handoff targets".into());
        }
        if !paths.contains(&anchor.path) {
            paths.push(anchor.path.clone());
        }
        if is_symbol {
            notes.symbols.push(anchor.target());
        }
        anchors.push(anchor);
    }
    let context = Evidence {
        notes,
        revision: git_head_rev(&project.root_path),
        anchors,
    };
    let json = serde_json::to_string(&context).map_err(|e| e.to_string())?;
    let mut conn = connect(db_path).map_err(|e| e.to_string())?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let task = insert_handoff(&tx, &project.id, title, summary, next, &paths, agent.trim())
        .map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO handoff_evidence VALUES(?1,?2)",
        params![task.id, json],
    )
    .map_err(|e| e.to_string())?;
    let overlap = conflicts(&tx, &task, &context.notes)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(report(&project.root_path, task, context, overlap))
}

pub fn save_verified_handoff(
    project: &DetectedProject,
    title: &str,
    summary: &str,
    next: &str,
    files: &[String],
    agent: &str,
    notes: HandoffNotes,
) -> Result<HandoffReport> {
    save_verified_handoff_at(
        &telemetry_db_path(),
        project,
        title,
        summary,
        next,
        files,
        agent,
        notes,
    )
}

pub fn inspect_handoff(project: &DetectedProject, prefix: &str) -> Result<HandoffReport> {
    let conn = connect(&telemetry_db_path()).map_err(|e| e.to_string())?;
    let h = lookup(&conn, &project.id, prefix)?;
    let evidence = evidence(&conn, &h.id)?;
    let overlap = conflicts(&conn, &h, &evidence.notes)?;
    Ok(report(&project.root_path, h, evidence, overlap))
}

pub(super) fn transition(
    path: &Path,
    project: &str,
    prefix: &str,
    agent: &str,
    done: bool,
) -> Result<(Handoff, Evidence, Vec<Conflict>)> {
    let agent = agent.trim();
    if agent.is_empty() {
        return Err("Missing agent identity".into());
    }
    let mut conn = connect(path).map_err(|e| e.to_string())?;
    // Reserve the writer before resolving the prefix, so no concurrent save can make it ambiguous.
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let mut h = lookup(&tx, project, prefix)?;
    let now = Utc::now().to_rfc3339();
    let updated = if done {
        tx.execute(
            "UPDATE handoffs SET status='done',updated_at=?1
            WHERE project_id=?2 AND id=?3 AND status='claimed' AND claimed_by=?4",
            params![now, project, h.id, agent],
        )
    } else {
        tx.execute(
            "UPDATE handoffs SET status='claimed',updated_at=?1,claimed_by=?4
            WHERE project_id=?2 AND id=?3 AND status='open'",
            params![now, project, h.id, agent],
        )
    }
    .map_err(|e| e.to_string())?;
    if updated != 1 {
        return Err(if done {
            "Only the current owner can complete a claimed handoff"
        } else {
            "Only an open handoff can be claimed"
        }
        .into());
    }
    h.status = if done { "done" } else { "claimed" }.into();
    h.claimed_by = agent.to_string();
    h.updated_at = now;
    let context = evidence(&tx, &h.id)?;
    let overlap = conflicts(&tx, &h, &context.notes)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok((h, context, overlap))
}

pub fn claim_handoff(
    project: &DetectedProject,
    prefix: &str,
    agent: &str,
) -> Result<HandoffReport> {
    let (h, context, overlap) =
        transition(&telemetry_db_path(), &project.id, prefix, agent, false)?;
    Ok(report(&project.root_path, h, context, overlap))
}

pub fn complete_handoff(project: &DetectedProject, prefix: &str, agent: &str) -> Result<Handoff> {
    transition(&telemetry_db_path(), &project.id, prefix, agent, true).map(|(h, _, _)| h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telemetry::{list_handoffs_at, save_handoff_at};
    use std::{
        fs,
        sync::{Arc, Barrier},
    };

    #[test]
    fn claim_requires_one_matching_open_task_in_project_and_done_requires_owner() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let db = dir.join("telemetry.db");
        for (project, id) in [("alpha", "abc1"), ("alpha", "abc2"), ("beta", "abc3")] {
            let h = save_handoff_at(&db, project, "fixture", "", "", &[], "creator").unwrap();
            let conn = connect(&db).unwrap();
            conn.execute("UPDATE handoffs SET id=?1 WHERE id=?2", params![id, h.id])
                .unwrap();
        }
        for bad in ["abc", "", "%", "_", "abc3"] {
            assert!(transition(&db, "alpha", bad, "first", false).is_err());
        }
        assert!(transition(&db, "alpha", "abc1", "first", true).is_err());
        let wait = Arc::new(Barrier::new(2));
        let workers: Vec<_> = ["one", "two"]
            .into_iter()
            .map(|name| {
                let wait = wait.clone();
                let db = db.clone();
                std::thread::spawn(move || {
                    wait.wait();
                    transition(&db, "alpha", "abc1", name, false).is_ok()
                })
            })
            .collect();
        assert_eq!(
            workers
                .into_iter()
                .map(|w| w.join().unwrap())
                .filter(|ok| *ok)
                .count(),
            1
        );
        let tasks = list_handoffs_at(&db, "alpha", true).unwrap();
        let claimed = tasks.iter().find(|h| h.id == "abc1").unwrap();
        assert_eq!(claimed.status, "claimed");
        assert_eq!(
            tasks.iter().find(|h| h.id == "abc2").unwrap().status,
            "open"
        );
        assert_eq!(
            list_handoffs_at(&db, "beta", true).unwrap()[0].status,
            "open"
        );
        assert!(transition(&db, "alpha", "abc1", "stranger", true).is_err());
        transition(&db, "alpha", "abc1", &claimed.claimed_by, true).unwrap();
        assert!(transition(&db, "alpha", "abc1", "other", false).is_err());
        assert!(transition(&db, "alpha", "abc1", &claimed.claimed_by, true).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn handoff_symbol_tracks_body_despite_line_moves_and_handles_removal() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("calculator.py");
        fs::write(&file, "def rate(x):\n    return x * 2\n").unwrap();
        let (a, _) = snapshot(&dir, "calculator.py", Some("rate")).unwrap();
        assert!(!serde_json::to_string(&a).unwrap().contains("return"));
        fs::write(&file, "# moved\ndef rate(x):\n    return x * 2\n").unwrap();
        assert!(a.compare(&dir).is_none());
        fs::write(&file, "# moved\ndef rate(x):\n    return x * 3\n").unwrap();
        let change = a.compare(&dir).unwrap();
        assert_eq!(
            (
                change.old_start,
                change.new_start,
                change.added_lines,
                change.removed_lines
            ),
            (2, 3, 1, 1)
        );
        assert_eq!(change.preview, ["    return x * 3"]);
        fs::write(&file, "def renamed(): pass\n").unwrap();
        assert_eq!(a.compare(&dir).unwrap().status, "unavailable");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_verified_handoff_deduplicates_repeated_targets() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let repo = dir.join("repo");
        fs::create_dir_all(&repo).unwrap();
        fs::write(repo.join("mod.py"), "def alpha():\n    return 1\n").unwrap();
        let project = DetectedProject {
            id: format!("test-dedup-{}", uuid::Uuid::new_v4()),
            name: "repo".into(),
            git_remote: None,
            root_path: repo,
        };
        let report = save_verified_handoff_at(
            &dir.join("telemetry.db"),
            &project,
            "dedup",
            "",
            "",
            &["mod.py".into(), "mod.py".into()],
            "agent-a",
            HandoffNotes {
                symbols: vec!["mod.py#alpha".into(), "mod.py#alpha".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(report.verified_targets, 2);
        assert_eq!(report.task.files, vec!["mod.py"]);
        assert_eq!(report.notes.symbols, vec!["mod.py#alpha"]);
        let _ = fs::remove_dir_all(dir);
    }
}
