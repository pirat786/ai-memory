use aimem_core::db::{Database, DbError, Memory, Result};
use aimem_core::inbox::InboxEntry;
use aimem_core::project::detect_project;
use aimem_core::text::{short_id, truncate_chars};
use clap::Args;
use std::io::Read;
use std::path::PathBuf;

#[derive(Args)]
pub struct AddArgs {
    /// Memory content (omit when using --stdin or --content-file)
    pub(crate) content: Option<String>,
    /// Read memory content from stdin (avoids shell quoting issues)
    #[arg(long)]
    stdin: bool,
    /// Read memory content from a UTF-8 file
    #[arg(long)]
    content_file: Option<PathBuf>,
    #[arg(long, default_value = "note")]
    kind: String,
    #[arg(long, default_value = "")]
    tags: String,
    #[arg(long, default_value = "user")]
    agent: String,
    #[arg(long)]
    global: bool,
    #[arg(long)]
    pub(crate) project: Option<String>,
    /// Detect project from this directory instead of current working directory
    #[arg(long)]
    cwd: Option<PathBuf>,
    /// Mark existing memory ID(s) as superseded_by:<new_id>
    #[arg(long = "supersedes")]
    supersedes: Vec<String>,
    /// Pin this memory in context
    #[arg(long)]
    pin: bool,
    /// Importance level (1..5)
    #[arg(long)]
    importance: Option<u8>,
    /// Expiration date (YYYY-MM-DD)
    #[arg(long)]
    expires: Option<String>,
    /// Path or subsystem scope (e.g. scope:crates/aimem-core/src/sync)
    #[arg(long)]
    scope: Option<String>,
    /// Queue the memory immediately instead of opening SQLite
    #[arg(long)]
    queue: bool,
    /// Override the inbox directory (or set AIMEM_INBOX_DIR)
    #[arg(long)]
    inbox: Option<PathBuf>,
}

fn resolve_content(args: &AddArgs) -> Result<String> {
    if let Some(ref path) = args.content_file {
        let text = std::fs::read_to_string(path)?;
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() {
            return Err(DbError::InvalidInput("Content file is empty.".into()));
        }
        return Ok(trimmed);
    }
    if args.stdin {
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf)?;
        let trimmed = buf.trim().to_string();
        if trimmed.is_empty() {
            return Err(DbError::InvalidInput("Stdin content is empty.".into()));
        }
        return Ok(trimmed);
    }
    args.content
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            DbError::InvalidInput(
                "Provide memory content as an argument, --stdin, or --content-file.".into(),
            )
        })
}

fn assemble_tags(args: &AddArgs) -> Result<String> {
    let mut parts: Vec<String> = args
        .tags
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let has_tag = |list: &[String], needle: &str| {
        list.iter().any(|p| p.split_whitespace().any(|t| t == needle))
    };

    if args.pin && !has_tag(&parts, "pinned") {
        parts.push("pinned".to_string());
    }
    if let Some(imp) = args.importance {
        let clamped = imp.clamp(1, 5);
        parts.push(format!("importance:{clamped}"));
    }
    if let Some(ref exp) = args.expires {
        let trimmed = exp.trim();
        if !is_valid_ymd(trimmed) {
            return Err(DbError::InvalidInput(
                "Invalid --expires date (expected YYYY-MM-DD).".into(),
            ));
        }
        parts.push(format!("expires:{trimmed}"));
    }
    if let Some(ref scope) = args.scope {
        let s = scope.trim().trim_start_matches("scope:");
        if !s.is_empty() {
            parts.push(format!("scope:{s}"));
        }
    }
    Ok(parts.join(", "))
}

fn is_valid_ymd(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let ok_digits = b
        .iter()
        .enumerate()
        .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    if !ok_digits {
        return false;
    }
    let month: u32 = s[5..7].parse().unwrap_or(0);
    let day: u32 = s[8..10].parse().unwrap_or(0);
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

pub fn run(args: AddArgs) -> Result<()> {
    let content = resolve_content(&args)?;
    let tags = assemble_tags(&args)?;
    let detected = detect_project(args.cwd.as_deref());
    let (id, name, remote) = if args.global {
        ("global".into(), "Global Preferences".into(), None)
    } else if let Some(ref project) = args.project {
        (project.clone(), project.clone(), None)
    } else {
        (detected.id, detected.name, detected.git_remote)
    };
    let entry = InboxEntry::new(id, args.kind.clone(), content, tags, args.agent.clone());
    if args.queue {
        if !args.supersedes.is_empty() {
            return Err(DbError::InvalidInput(
                "--supersedes cannot be used with --queue.".into(),
            ));
        }
        return enqueue(
            entry,
            inbox_directory(args.inbox)?.ok_or_else(|| {
                DbError::InvalidInput(
                    "No inbox is configured. Set it in AI Memory or pass --inbox.".into(),
                )
            })?,
        );
    }

    match save_memory_direct(&entry, &name, remote.as_deref(), &args.supersedes) {
        Ok((db, memory, created, superseded)) => {
            let verb = if created { "Saved" } else { "Already saved" };
            let short = short_id(&memory.id);
            println!(
                "{verb} [{}#{}] -> {} ({})",
                memory.kind, short, memory.project_id, memory.content
            );
            if !superseded.is_empty() {
                let list: Vec<&str> = superseded.iter().map(|s| short_id(s)).collect();
                println!("Superseded: {}", list.join(", "));
            }
            if created {
                if let Ok(conflicts) = db.detect_write_contradictions(&memory) {
                    for (other, score, reason) in conflicts {
                        let oid = short_id(&other.id);
                        let snip = truncate_chars(&other.content, 100);
                        println!(
                            "Conflict warning: may contradict [{}#{}] ({:.0}%, {reason}): \"{snip}\" — pass --supersedes {oid} if replacing",
                            other.kind,
                            oid,
                            score * 100.0
                        );
                    }
                }
                if let Ok(similar) = db.find_similar_memories(
                    &memory.project_id,
                    &memory.content,
                    Some(&memory.id),
                    0.45,
                    2,
                ) {
                    for (sim_mem, score) in similar {
                        let sid = short_id(&sim_mem.id);
                        let snip = truncate_chars(&sim_mem.content, 100);
                        println!(
                            "Hint: similar active memory [{}#{}] ({:.0}% overlap): \"{}\" — consider 'aimem edit {sid}' or 'aimem merge {short} {sid}'",
                            sim_mem.kind,
                            sid,
                            score * 100.0,
                            snip
                        );
                    }
                }
            }
            Ok(())
        }
        Err(err) if err.is_access_failure() && entry.project_id == "global" => {
            Err(DbError::InvalidInput(
                "SQLite is inaccessible in this sandbox and --global cannot use the project inbox. Whitelist the AI Memory data dir (e.g. Codex writable_roots) or retry without --global.".into(),
            ))
        }
        Err(err) if err.is_access_failure() => {
            if let Some(directory) = crate::resolve_inbox_dir(args.inbox)? {
                enqueue(entry, directory)
            } else {
                Err(DbError::InvalidInput(
                    "SQLite is inaccessible and no inbox directory is configured (set AIMEM_INBOX_DIR or pass --inbox).".into(),
                ))
            }
        }
        Err(err) => Err(err),
    }
}

pub(crate) struct AddParams {
    pub content: String,
    pub kind: String,
    pub tags: String,
    pub agent: String,
    pub global: bool,
    pub project: Option<String>,
    pub cwd: Option<PathBuf>,
    pub supersedes: Vec<String>,
    pub pin: bool,
    pub importance: Option<u8>,
    pub expires: Option<String>,
    pub scope: Option<String>,
}

fn format_saved_output(
    db: &Database,
    memory: &Memory,
    created: bool,
    superseded: &[String],
) -> String {
    let verb = if created { "Saved" } else { "Already saved" };
    let short = short_id(&memory.id);
    let mut lines = vec![format!(
        "{verb} [{}#{}] -> {} ({})",
        memory.kind, short, memory.project_id, memory.content
    )];
    if !superseded.is_empty() {
        let list: Vec<&str> = superseded.iter().map(|s| short_id(s)).collect();
        lines.push(format!("Superseded: {}", list.join(", ")));
    }
    if created {
        if let Ok(conflicts) = db.detect_write_contradictions(memory) {
            for (other, score, reason) in conflicts {
                let oid = short_id(&other.id);
                let snip = truncate_chars(&other.content, 100);
                lines.push(format!(
                    "Conflict warning: may contradict [{}#{}] ({:.0}%, {reason}): \"{snip}\" — pass --supersedes {oid} if replacing",
                    other.kind,
                    oid,
                    score * 100.0
                ));
            }
        }
        if let Ok(similar) = db.find_similar_memories(
            &memory.project_id,
            &memory.content,
            Some(&memory.id),
            0.45,
            2,
        ) {
            for (sim_mem, score) in similar {
                let sid = short_id(&sim_mem.id);
                let snip = truncate_chars(&sim_mem.content, 100);
                lines.push(format!(
                    "Hint: similar active memory [{}#{}] ({:.0}% overlap): \"{}\" — consider 'aimem edit {sid}' or 'aimem merge {short} {sid}'",
                    sim_mem.kind,
                    sid,
                    score * 100.0,
                    snip
                ));
            }
        }
    }
    lines.join("\n")
}

pub(crate) fn save_memory_from_params(params: AddParams) -> Result<String> {
    let content = params.content.trim().to_string();
    if content.is_empty() {
        return Err(DbError::InvalidInput("Memory content is empty.".into()));
    }
    let tmp = AddArgs {
        content: Some(content.clone()),
        stdin: false,
        content_file: None,
        kind: params.kind.clone(),
        tags: params.tags,
        agent: params.agent.clone(),
        global: params.global,
        project: params.project.clone(),
        cwd: params.cwd.clone(),
        supersedes: params.supersedes.clone(),
        pin: params.pin,
        importance: params.importance,
        expires: params.expires,
        scope: params.scope,
        queue: false,
        inbox: None,
    };
    let tags = assemble_tags(&tmp)?;
    let detected = detect_project(params.cwd.as_deref());
    let (id, name, remote) = if params.global {
        ("global".into(), "Global Preferences".into(), None)
    } else if let Some(ref project) = params.project {
        (project.clone(), project.clone(), None)
    } else {
        (detected.id, detected.name, detected.git_remote)
    };
    let entry = InboxEntry::new(id, params.kind, content, tags, params.agent);
    let (db, memory, created, superseded) =
        save_memory_direct(&entry, &name, remote.as_deref(), &params.supersedes)?;
    Ok(format_saved_output(&db, &memory, created, &superseded))
}

pub(crate) fn save_memory_direct(
    entry: &InboxEntry,
    name: &str,
    remote: Option<&str>,
    supersedes: &[String],
) -> Result<(Database, Memory, bool, Vec<String>)> {
    let db = Database::open_default()?;
    if entry.project_id != "global" {
        db.ensure_project(&entry.project_id, name, remote)?;
    }
    let (mem, created, sup) = if supersedes.is_empty() {
        let (mem, created) = db.add_entry_dedup(entry)?;
        (mem, created, Vec::new())
    } else {
        db.add_entry_with_supersedes(entry, supersedes)?
    };
    crate::refresh_mirror_if_configured(&db);
    Ok((db, mem, created, sup))
}

fn inbox_directory(explicit: Option<PathBuf>) -> Result<Option<PathBuf>> {
    crate::resolve_inbox_dir(explicit)
}

fn enqueue(entry: InboxEntry, directory: PathBuf) -> Result<()> {
    entry.enqueue(&directory)?;
    println!(
        "Queued [{}] {} -> {}",
        entry.kind, entry.id, entry.project_id
    );
    Ok(())
}
