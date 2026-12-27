use super::{local_dir, tokens, Memory};
use crate::daemon::TaskRequest;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, fs, path::Path};

type Result<T> = std::result::Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn hash(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}
fn workspace(root: &Path) -> String {
    hash(
        &root
            .canonicalize()
            .unwrap_or_else(|_| root.into())
            .to_string_lossy(),
    )
}
pub(crate) fn ranking_stamp(pid: &str) -> String {
    let dir = local_dir(pid);
    format!(
        "{}:{}",
        crate::daemon::file_stamp(&dir.join("rank.version")),
        crate::daemon::file_stamp(&dir.join("feedback.jsonl"))
    )
}
fn open(pid: &str) -> Result<Connection> {
    let dir = local_dir(pid);
    fs::create_dir_all(&dir).map_err(err)?;
    let c = Connection::open(dir.join("utility.sqlite")).map_err(err)?;
    c.busy_timeout(std::time::Duration::from_secs(2))
        .map_err(err)?;
    c.execute_batch("CREATE TABLE IF NOT EXISTS briefings(
        id INTEGER PRIMARY KEY, workspace TEXT NOT NULL, session TEXT, experiment TEXT,
        baseline TEXT, omitted TEXT, tokens INTEGER NOT NULL, created INTEGER DEFAULT(unixepoch()),
        checked TEXT, state TEXT, suites TEXT, passed INTEGER,
        UNIQUE(experiment, omitted));
        CREATE INDEX IF NOT EXISTS last_brief ON briefings(workspace,session,id);
        CREATE TABLE IF NOT EXISTS shown(
          briefing INTEGER NOT NULL, memory TEXT NOT NULL, revision TEXT NOT NULL, cost INTEGER NOT NULL,
          PRIMARY KEY(briefing,memory));
        CREATE TABLE IF NOT EXISTS comparisons(
          experiment TEXT PRIMARY KEY, memory TEXT NOT NULL, revision TEXT NOT NULL,
          outcome INTEGER NOT NULL, delta_tokens INTEGER NOT NULL, control INTEGER, treatment INTEGER);
        CREATE INDEX IF NOT EXISTS memory_pairs ON comparisons(memory,revision);").map_err(err)?;
    Ok(c)
}

pub(super) struct Candidate {
    id: String,
    revision: String,
    marker: String,
}
impl Candidate {
    pub fn new(m: &Memory) -> Self {
        Self {
            id: m.id.clone(),
            revision: hash(&format!("{}\0{}\0{}", m.kind, m.content, m.tags)),
            marker: format!("[{}#{}] ", m.kind, super::short_id(&m.id)),
        }
    }
}

fn adjustment(wins: i64, losses: i64) -> i64 {
    let diff = wins - losses;
    if diff.abs() < 2 {
        0
    } else {
        diff.clamp(-3, 3)
    }
}

fn load_comparison_scores(pid: &str, memories: &[Memory]) -> HashMap<String, i64> {
    let mut scores = HashMap::new();
    if !local_dir(pid).join("utility.sqlite").is_file() {
        return scores;
    }
    let Ok(conn) = open(pid) else {
        return scores;
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT coalesce(sum(outcome=1),0), coalesce(sum(outcome=-1),0)
         FROM comparisons WHERE memory=?1 AND revision=?2",
    ) else {
        return scores;
    };
    for memory in memories {
        let key = Candidate::new(memory);
        if let Ok((wins, losses)) =
            stmt.query_row(params![key.id, key.revision], |row| Ok((row.get(0)?, row.get(1)?)))
        {
            scores.insert(memory.id.clone(), adjustment(wins, losses));
        }
    }
    scores
}

pub(super) fn rank(pid: &str, memories: &mut [Memory]) {
    if memories.len() < 2 || aimem_core::telemetry::is_disabled() {
        return;
    }
    let votes = super::load_feedback_totals(pid);
    let scores = load_comparison_scores(pid, memories);
    // A small bounded shift preserves retrieval relevance. No facts are deleted.
    let mut order = HashMap::new();
    for (i, memory) in memories.iter().enumerate() {
        let (yes, no) = votes.get(&memory.id).copied().unwrap_or_default();
        let delta = scores.get(&memory.id).copied().unwrap_or(0)
            + adjustment(yes as i64, no as i64).clamp(-1, 1);
        order.insert(memory.id.clone(), i as i64 * 2 - delta * 3);
    }
    memories.sort_by_key(|memory| order[&memory.id]);
}

fn strip_empty_sections(output: &str, headings: &[&str]) -> String {
    let lines: Vec<&str> = output.split_inclusive('\n').collect();
    let mut keep = vec![true; lines.len()];
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if let Some(h) = trimmed.strip_prefix("## ") {
            if headings.contains(&h) {
                let mut has_content = false;
                for next in &lines[i + 1..] {
                    let nt = next.trim_end_matches(&['\r', '\n'][..]);
                    if nt.starts_with("## ") {
                        break;
                    }
                    if !nt.trim().is_empty() {
                        has_content = true;
                        break;
                    }
                }
                if !has_content {
                    keep[i] = false;
                }
            }
        }
    }
    lines
        .into_iter()
        .zip(keep)
        .filter_map(|(l, k)| k.then_some(l))
        .collect()
}

fn apply_trial_omission(
    prefix: &str,
    exposed: &[(&Candidate, usize)],
    sections: &mut [(&str, Vec<String>)],
    output: String,
) -> Result<(String, String)> {
    let matching: Vec<_> = exposed
        .iter()
        .filter(|(cand, _)| cand.id.starts_with(prefix))
        .collect();
    if prefix.trim().is_empty() || matching.len() != 1 {
        return Err("Expected one visible memory matching --omit-memory".into());
    }
    let target = matching[0].0;
    for (heading, rows) in sections.iter_mut() {
        if matches!(*heading, "Memory" | "Bugs") {
            rows.retain(|row| !row.starts_with(&target.marker));
        }
    }
    // Remove exactly one rendered row, without refilling its budget with unrelated facts.
    let filtered: String = output
        .split_inclusive('\n')
        .filter(|row| !row.starts_with(&target.marker))
        .collect();
    Ok((target.id.clone(), strip_empty_sections(&filtered, &["Memory", "Bugs"])))
}

struct BriefingRecord<'a> {
    pid: &'a str,
    root: &'a Path,
    session: Option<&'a str>,
    trial: Option<&'a str>,
    baseline: Option<&'a str>,
    omitted: &'a str,
    output: &'a str,
    exposed: &'a [(&'a Candidate, usize)],
}

fn persist_briefing(record: BriefingRecord<'_>) -> Result<()> {
    let mut conn = open(record.pid)?;
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(err)?;
    let experiment = record.trial.map(hash);
    if experiment.is_some() {
        let conflict: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM briefings WHERE experiment=?1
                 AND (baseline<>?2 OR session=?3 OR omitted=?4 OR (omitted<>'' AND ?4<>'')))",
                params![experiment, record.baseline, record.session, record.omitted],
                |row| row.get(0),
            )
            .map_err(err)?;
        if conflict {
            return Err("Unmatched baseline, duplicate arm or reused trial session".into());
        }
    }
    tx.execute(
        "INSERT INTO briefings(workspace,session,experiment,baseline,omitted,tokens) VALUES(?,?,?,?,?,?)",
        params![
            workspace(record.root),
            record.session,
            experiment,
            record.baseline,
            record.omitted,
            tokens::count(record.output)
        ],
    )
    .map_err(err)?;
    let briefing_id = tx.last_insert_rowid();
    for (cand, cost) in record.exposed {
        if cand.id != record.omitted {
            tx.execute(
                "INSERT OR IGNORE INTO shown VALUES(?,?,?,?)",
                params![briefing_id, cand.id, cand.revision, cost],
            )
            .map_err(err)?;
        }
    }
    if briefing_id % 100 == 0 {
        tx.execute_batch(
            "DELETE FROM shown WHERE briefing IN (SELECT id FROM briefings WHERE experiment IS NULL AND created<unixepoch()-7776000);
             DELETE FROM briefings WHERE experiment IS NULL AND created<unixepoch()-7776000;",
        )
        .map_err(err)?;
    }
    tx.commit().map_err(err)
}

pub(super) fn prepare(
    req: &TaskRequest,
    pid: &str,
    root: &Path,
    candidates: &[Candidate],
    sections: &mut [(&str, Vec<String>)],
    original: String,
) -> Result<String> {
    let trial = req.trial.as_deref();
    if !req.track || aimem_core::telemetry::is_disabled() {
        if trial.is_some() {
            return Err("Trials require local telemetry".into());
        }
        return Ok(original);
    }
    if req.code_only {
        return Ok(original);
    }
    let session = req
        .session
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(hash);
    let mut exposed = Vec::new();
    for row in original.lines() {
        if let Some(cand) = candidates.iter().find(|cand| row.starts_with(&cand.marker)) {
            exposed.push((cand, tokens::count(row)));
        }
    }
    if session.is_none() && trial.is_none() && exposed.is_empty() {
        return Ok(original);
    }
    let mut output = original;
    let mut omitted = String::new();
    let mut baseline = None;
    if let Some(name) = trial {
        if name.trim().is_empty() || session.is_none() || exposed.is_empty() {
            return Err("Trial requires a nonempty ID, a session and a visible memory".into());
        }
        let model = std::env::var("AIMEM_TRIAL_MODEL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .ok_or("Set AIMEM_TRIAL_MODEL to the solver and settings used for both arms")?;
        let initial = crate::checks::fingerprint(root)?.0;
        baseline = Some(hash(
            &serde_json::to_string(&(&req.query, req.budget, initial, model, &output))
                .map_err(err)?,
        ));
        if let Some(prefix) = &req.omit_memory {
            let (oid, updated) = apply_trial_omission(prefix, &exposed, sections, output)?;
            omitted = oid;
            output = updated;
        }
    }
    let saved = persist_briefing(BriefingRecord {
        pid,
        root,
        session: session.as_deref(),
        trial,
        baseline: baseline.as_deref(),
        omitted: &omitted,
        output: &output,
        exposed: &exposed,
    });
    if let Err(e) = saved {
        if trial.is_some() {
            return Err(e);
        }
        eprintln!("Memory utility unavailable: {e}");
    }
    Ok(output)
}

pub(crate) fn record_check_evidence(
    pid: &str,
    root: &Path,
    session: Option<&str>,
    date: &str,
    state: &str,
    stable: bool,
    results: &[(String, bool)],
) {
    if !stable || results.is_empty() || aimem_core::telemetry::is_disabled() {
        return;
    }
    let session_id = session
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            std::env::var("AIMEM_SESSION_ID")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        });
    let Some(s) = session_id else {
        return;
    };
    if let Err(e) = finish(pid, root, &s, date, state, results) {
        eprintln!("Memory evidence: {e}");
    }
}

fn finish(
    pid: &str,
    root: &Path,
    session: &str,
    date: &str,
    state: &str,
    results: &[(String, bool)],
) -> Result<()> {
    let mut c = open(pid)?;
    let tx = c
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(err)?;
    let mut suites: Vec<_> = results.iter().map(|(s, _)| s).collect();
    suites.sort();
    let found: Option<(i64, Option<String>)> = tx
        .query_row(
            "SELECT id,experiment FROM briefings
        WHERE workspace=?1 AND session=?2 AND created>=unixepoch()-86400 ORDER BY id DESC LIMIT 1",
            params![workspace(root), hash(session)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(err)?;
    let Some((id, experiment)) = found else {
        return Ok(());
    };
    let updated = tx.execute("UPDATE briefings SET checked=?,state=?,suites=?,passed=? WHERE id=? AND checked IS NULL",
        params![date,state,serde_json::to_string(&suites).map_err(err)?,results.iter().all(|(_,v)|*v),id]).map_err(err)?;
    if updated == 0 {
        return Ok(());
    }
    let n = tx
        .execute(
            "INSERT OR IGNORE INTO comparisons
        SELECT a.experiment,s.memory,s.revision,a.passed-b.passed,a.tokens-b.tokens,b.id,a.id
        FROM briefings a JOIN briefings b ON a.experiment=b.experiment AND a.baseline=b.baseline
        JOIN shown s ON s.briefing=a.id AND s.memory=b.omitted
        WHERE a.experiment=? AND a.omitted='' AND b.omitted<>'' AND a.suites=b.suites
        AND a.checked IS NOT NULL AND b.checked IS NOT NULL",
            params![experiment],
        )
        .map_err(err)?;
    tx.commit().map_err(err)?;
    if n > 0 {
        fs::write(local_dir(pid).join("rank.version"), date).map_err(err)?;
    }
    Ok(())
}

pub(crate) fn report_value(pid: &str) -> Result<serde_json::Value> {
    if !local_dir(pid).join("utility.sqlite").is_file() {
        return Ok(serde_json::json!({ "memories": [] }));
    }
    let conn = open(pid)?;
    let mut stmt = conn
        .prepare(
            "WITH usage AS (
               SELECT memory, revision, count(*) presentations, sum(cost) tokens,
                      count(passed) checked, coalesce(sum(passed), 0) passed
               FROM shown JOIN briefings ON briefing = id
               GROUP BY memory, revision
             ),
             pairs AS (
               SELECT memory, revision, sum(outcome = 1) wins, sum(outcome = -1) losses,
                      sum(outcome = 0) ties, sum(delta_tokens) extra
               FROM comparisons
               GROUP BY memory, revision
             )
             SELECT memory, revision, presentations, tokens, checked, passed,
                    coalesce(wins, 0), coalesce(losses, 0), coalesce(ties, 0), coalesce(extra, 0)
             FROM usage LEFT JOIN pairs USING(memory, revision)
             ORDER BY presentations DESC",
        )
        .map_err(err)?;
    let rows = stmt
        .query_map([], |row| {
            let wins: i64 = row.get(6)?;
            let losses: i64 = row.get(7)?;
            Ok(serde_json::json!({
                "id": row.get::<_, String>(0)?,
                "revision": row.get::<_, String>(1)?,
                "briefings": row.get::<_, i64>(2)?,
                "memory_tokens": row.get::<_, i64>(3)?,
                "checked": row.get::<_, i64>(4)?,
                "passed": row.get::<_, i64>(5)?,
                "wins": wins,
                "losses": losses,
                "ties": row.get::<_, i64>(8)?,
                "extra_tokens": row.get::<_, i64>(9)?,
                "paired_adjustment": adjustment(wins, losses),
            }))
        })
        .map_err(err)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(err)?;
    Ok(serde_json::json!({ "memories": rows }))
}

pub(super) fn report(pid: &str) -> Result<()> {
    println!("{}", report_value(pid)?);
    Ok(())
}
