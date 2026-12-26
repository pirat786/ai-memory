//! Stdio JSON-RPC 2.0 MCP server exposing unified aimem memory, code graph,
//! checks, cross-agent handoffs, and session read-file dedup over the same
//! core/daemon paths as the CLI.

use crate::daemon::{
    file_stamp, memory_stamp, CodeBriefRequest, ContextRequest, DaemonOp, SearchRequest,
    TaskRequest,
};
use aimem_core::{
    graph,
    project::{detect_project, git_head_rev},
    telemetry,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
};

fn state_stamp(cwd: Option<&Path>) -> String {
    let proj = detect_project(cwd);
    let head = git_head_rev(&proj.root_path).unwrap_or_default();
    let gs = file_stamp(&graph::graph_db_path(&proj.id));
    let ranking = crate::assistant::ranking_stamp(&proj.id);
    format!("{}|{gs}|{head}|{ranking}", memory_stamp())
}

fn default_session_key(args: &Value) -> String {
    let explicit = args.get("session").and_then(Value::as_str).map(str::to_string);
    static SESSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let fallback = SESSION.get_or_init(|| {
        format!("mcp-{}-{}", std::process::id(), chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default())
    });
    crate::resolve_session_key(explicit, fallback)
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
                        "session": { "type": "string" },
                        "trial": { "type": "string" },
                        "omit_memory": { "type": "string" },
                        "code_only": { "type": "boolean" },
                        "full": { "type": "boolean" },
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
                        "force": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "aimem_code_outline",
                "description": "List symbol outlines with start..end line ranges (or longest symbols across the repo when files is omitted).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "files": { "type": "array", "items": { "type": "string" } },
                        "min_lines": { "type": "integer" },
                        "limit": { "type": "integer" },
                        "max_chars": { "type": "integer" },
                        "cwd": { "type": "string" },
                        "force": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "aimem_code_search",
                "description": "Run up to 20 literal or regex search queries across the repository in a single file-read pass.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "queries": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "required": ["pattern"],
                                "properties": {
                                    "pattern": { "type": "string" },
                                    "regex": { "type": "boolean" },
                                    "ignore_case": { "type": "boolean" },
                                    "path": { "type": "string" },
                                    "ext": { "type": "string" },
                                    "glob": { "type": "string" },
                                    "exclude": { "type": "string" },
                                    "mode": { "type": "string", "enum": ["content", "files", "count"] },
                                    "context": { "type": "integer" },
                                    "max_results": { "type": "integer" }
                                }
                            }
                        },
                        "pattern": { "type": "string" },
                        "regex": { "type": "boolean" },
                        "ignore_case": { "type": "boolean" },
                        "path": { "type": "string" },
                        "ext": { "type": "string" },
                        "glob": { "type": "string" },
                        "exclude": { "type": "string" },
                        "mode": { "type": "string", "enum": ["content", "files", "count"] },
                        "max_chars": { "type": "integer" },
                        "cwd": { "type": "string" },
                        "force": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "aimem_code_slice",
                "description": "Read budgeted line slices from multiple project files (\"path:start-end,s2-e2\") with per-worktree session dedup. Repeat after [continue] to fetch missing lines.",
                "inputSchema": {
                    "type": "object",
                    "required": ["specs"],
                    "properties": {
                        "specs": { "type": "array", "items": { "type": "string" } },
                        "max_chars": { "type": "integer" },
                        "session": { "type": "string" },
                        "cwd": { "type": "string" },
                        "force": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "aimem_code_pack",
                "description": "Compile a budget-optimal Multi-LOD Edit Capsule (target body, referenced data contracts, call-site excerpts, folded callee/sibling skeletons, and linked memories).",
                "inputSchema": {
                    "type": "object",
                    "required": ["target"],
                    "properties": {
                        "target": { "type": "string" },
                        "budget": { "type": "integer" },
                        "session": { "type": "string" },
                        "cwd": { "type": "string" },
                        "force": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "aimem_code_check_diff",
                "description": "Zero-LSP diff pre-flight check: broken references, arity mismatches on modified free functions, and unpropagated AST clone edits.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "base": { "type": "string" },
                        "limit": { "type": "integer" },
                        "cwd": { "type": "string" }
                    }
                }
            },
            {
                "name": "aimem_code_duplicates",
                "description": "Find exact, AST Type-2 clones, near Type-3 clones, and helper-drift duplicates across the codebase.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "tier": { "type": "string", "enum": ["all", "exact", "ast", "near", "drift"] },
                        "threshold": { "type": "number" },
                        "limit": { "type": "integer" },
                        "cwd": { "type": "string" },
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
                "name": "aimem_checks_regressions",
                "description": "Inspect, register, or remove local regression watches bound to test, file, symbol, and environment.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "test": { "type": "string" },
                        "file": { "type": "string" },
                        "symbol": { "type": "string" },
                        "test_file": { "type": "string" },
                        "suite": { "type": "string" },
                        "bug": { "type": "string" },
                        "cause": { "type": "string" },
                        "fix": { "type": "string" },
                        "remove": { "type": "string" },
                        "cwd": { "type": "string" }
                    }
                }
            },
            {
                "name": "aimem_memory_utility",
                "description": "Report empirical memory usage, check outcomes, and paired A/B utility rankings for the current project.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "cwd": { "type": "string" }
                    }
                }
            },
            {
                "name": "aimem_handoff",
                "description": "Save, list, inspect, claim, or complete unfinished task handoffs shared across agents.",
                "inputSchema": {
                    "type": "object",
                    "required": ["action"],
                    "properties": {
                        "action": { "type": "string", "enum": ["save", "list", "inspect", "claim", "done"] },
                        "title": { "type": "string" },
                        "summary": { "type": "string" },
                        "next_steps": { "type": "string" },
                        "symbols": { "type": "array", "items": { "type": "string" }, "description": "path#symbol targets" },
                        "facts": { "type": "array", "items": { "type": "string" } },
                        "decisions": { "type": "array", "items": { "type": "string" } },
                        "attempts": { "type": "array", "items": { "type": "string" } },
                        "tests": { "type": "array", "items": { "type": "string" } },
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
            | "aimem_code_outline"
            | "aimem_code_search"
            | "aimem_code_pack"
            | "aimem_code_duplicates"
    )
}

fn parse_code_search_queries(args: &Value) -> Result<Vec<graph::CodeSearchQuery>, String> {
    let default_mode = crate::code::parse_search_mode(
        args.get("mode").and_then(Value::as_str).unwrap_or("content"),
    )
    .map_err(|e| e.to_string())?;
    let parse_one = |item: &Value, mode_fallback: graph::SearchMode| -> Result<graph::CodeSearchQuery, String> {
        let pattern = item
            .get("pattern")
            .and_then(Value::as_str)
            .ok_or("Each query requires a pattern")?
            .to_string();
        let mode = match item.get("mode").and_then(Value::as_str) {
            Some(m) => crate::code::parse_search_mode(m).map_err(|e| e.to_string())?,
            None => mode_fallback,
        };
        Ok(graph::CodeSearchQuery {
            pattern,
            regex: item.get("regex").and_then(Value::as_bool).unwrap_or(false),
            ignore_case: item
                .get("ignore_case")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            path: item.get("path").and_then(Value::as_str).map(str::to_string),
            ext: item.get("ext").and_then(Value::as_str).map(str::to_string),
            glob: item.get("glob").and_then(Value::as_str).map(str::to_string),
            exclude: item.get("exclude").and_then(Value::as_str).map(str::to_string),
            mode,
            context: item.get("context").and_then(Value::as_u64).unwrap_or(0) as usize,
            max_results: item.get("max_results").and_then(Value::as_u64).unwrap_or(40) as usize,
        })
    };
    if let Some(arr) = args.get("queries").and_then(Value::as_array) {
        arr.iter().map(|item| parse_one(item, default_mode)).collect()
    } else if args.get("pattern").is_some() {
        Ok(vec![parse_one(args, default_mode)?])
    } else {
        Err("Provide queries or pattern".into())
    }
}

fn call_memory_tool(
    name: &str,
    args: &Value,
    cwd: Option<&Path>,
    cwd_buf: Option<&PathBuf>,
    dedup_cache: &mut HashMap<(String, String), String>,
) -> Result<String, String> {
    match name {
        "aimem_context" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("").to_string();
            let smart = args.get("smart").and_then(Value::as_bool).unwrap_or(true);
            let delta = args.get("delta").and_then(Value::as_bool).unwrap_or(false);
            let session = args.get("session").and_then(Value::as_str).map(str::to_string);
            let token_budget = args.get("token_budget").and_then(Value::as_u64).map(|v| v as usize);
            let mode = if smart { "smart" } else { "compact" }.to_string();
            let req = ContextRequest {
                mode,
                full: false,
                smart,
                delta,
                session,
                reset_session: false,
                query,
                strict: false,
                no_git_hints: false,
                kind: None,
                tag: None,
                code: false,
                repo: None,
                project: None,
                cwd: cwd_buf.cloned(),
                limit: None,
                max_chars: None,
                token_budget,
                tokens: false,
                json: false,
            };
            let op = DaemonOp::Context(req.clone());
            match crate::daemon::try_call_raw(&op) {
                Some(Ok(s)) => Ok(s),
                _ => crate::render_context(req).map(|c| c.stdout),
            }
        }
        "aimem_task" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .ok_or("Missing required argument: query")?
                .to_string();
            let budget = args.get("budget").and_then(Value::as_u64).unwrap_or(250) as usize;
            let base = args.get("base").and_then(Value::as_str).map(str::to_string);
            let trial = args
                .get("trial")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let omit_memory = args
                .get("omit_memory")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let session = args
                .get("session")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    if trial.is_some() {
                        Some(default_session_key(args))
                    } else {
                        std::env::var("AIMEM_SESSION_ID").ok()
                    }
                });
            let req = TaskRequest {
                session,
                trial,
                omit_memory,
                track: !aimem_core::telemetry::is_disabled(),
                code_only: args["code_only"].as_bool().unwrap_or(false),
                full: args["full"].as_bool().unwrap_or(false),
                query,
                budget,
                base,
                tokens: false,
                json: false,
                cwd: cwd_buf.cloned(),
            };
            let op = DaemonOp::Task(req.clone());
            match crate::daemon::try_call_raw(&op) {
                Some(Ok(s)) => Ok(s),
                _ => crate::assistant::render_task(&req, false, None).map(|c| c.stdout),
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
            let req = SearchRequest {
                query,
                mode: None,
                project_only,
                project: None,
                cwd: cwd_buf.cloned(),
                kind,
                tag: None,
                include_inactive: false,
                brief: false,
                full: false,
                limit,
                json: false,
            };
            let op = DaemonOp::Search(req.clone());
            match crate::daemon::try_call_raw(&op) {
                Some(Ok(s)) => Ok(s),
                _ => crate::render_search(req).map(|c| c.stdout),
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
            let (pid, pname, remote) = if global {
                ("global".to_string(), "Global Preferences".to_string(), None)
            } else {
                (proj.id, proj.name, proj.git_remote)
            };
            let entry = aimem_core::inbox::InboxEntry::new(
                pid.clone(),
                kind.to_string(),
                content.to_string(),
                tags.to_string(),
                agent.to_string(),
            );
            let (db, mem, inserted, _) =
                crate::add::save_memory_direct(&entry, &pname, remote.as_deref(), &supersedes)
                    .map_err(|e| e.to_string())?;
            dedup_cache.clear();
            let mut reply = format!(
                "{} [{}#{}] -> {pid}",
                if inserted { "Saved" } else { "Already exists" },
                mem.kind,
                aimem_core::text::short_id(&mem.id)
            );
            if inserted {
                if let Ok(conflicts) = db.detect_write_contradictions(&mem) {
                    for (other, score, reason) in conflicts {
                        let oid = aimem_core::text::short_id(&other.id);
                        let snip = aimem_core::text::truncate_chars(&other.content, 100);
                        reply.push_str(&format!(
                            "\nConflict warning: may contradict [{}#{}] ({:.0}%, {reason}): \"{snip}\" — pass supersedes={oid} if replacing",
                            other.kind,
                            oid,
                            score * 100.0
                        ));
                    }
                }
            }
            Ok(reply)
        }
        _ => unreachable!(),
    }
}

fn call_code_tool(
    name: &str,
    args: &Value,
    cwd: Option<&Path>,
    cwd_buf: Option<&PathBuf>,
    force: bool,
) -> Result<String, String> {
    let proj = detect_project(cwd);
    match name {
        "aimem_code_brief" => {
            let target = args
                .get("target")
                .and_then(Value::as_str)
                .ok_or("Missing required argument: target")?
                .to_string();
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(8) as usize;
            let op = DaemonOp::CodeBrief(CodeBriefRequest {
                cwd: cwd_buf.cloned(),
                target: target.clone(),
                limit,
                json: false,
            });
            let body = match crate::daemon::try_call_raw(&op) {
                Some(Ok(s)) => s,
                _ => crate::code::render_brief(cwd, &target, limit, false, false)
                    .map_err(|e| e.to_string())?
                    .stdout,
            };
            Ok(body)
        }
        "aimem_code_architecture" => {
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(15) as usize;
            graph::ensure_indexed(&proj.root_path, &proj.id).map_err(|e| e.to_string())?;
            let rep = graph::architecture(&proj.root_path, &proj.id, limit).map_err(|e| e.to_string())?;
            Ok(graph::format_architecture(&rep))
        }
        "aimem_code_trace" => {
            let symbol = args
                .get("symbol")
                .and_then(Value::as_str)
                .ok_or("Missing required argument: symbol")?;
            let direction = args.get("direction").and_then(Value::as_str).unwrap_or("both");
            let depth = args.get("depth").and_then(Value::as_u64).unwrap_or(4) as usize;
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
            graph::ensure_indexed(&proj.root_path, &proj.id).map_err(|e| e.to_string())?;
            let rep = graph::trace(&proj.id, symbol, direction, depth, limit).map_err(|e| e.to_string())?;
            Ok(graph::format_trace(&rep))
        }
        "aimem_code_impact" => {
            let symbol = args
                .get("symbol")
                .and_then(Value::as_str)
                .ok_or("Missing required argument: symbol")?;
            let depth = args.get("depth").and_then(Value::as_u64).unwrap_or(3) as usize;
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
            graph::ensure_indexed(&proj.root_path, &proj.id).map_err(|e| e.to_string())?;
            let rep = graph::impact_analysis(&proj.id, symbol, depth, limit).map_err(|e| e.to_string())?;
            Ok(graph::format_impact(&rep))
        }
        "aimem_code_explain" => {
            let file = args
                .get("file")
                .and_then(Value::as_str)
                .ok_or("Missing required argument: file")?;
            graph::ensure_indexed(&proj.root_path, &proj.id).map_err(|e| e.to_string())?;
            let db = aimem_core::db::Database::open_read_only_default().ok();
            let rep = graph::explain_file(&proj.root_path, &proj.id, file, db.as_ref())
                .map_err(|e| e.to_string())?;
            Ok(graph::format_explain(&rep))
        }
        "aimem_code_outline" => {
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
            let min_lines = args.get("min_lines").and_then(Value::as_u64).unwrap_or(0) as usize;
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(40) as usize;
            let max_chars = args.get("max_chars").and_then(Value::as_u64).unwrap_or(8000) as usize;
            let outlines = graph::outline(&proj.root_path, &proj.id, &files, min_lines, limit)
                .map_err(|e| e.to_string())?;
            Ok(graph::format_outline(&outlines, max_chars))
        }
        "aimem_code_search" => {
            let max_chars = args.get("max_chars").and_then(Value::as_u64).unwrap_or(8500) as usize;
            let queries = parse_code_search_queries(args)?;
            let report = graph::batch_search(&proj.root_path, &queries).map_err(|e| e.to_string())?;
            Ok(graph::format_batch_search(&report, max_chars))
        }
        "aimem_code_slice" => {
            let specs: Vec<String> = args
                .get("specs")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .ok_or("Missing required argument: specs")?;
            let max_chars = args.get("max_chars").and_then(Value::as_u64).unwrap_or(8500) as usize;
            let sess = default_session_key(args);
            let page = crate::code::read_slices_with_session(&proj, &specs, max_chars, Some(&sess), force)
                .map_err(|e| e.to_string())?;
            Ok(page.render(max_chars))
        }
        "aimem_code_pack" => {
            let target = args
                .get("target")
                .and_then(Value::as_str)
                .ok_or("Missing required argument: target")?
                .to_string();
            let budget = args.get("budget").and_then(Value::as_u64).unwrap_or(1200) as usize;
            let sess = args
                .get("session")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| Some(default_session_key(args)));
            let cap = crate::code::render_pack(cwd, &target, budget, sess.as_deref(), force, false, false)
                .map_err(|e| e.to_string())?;
            Ok(cap.stdout)
        }
        "aimem_code_check_diff" => {
            let base = args.get("base").and_then(Value::as_str);
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
            let rep = graph::check_diff(&proj.root_path, &proj.id, base, limit)
                .map_err(|e| e.to_string())?;
            Ok(graph::format_diff_check(&rep))
        }
        "aimem_code_duplicates" => {
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
            let tier = graph::DuplicateTier::parse(
                args.get("tier").and_then(Value::as_str).unwrap_or("all"),
            )
            .map_err(|e| e.to_string())?;
            let threshold = args.get("threshold").and_then(Value::as_f64).unwrap_or(0.72);
            graph::ensure_indexed(&proj.root_path, &proj.id).map_err(|e| e.to_string())?;
            let rows = graph::duplicates_filtered(
                &proj.root_path,
                &proj.id,
                &graph::DuplicateOptions {
                    tier,
                    threshold,
                    limit,
                },
            )
            .map_err(|e| e.to_string())?;
            Ok(rows.join("\n"))
        }
        _ => unreachable!(),
    }
}

fn arg_str_list(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn call_ops_tool(
    name: &str,
    args: &Value,
    cwd: Option<&Path>,
    dedup_cache: &mut HashMap<(String, String), String>,
) -> Result<String, String> {
    match name {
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
                Ok(String::from_utf8_lossy(&out.stdout).into_owned())
            } else {
                Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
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
                Ok(String::from_utf8_lossy(&out.stdout).into_owned())
            } else {
                Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
            }
        }
        "aimem_checks_regressions" => crate::checks::mcp_regressions(cwd, args),
        "aimem_memory_utility" => crate::assistant::utility_report_json(cwd),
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
                    let files = arg_str_list(args, "files");
                    let notes = telemetry::HandoffNotes {
                        symbols: arg_str_list(args, "symbols"),
                        facts: arg_str_list(args, "facts"),
                        decisions: arg_str_list(args, "decisions"),
                        attempts: arg_str_list(args, "attempts"),
                        tests: arg_str_list(args, "tests"),
                    };
                    let h = telemetry::save_verified_handoff(
                        &proj, title, summary, next_steps, &files, agent, notes,
                    )?;
                    dedup_cache.clear();
                    Ok(serde_json::to_string(&h).unwrap_or_default())
                }
                "list" => {
                    let include_done = args.get("include_done").and_then(Value::as_bool).unwrap_or(false);
                    let list = telemetry::list_handoffs(&proj.id, include_done)
                        .map_err(|e| e.to_string())?;
                    Ok(serde_json::to_string(&list).unwrap_or_default())
                }
                "inspect" | "claim" | "done" => {
                    let id = args.get("id").and_then(Value::as_str).ok_or("Missing id")?;
                    let agent = args.get("agent").and_then(Value::as_str).unwrap_or("mcp");
                    if action == "inspect" {
                        return Ok(json!(telemetry::inspect_handoff(&proj, id)?).to_string());
                    }
                    let out = if action == "claim" {
                        json!(telemetry::claim_handoff(&proj, id, agent)?)
                    } else {
                        let h = telemetry::complete_handoff(&proj, id, agent)?;
                        json!({"ok": true, "id": h.id})
                    };
                    dedup_cache.clear();
                    Ok(out.to_string())
                }
                _ => Err(format!("Unknown handoff action: {action}")),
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
                    crate::code::mark_files_read(&proj, &sess, &files)?;
                    Ok(json!({ "marked": files.len(), "session": sess }).to_string())
                }
                "list" => {
                    let map = telemetry::session_read_files(&sess, &crate::code::read_scope(&proj));
                    Ok(json!({ "session": sess, "files": map }).to_string())
                }
                "reset" => {
                    dedup_cache.clear();
                    let n = telemetry::reset_session_reads(&sess, Some(&crate::code::read_scope(&proj)))
                        .map_err(|e| e.to_string())?;
                    Ok(json!({ "reset": n, "session": sess }).to_string())
                }
                _ => Err(format!("Unknown session_read action: {action}")),
            }
        }
        _ => Err(format!("Unknown tool: {name}")),
    }
}

fn call_tool(
    name: &str,
    args: &Value,
    dedup_cache: &mut HashMap<(String, String), String>,
) -> Result<String, String> {
    let cwd_buf = arg_cwd(args);
    let cwd = cwd_buf.as_deref();
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
    let dedupable = is_dedupable_read(name)
        && !(name == "aimem_task" && args.get("trial").and_then(Value::as_str).is_some());
    let stamp = dedupable.then(|| state_stamp(cwd));
    let cache_key = dedupable.then(|| (name.to_string(), canonical_args(args)));

    if !force {
        if let (Some(ref key), Some(ref cur_stamp)) = (&cache_key, &stamp) {
            if dedup_cache.get(key) == Some(cur_stamp) {
                return Ok("[dedup: unchanged since earlier call in this session; pass force=true to re-emit]".into());
            }
        }
    }

    let output = match name {
        "aimem_context" | "aimem_task" | "aimem_search" | "aimem_add" => {
            call_memory_tool(name, args, cwd, cwd_buf.as_ref(), dedup_cache)?
        }
        n if n.starts_with("aimem_code_") => {
            call_code_tool(n, args, cwd, cwd_buf.as_ref(), force)?
        }
        _ => call_ops_tool(name, args, cwd, dedup_cache)?,
    };

    if let (Some(key), Some(cur_stamp)) = (cache_key, stamp) {
        dedup_cache.insert(key, cur_stamp);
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
    let mut dedup_cache: HashMap<(String, String), String> = HashMap::new();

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
