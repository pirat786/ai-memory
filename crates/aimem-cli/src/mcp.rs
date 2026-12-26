//! Stdio JSON-RPC 2.0 MCP server exposing unified aimem memory, code graph,
//! checks, cross-agent handoffs, and session read-file dedup over the same
//! core/daemon paths as the CLI.

use aimem_core::{
    db::{data_dir, Database},
    graph,
    project::{detect_project, git_head_rev},
    telemetry,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

fn file_stamp(path: &Path) -> String {
    match fs::metadata(path) {
        Ok(m) => {
            let ns = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            format!("{}:{ns}", m.len())
        }
        Err(_) => "-".into(),
    }
}

fn graph_stamp(id: &str) -> String {
    let hash = format!("{:x}", Sha256::digest(id.as_bytes()));
    file_stamp(&data_dir().join("graphs").join(format!("{hash}.sqlite")))
}

fn state_stamp(cwd: Option<&Path>) -> String {
    let proj = detect_project(cwd);
    let mem = file_stamp(&data_dir().join("memory.db"));
    let wal_path = data_dir().join("memory.db-wal");
    let wal = match fs::metadata(&wal_path) {
        Ok(m) if m.len() == 0 => "-".into(),
        _ => file_stamp(&wal_path),
    };
    let head = git_head_rev(&proj.root_path).unwrap_or_default();
    format!("{mem}|{wal}|{}|{head}", graph_stamp(&proj.id))
}

fn default_session_key(args: &Value) -> String {
    args.get("session")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or_else(|| std::env::var("AIMEM_SESSION_ID").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "mcp-default".into())
}

fn arg_cwd(args: &Value) -> Option<PathBuf> {
    args.get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
}

fn tool_definitions() -> Value {
    json!({
        "tools": [
            {
                "name": "aimem_context",
                "description": "Load compact global + project memory context (supports smart mode and session delta).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" },
                        "smart": { "type": "boolean" },
                        "delta": { "type": "boolean" },
                        "session": { "type": "string" },
                        "token_budget": { "type": "integer" },
                        "cwd": { "type": "string" },
                        "force": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "aimem_task",
                "description": "Get compact task briefing combining relevant code, tests, call edges, memories, bugs, and git changes.",
                "inputSchema": {
                    "type": "object",
                    "required": ["query"],
                    "properties": {
                        "query": { "type": "string" },
                        "budget": { "type": "integer" },
                        "base": { "type": "string" },
                        "cwd": { "type": "string" },
                        "force": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "aimem_search",
                "description": "Search project and global memories (hybrid FTS5 + semantic + typo recovery).",
                "inputSchema": {
                    "type": "object",
                    "required": ["query"],
                    "properties": {
                        "query": { "type": "string" },
                        "project_only": { "type": "boolean" },
                        "kind": { "type": "string" },
                        "limit": { "type": "integer" },
                        "cwd": { "type": "string" },
                        "force": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "aimem_add",
                "description": "Save a durable memory fact (decision, arch, bug, note, or global pref).",
                "inputSchema": {
                    "type": "object",
                    "required": ["content"],
                    "properties": {
                        "content": { "type": "string" },
                        "kind": { "type": "string" },
                        "tags": { "type": "string" },
                        "global": { "type": "boolean" },
                        "supersedes": { "type": "string" },
                        "agent": { "type": "string" },
                        "cwd": { "type": "string" }
                    }
                }
            },
            {
                "name": "aimem_code_brief",
                "description": "Compact dossier for a file or symbol (defs, callers, callees, tests, linked memories).",
                "inputSchema": {
                    "type": "object",
                    "required": ["target"],
                    "properties": {
                        "target": { "type": "string" },
                        "limit": { "type": "integer" },
                        "cwd": { "type": "string" },
                        "session": { "type": "string" },
                        "force": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "aimem_code_architecture",
                "description": "Summarize project architecture: modules, import graph, entry points, REST/IPC links, and config links.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "limit": { "type": "integer" },
                        "cwd": { "type": "string" },
                        "force": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "aimem_code_trace",
                "description": "Trace scope-aware call chains upward and/or downward for a symbol.",
                "inputSchema": {
                    "type": "object",
                    "required": ["symbol"],
                    "properties": {
                        "symbol": { "type": "string" },
                        "direction": { "type": "string" },
                        "depth": { "type": "integer" },
                        "limit": { "type": "integer" },
                        "cwd": { "type": "string" },
                        "force": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "aimem_code_impact",
                "description": "Analyze scope-aware blast radius, affected modules, tests, endpoints, and risk level.",
                "inputSchema": {
                    "type": "object",
                    "required": ["symbol"],
                    "properties": {
                        "symbol": { "type": "string" },
                        "depth": { "type": "integer" },
                        "limit": { "type": "integer" },
                        "cwd": { "type": "string" },
                        "force": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "aimem_code_explain",
                "description": "Explain a file's role, docs, symbols, imports, endpoints, config keys, tests, and memories.",
                "inputSchema": {
                    "type": "object",
                    "required": ["file"],
                    "properties": {
                        "file": { "type": "string" },
                        "cwd": { "type": "string" },
                        "session": { "type": "string" },
                        "force": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "aimem_checks_diagnose",
                "description": "Diagnose test/build failures using error classification and known past causes in memory.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "log": { "type": "string" },
                        "cwd": { "type": "string" }
                    }
                }
            },
            {
                "name": "aimem_release_readiness",
                "description": "Advisory release readiness report (cleanliness, checks, risk, affected modules, bugs).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "base": { "type": "string" },
                        "cwd": { "type": "string" }
                    }
                }
            },
            {
                "name": "aimem_handoff",
                "description": "Save, list, claim, or complete unfinished task handoffs shared across agents.",
                "inputSchema": {
                    "type": "object",
                    "required": ["action"],
                    "properties": {
                        "action": { "type": "string", "enum": ["save", "list", "claim", "done"] },
                        "title": { "type": "string" },
                        "summary": { "type": "string" },
                        "next_steps": { "type": "string" },
                        "files": { "type": "array", "items": { "type": "string" } },
                        "agent": { "type": "string" },
                        "id": { "type": "string" },
                        "include_done": { "type": "boolean" },
                        "cwd": { "type": "string" }
                    }
                }
            },
            {
                "name": "aimem_session_read",
                "description": "Track files already read in the current agent session to avoid redundant rereads.",
                "inputSchema": {
                    "type": "object",
                    "required": ["action"],
                    "properties": {
                        "action": { "type": "string", "enum": ["mark", "list", "reset"] },
                        "files": { "type": "array", "items": { "type": "string" } },
                        "session": { "type": "string" },
                        "cwd": { "type": "string" }
                    }
                }
            }
        ]
    })
}

fn canonical_args(args: &Value) -> String {
    let mut map = serde_json::Map::new();
    if let Some(obj) = args.as_object() {
        let mut keys: Vec<&String> = obj.keys().filter(|k| k.as_str() != "force").collect();
        keys.sort();
        for k in keys {
            map.insert(k.clone(), obj[k].clone());
        }
    }
    serde_json::to_string(&Value::Object(map)).unwrap_or_default()
}

fn is_dedupable_read(name: &str) -> bool {
    matches!(
        name,
        "aimem_context"
            | "aimem_task"
            | "aimem_search"
            | "aimem_code_brief"
            | "aimem_code_architecture"
            | "aimem_code_trace"
            | "aimem_code_impact"
            | "aimem_code_explain"
    )
}

fn call_tool(
    name: &str,
    args: &Value,
    dedup_cache: &mut HashMap<(String, String), (String, String)>,
) -> Result<String, String> {
    let cwd_buf = arg_cwd(args);
    let cwd = cwd_buf.as_deref();
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
    let stamp = state_stamp(cwd);
    let cache_key = (name.to_string(), canonical_args(args));

    if !force && is_dedupable_read(name) {
        if let Some((prev_stamp, _)) = dedup_cache.get(&cache_key) {
            if *prev_stamp == stamp {
                return Ok("[dedup: unchanged since earlier call in this session; pass force=true to re-emit]".into());
            }
        }
    }

    let output = match name {
        "aimem_context" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("").to_string();
            let smart = args.get("smart").and_then(Value::as_bool).unwrap_or(true);
            let delta = args.get("delta").and_then(Value::as_bool).unwrap_or(false);
            let session = args.get("session").and_then(Value::as_str).map(str::to_string);
            let token_budget = args.get("token_budget").and_then(Value::as_u64).map(|v| v as usize);
            let mode = if smart { "smart" } else { "compact" }.to_string();
            let op = crate::daemon::DaemonOp::Context {
                mode: mode.clone(),
                full: false,
                smart,
                delta,
                session: session.clone(),
                reset_session: false,
                query: query.clone(),
                strict: false,
                no_git_hints: false,
                kind: None,
                tag: None,
                code: false,
                repo: None,
                project: None,
                cwd: cwd_buf.clone(),
                limit: Some(0),
                max_chars: Some(0),
                token_budget,
                tokens: false,
                json: false,
            };
            let cap = match crate::daemon::try_call_raw(&op) {
                Some(Ok(s)) => Ok(s),
                _ => crate::render_context(
                    &mode,
                    false,
                    smart,
                    delta,
                    session,
                    false,
                    query,
                    false,
                    false,
                    None,
                    None,
                    false,
                    None,
                    None,
                    cwd_buf.clone(),
                    Some(0),
                    Some(0),
                    token_budget,
                    false,
                    false,
                )
                .map(|c| c.stdout),
            }?;
            cap
        }
        "aimem_task" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .ok_or("Missing required argument: query")?
                .to_string();
            let budget = args.get("budget").and_then(Value::as_u64).unwrap_or(250) as usize;
            let base = args.get("base").and_then(Value::as_str).map(str::to_string);
            let op = crate::daemon::DaemonOp::Task {
                query: query.clone(),
                budget,
                base: base.clone(),
                tokens: false,
                json: false,
                cwd: cwd_buf.clone(),
            };
            match crate::daemon::try_call_raw(&op) {
                Some(Ok(s)) => s,
                _ => crate::assistant::render_task(
                    &query,
                    budget,
                    base.as_deref(),
                    false,
                    false,
                    cwd,
                    false,
                    None,
                )?
                .stdout,
            }
        }
        "aimem_search" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .ok_or("Missing required argument: query")?
                .to_string();
            let project_only = args.get("project_only").and_then(Value::as_bool).unwrap_or(false);
            let kind = args.get("kind").and_then(Value::as_str).map(str::to_string);
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;
            let op = crate::daemon::DaemonOp::Search {
                query: query.clone(),
                mode: None,
                project_only,
                project: None,
                cwd: cwd_buf.clone(),
                kind: kind.clone(),
                tag: None,
                include_inactive: false,
                brief: false,
                full: false,
                limit,
                json: false,
            };
            match crate::daemon::try_call_raw(&op) {
                Some(Ok(s)) => s,
                _ => crate::render_search(
                    query,
                    None,
                    project_only,
                    None,
                    cwd_buf.clone(),
                    kind,
                    None,
                    false,
                    false,
                    false,
                    limit,
                    false,
                )?
                .stdout,
            }
        }
        "aimem_add" => {
            let content = args
                .get("content")
                .and_then(Value::as_str)
                .ok_or("Missing required argument: content")?
                .trim();
            if content.is_empty() {
                return Err("content cannot be empty".into());
            }
            let kind = args.get("kind").and_then(Value::as_str).unwrap_or("note");
            let tags = args.get("tags").and_then(Value::as_str).unwrap_or("");
            let global = args.get("global").and_then(Value::as_bool).unwrap_or(false);
            let supersedes: Vec<String> = args
                .get("supersedes")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(|s| vec![s.trim().to_string()])
                .unwrap_or_default();
            let agent = args.get("agent").and_then(Value::as_str).unwrap_or("mcp");
            let proj = detect_project(cwd);
            let pid = if global { "global" } else { proj.id.as_str() };
            let pname = if global { "Global" } else { proj.name.as_str() };
            let db = Database::open_default().map_err(|e| e.to_string())?;
            db.ensure_project(pid, pname, proj.git_remote.as_deref())
                .map_err(|e| e.to_string())?;
            let ts = std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let gen_id = format!(
                "{:x}",
                Sha256::new()
                    .chain_update(ts.to_le_bytes())
                    .chain_update(std::process::id().to_le_bytes())
                    .chain_update(content.as_bytes())
                    .finalize()
            );
            let entry = aimem_core::inbox::InboxEntry {
                id: gen_id[..32].to_string(),
                project_id: pid.to_string(),
                kind: kind.to_string(),
                content: content.to_string(),
                tags: tags.to_string(),
                source_agent: agent.to_string(),
            };
            let (mem, inserted, _) = db
                .add_entry_with_supersedes(&entry, &supersedes)
                .map_err(|e| e.to_string())?;
            crate::refresh_mirror_if_configured(&db);
            dedup_cache.clear();
            let sid = mem.id.get(..8).unwrap_or(&mem.id);
            format!(
                "{} [{}#{sid}] -> {pid}",
                if inserted { "Saved" } else { "Already exists" },
                mem.kind
            )
        }
        "aimem_code_brief" => {
            let target = args
                .get("target")
                .and_then(Value::as_str)
                .ok_or("Missing required argument: target")?
                .to_string();
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(8) as usize;
            let proj = detect_project(cwd);
            let sess = default_session_key(args);
            let read_note = if let Some(prev) = telemetry::session_read_files(&sess, &proj.id).get(&target) {
                let cur = file_stamp(&proj.root_path.join(&target));
                if *prev == cur && cur != "-" {
                    "[already read in session (unchanged)]\n"
                } else {
                    ""
                }
            } else {
                ""
            };
            let op = crate::daemon::DaemonOp::CodeBrief {
                cwd: cwd_buf.clone(),
                target: target.clone(),
                limit,
                json: false,
            };
            let body = match crate::daemon::try_call_raw(&op) {
                Some(Ok(s)) => s,
                _ => crate::code::render_brief(cwd, &target, limit, false, false)
                    .map_err(|e| e.to_string())?
                    .stdout,
            };
            format!("{read_note}{body}")
        }
        "aimem_code_architecture" => {
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(15) as usize;
            let proj = detect_project(cwd);
            graph::ensure_indexed(&proj.root_path, &proj.id).map_err(|e| e.to_string())?;
            let rep = graph::architecture(&proj.root_path, &proj.id, limit).map_err(|e| e.to_string())?;
            graph::format_architecture(&rep)
        }
        "aimem_code_trace" => {
            let symbol = args
                .get("symbol")
                .and_then(Value::as_str)
                .ok_or("Missing required argument: symbol")?;
            let direction = args.get("direction").and_then(Value::as_str).unwrap_or("both");
            let depth = args.get("depth").and_then(Value::as_u64).unwrap_or(4) as usize;
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
            let proj = detect_project(cwd);
            graph::ensure_indexed(&proj.root_path, &proj.id).map_err(|e| e.to_string())?;
            let rep = graph::trace(&proj.id, symbol, direction, depth, limit).map_err(|e| e.to_string())?;
            graph::format_trace(&rep)
        }
        "aimem_code_impact" => {
            let symbol = args
                .get("symbol")
                .and_then(Value::as_str)
                .ok_or("Missing required argument: symbol")?;
            let depth = args.get("depth").and_then(Value::as_u64).unwrap_or(3) as usize;
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
            let proj = detect_project(cwd);
            graph::ensure_indexed(&proj.root_path, &proj.id).map_err(|e| e.to_string())?;
            let rep = graph::impact_analysis(&proj.id, symbol, depth, limit).map_err(|e| e.to_string())?;
            graph::format_impact(&rep)
        }
        "aimem_code_explain" => {
            let file = args
                .get("file")
                .and_then(Value::as_str)
                .ok_or("Missing required argument: file")?;
            let proj = detect_project(cwd);
            let sess = default_session_key(args);
            let cur_stamp = file_stamp(&proj.root_path.join(file));
            let already = telemetry::session_read_files(&sess, &proj.id)
                .get(file)
                .is_some_and(|prev| *prev == cur_stamp && cur_stamp != "-");
            graph::ensure_indexed(&proj.root_path, &proj.id).map_err(|e| e.to_string())?;
            let db = Database::open_read_only_default().ok();
            let rep = graph::explain_file(&proj.root_path, &proj.id, file, db.as_ref())
                .map_err(|e| e.to_string())?;
            if cur_stamp != "-" {
                let _ = telemetry::record_file_read(&sess, &proj.id, &rep.file, &cur_stamp);
            }
            let prefix = if already {
                "[already read in session (unchanged)]\n"
            } else {
                ""
            };
            format!("{prefix}{}", graph::format_explain(&rep))
        }
        "aimem_checks_diagnose" => {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let mut cmd = std::process::Command::new(exe);
            aimem_core::project::no_window(&mut cmd);
            if let Some(d) = cwd {
                cmd.current_dir(d);
            }
            cmd.args(["checks", "diagnose", "--json"]);
            if let Some(lp) = args.get("log").and_then(Value::as_str) {
                cmd.args(["--log", lp]);
            }
            let out = cmd.output().map_err(|e| e.to_string())?;
            if out.status.success() {
                String::from_utf8_lossy(&out.stdout).into_owned()
            } else {
                return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
            }
        }
        "aimem_release_readiness" => {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let mut cmd = std::process::Command::new(exe);
            aimem_core::project::no_window(&mut cmd);
            if let Some(d) = cwd {
                cmd.current_dir(d);
            }
            cmd.args(["release", "readiness", "--advisory"]);
            if let Some(b) = args.get("base").and_then(Value::as_str) {
                cmd.args(["--base", b]);
            }
            let out = cmd.output().map_err(|e| e.to_string())?;
            if out.status.success() {
                String::from_utf8_lossy(&out.stdout).into_owned()
            } else {
                return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
            }
        }
        "aimem_handoff" => {
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .ok_or("Missing required argument: action")?;
            let proj = detect_project(cwd);
            match action {
                "save" => {
                    let title = args
                        .get("title")
                        .and_then(Value::as_str)
                        .ok_or("Missing title for handoff save")?;
                    let summary = args.get("summary").and_then(Value::as_str).unwrap_or("");
                    let next_steps = args.get("next_steps").and_then(Value::as_str).unwrap_or("");
                    let agent = args.get("agent").and_then(Value::as_str).unwrap_or("mcp");
                    let files: Vec<String> = args
                        .get("files")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let h = telemetry::save_handoff(&proj.id, title, summary, next_steps, &files, agent)
                        .map_err(|e| e.to_string())?;
                    dedup_cache.clear();
                    serde_json::to_string(&h).unwrap_or_default()
                }
                "list" => {
                    let include_done = args.get("include_done").and_then(Value::as_bool).unwrap_or(false);
                    let list = telemetry::list_handoffs(&proj.id, include_done)
                        .map_err(|e| e.to_string())?;
                    serde_json::to_string(&list).unwrap_or_default()
                }
                "claim" => {
                    let id = args.get("id").and_then(Value::as_str).ok_or("Missing id")?;
                    let agent = args.get("agent").and_then(Value::as_str).unwrap_or("mcp");
                    let ok = telemetry::claim_handoff(id, agent).map_err(|e| e.to_string())?;
                    dedup_cache.clear();
                    json!({ "ok": ok, "id": id, "claimed_by": agent }).to_string()
                }
                "done" => {
                    let id = args.get("id").and_then(Value::as_str).ok_or("Missing id")?;
                    let ok = telemetry::complete_handoff(id).map_err(|e| e.to_string())?;
                    dedup_cache.clear();
                    json!({ "ok": ok, "id": id }).to_string()
                }
                _ => return Err(format!("Unknown handoff action: {action}")),
            }
        }
        "aimem_session_read" => {
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .ok_or("Missing required argument: action")?;
            let proj = detect_project(cwd);
            let sess = default_session_key(args);
            match action {
                "mark" => {
                    let files: Vec<String> = args
                        .get("files")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    for f in &files {
                        let st = file_stamp(&proj.root_path.join(f));
                        let _ = telemetry::record_file_read(&sess, &proj.id, f, &st);
                    }
                    json!({ "marked": files.len(), "session": sess }).to_string()
                }
                "list" => {
                    let map = telemetry::session_read_files(&sess, &proj.id);
                    json!({ "session": sess, "files": map }).to_string()
                }
                "reset" => {
                    let n = telemetry::reset_session_reads(&sess, Some(&proj.id))
                        .map_err(|e| e.to_string())?;
                    json!({ "reset": n, "session": sess }).to_string()
                }
                _ => return Err(format!("Unknown session_read action: {action}")),
            }
        }
        _ => return Err(format!("Unknown tool: {name}")),
    };

    if is_dedupable_read(name) {
        dedup_cache.insert(cache_key, (stamp, output.clone()));
    }
    Ok(output)
}

fn write_msg(out: &mut impl Write, value: &Value) -> io::Result<()> {
    let line = serde_json::to_string(value).unwrap_or_default();
    writeln!(out, "{line}")?;
    out.flush()
}

pub fn serve() -> Result<(), String> {
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut dedup_cache: HashMap<(String, String), (String, String)> = HashMap::new();

    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(e) => return Err(e.to_string()),
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let _ = write_msg(
                    &mut stdout,
                    &json!({"jsonrpc": "2.0", "id": Value::Null, "error": {"code": -32700, "message": format!("Parse error: {e}")}}),
                );
                continue;
            }
        };
        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        // Notifications have no id and receive no response.
        if id.is_none() || id == Some(Value::Null) && method.starts_with("notifications/") {
            continue;
        }
        let resp_id = id.unwrap_or(Value::Null);
        let response = match method {
            "initialize" => {
                let proto = req
                    .get("params")
                    .and_then(|p| p.get("protocolVersion"))
                    .and_then(Value::as_str)
                    .unwrap_or("2024-11-05");
                json!({
                    "jsonrpc": "2.0",
                    "id": resp_id,
                    "result": {
                        "protocolVersion": proto,
                        "capabilities": { "tools": {} },
                        "serverInfo": {
                            "name": "aimem",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }
                })
            }
            "ping" => json!({"jsonrpc": "2.0", "id": resp_id, "result": {}}),
            "tools/list" => json!({"jsonrpc": "2.0", "id": resp_id, "result": tool_definitions()}),
            "tools/call" => {
                let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                match call_tool(name, &args, &mut dedup_cache) {
                    Ok(text) => json!({
                        "jsonrpc": "2.0",
                        "id": resp_id,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        }
                    }),
                    Err(err) => json!({
                        "jsonrpc": "2.0",
                        "id": resp_id,
                        "result": {
                            "content": [{ "type": "text", "text": err }],
                            "isError": true
                        }
                    }),
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": resp_id,
                "error": { "code": -32601, "message": format!("Method not found: {method}") }
            }),
        };
        if let Err(e) = write_msg(&mut stdout, &response) {
            return Err(e.to_string());
        }
    }
    Ok(())
}
