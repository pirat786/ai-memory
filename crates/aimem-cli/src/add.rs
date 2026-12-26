use aimem_core::db::{Database, DbError, Memory, Result};
use aimem_core::inbox::{InboxEntry, InboxSettings};
use aimem_core::project::detect_project;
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

    match save(&entry, &name, remote.as_deref(), &args.supersedes) {
        Ok((db, memory, created, superseded)) => {
            let _ = db.sync_memory_links(&memory);
            crate::refresh_mirror_if_configured(&db);
            let verb = if created { "Saved" } else { "Already saved" };
            let short = memory.id.get(..8).unwrap_or(&memory.id);
            println!(
                "{verb} [{}#{}] -> {} ({})",
                memory.kind, short, memory.project_id, memory.content
            );
            if !superseded.is_empty() {
                let list: Vec<&str> = superseded
                    .iter()
                    .map(|s| s.get(..8).unwrap_or(s.as_str()))
                    .collect();
                println!("Superseded: {}", list.join(", "));
            }
            if created {
                if let Ok(similar) =
                    db.find_similar_memories(&memory.project_id, &memory.content, Some(&memory.id), 0.45, 2)
                {
                    for (sim_mem, score) in similar {
                        let sid = sim_mem.id.get(..8).unwrap_or(&sim_mem.id);
                        let snip: String = sim_mem.content.chars().take(100).collect();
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
            if let Some(directory) = inbox_directory(args.inbox)? {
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

fn save(
    entry: &InboxEntry,
    name: &str,
    remote: Option<&str>,
    supersedes: &[String],
) -> Result<(Database, Memory, bool, Vec<String>)> {
    let db = Database::open_default()?;
    if entry.project_id != "global" {
        db.ensure_project(&entry.project_id, name, remote)?;
    }
    if supersedes.is_empty() {
        let (mem, created) = db.add_entry_dedup(entry)?;
        Ok((db, mem, created, Vec::new()))
    } else {
        let (mem, created, sup) = db.add_entry_with_supersedes(entry, supersedes)?;
        Ok((db, mem, created, sup))
    }
}

fn inbox_directory(explicit: Option<PathBuf>) -> Result<Option<PathBuf>> {
    let override_dir = explicit.or_else(|| {
        std::env::var_os("AIMEM_INBOX_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    });
    match override_dir {
        Some(path) => Ok(Some(path)),
        None => match InboxSettings::load() {
            Ok(settings) => Ok(settings.directory),
            Err(DbError::Io(err)) if err.kind() == std::io::ErrorKind::PermissionDenied => Ok(None),
            Err(err) => Err(err),
        },
    }
}

fn enqueue(entry: InboxEntry, directory: PathBuf) -> Result<()> {
    entry.enqueue(&directory)?;
    println!(
        "Queued [{}] {} -> {}",
        entry.kind, entry.id, entry.project_id
    );
    Ok(())
}
