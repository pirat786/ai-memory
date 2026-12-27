//! Lean stdio JSON-RPC 2.0 MCP server exposing unified cross-agent AI memory.

use aimem_core::db::data_dir;
use aimem_core::project::detect_project;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

fn file_stamp(path: &Path) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return "0:0".to_string();
    };
    if meta.len() == 0 {
        return "0:0".to_string();
    }
    let ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}:{ns}", meta.len())
}

fn state_stamp(cwd: Option<&Path>) -> String {
    let dir = data_dir();
    let proj = detect_project(cwd);
    format!(
        "{}|{}|{}",
        file_stamp(&dir.join("memory.db")),
        file_stamp(&dir.join("memory.db-wal")),
        proj.id
    )
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty())
}

fn opt_string(args: &Value, key: &str) -> Option<String> {
    opt_str(args, key).map(str::to_string)
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    opt_str(args, key).ok_or_else(|| format!("Missing required string argument: {key}"))
}

fn opt_bool(args: &Value, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn opt_usize(args: &Value, key: &str) -> Option<usize> {
    args.get(key).and_then(Value::as_u64).map(|v| v as usize)
}

fn arg_cwd(args: &Value) -> Option<PathBuf> {
    opt_str(args, "cwd").map(PathBuf::from)
}

fn canonical_args(args: &Value) -> String {
    let mut map = args.as_object().cloned().unwrap_or_default();
    map.remove("force");
    let mut keys: Vec<_> = map.keys().cloned().collect();
    keys.sort();
    let sorted: serde_json::Map<String, Value> = keys
        .into_iter()
        .filter_map(|k| map.remove(&k).map(|v| (k, v)))
        .collect();
    serde_json::to_string(&Value::Object(sorted)).unwrap_or_default()
}

fn is_read_tool(name: &str) -> bool {
    matches!(name, "aimem_context" | "aimem_search" | "aimem_list")
}

fn tool_definitions() -> Value {
    json!({
        "tools": [
            {
                "name": "aimem_context",
                "description": "Load compact global + current project memory context.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" },
                        "mode": { "type": "string", "enum": ["compact", "index", "full", "smart"] },
                        "kind": { "type": "string" },
                        "tag": { "type": "string" },
                        "max_chars": { "type": "integer" },
                        "cwd": { "type": "string" },
                        "force": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "aimem_search",
                "description": "Full-text search across memories (FTS5 with stemming, OR relaxation, typo tolerance, and LIKE fallback).",
                "inputSchema": {
                    "type": "object",
                    "required": ["query"],
                    "properties": {
                        "query": { "type": "string" },
                        "project_only": { "type": "boolean" },
                        "kind": { "type": "string" },
                        "tag": { "type": "string" },
                        "limit": { "type": "integer" },
                        "include_inactive": { "type": "boolean" },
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
                        "pin": { "type": "boolean" },
                        "importance": { "type": "integer" },
                        "expires": { "type": "string" },
                        "scope": { "type": "string" },
                        "agent": { "type": "string" },
                        "cwd": { "type": "string" }
                    }
                }
            },
            {
                "name": "aimem_edit",
                "description": "Update an existing memory entry by ID or prefix.",
                "inputSchema": {
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string" },
                        "content": { "type": "string" },
                        "kind": { "type": "string" },
                        "tags": { "type": "string" }
                    }
                }
            },
            {
                "name": "aimem_resolve",
                "description": "Mark a bug/issue memory as resolved (appends status:resolved).",
                "inputSchema": {
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string" }
                    }
                }
            },
            {
                "name": "aimem_list",
                "description": "List projects or recent memories in the current/specified project.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "projects": { "type": "boolean" },
                        "project": { "type": "string" },
                        "limit": { "type": "integer" },
                        "cwd": { "type": "string" },
                        "force": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "aimem_show",
                "description": "Show full details of a memory entry by ID or prefix.",
                "inputSchema": {
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string" }
                    }
                }
            },
            {
                "name": "aimem_delete",
                "description": "Soft-delete a memory entry by ID or prefix.",
                "inputSchema": {
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string" }
                    }
                }
            },
            {
                "name": "aimem_sync",
                "description": "Synchronize local memory database with Google Drive.",
                "inputSchema": {
                    "type": "object",
                    "properties": {}
                }
            }
        ]
    })
}

fn dispatch_tool(name: &str, args: &Value) -> Result<String, String> {
    let cwd = arg_cwd(args);
    match name {
        "aimem_context" => crate::render_context_text(crate::ContextParams {
            query: args
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            mode: opt_string(args, "mode").unwrap_or_else(|| "compact".into()),
            kind: opt_string(args, "kind"),
            tag: opt_string(args, "tag"),
            max_chars: opt_usize(args, "max_chars"),
            limit: None,
            project: None,
            cwd,
            strict: false,
            no_git_hints: false,
            json: false,
        }),
        "aimem_search" => crate::render_search_text(crate::SearchParams {
            query: req_str(args, "query")?.to_string(),
            project_only: opt_bool(args, "project_only"),
            project: None,
            cwd,
            kind: opt_string(args, "kind"),
            tag: opt_string(args, "tag"),
            include_inactive: opt_bool(args, "include_inactive"),
            brief: false,
            full: false,
            limit: opt_usize(args, "limit").unwrap_or(20),
            json: false,
        }),
        "aimem_add" => {
            let supersedes = match args.get("supersedes") {
                Some(Value::String(s)) if !s.trim().is_empty() => vec![s.trim().to_string()],
                Some(Value::Array(arr)) => arr
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string)
                    .collect(),
                _ => Vec::new(),
            };
            crate::add::save_memory_from_params(crate::add::AddParams {
                content: req_str(args, "content")?.to_string(),
                kind: opt_string(args, "kind").unwrap_or_else(|| "note".into()),
                tags: opt_string(args, "tags").unwrap_or_default(),
                agent: opt_string(args, "agent").unwrap_or_else(|| "mcp".into()),
                global: opt_bool(args, "global"),
                project: None,
                cwd,
                supersedes,
                pin: opt_bool(args, "pin"),
                importance: args
                    .get("importance")
                    .and_then(Value::as_u64)
                    .map(|v| v.clamp(1, 5) as u8),
                expires: opt_string(args, "expires"),
                scope: opt_string(args, "scope"),
            })
            .map_err(|e| e.to_string())
        }
        "aimem_edit" => crate::run_edit_direct(
            req_str(args, "id")?,
            opt_str(args, "content"),
            opt_str(args, "kind"),
            opt_str(args, "tags"),
        ),
        "aimem_resolve" => crate::run_resolve_direct(req_str(args, "id")?, "status:resolved", "Resolved"),
        "aimem_list" => crate::render_list_text(
            opt_bool(args, "projects"),
            opt_string(args, "project"),
            cwd,
            opt_usize(args, "limit").unwrap_or(30),
        ),
        "aimem_show" => crate::render_show_text(req_str(args, "id")?, false),
        "aimem_delete" => crate::run_rm_direct(req_str(args, "id")?),
        "aimem_sync" => crate::run_sync_text(),
        _ => Err(format!("Unknown tool: {name}")),
    }
}

fn call_tool(
    name: &str,
    args: &Value,
    dedup_cache: &mut HashMap<(String, String), String>,
) -> Result<String, String> {
    let cwd = arg_cwd(args);
    let force = opt_bool(args, "force");
    let read_only = is_read_tool(name);
    let stamp = read_only.then(|| state_stamp(cwd.as_deref()));
    let cache_key = read_only.then(|| (name.to_string(), canonical_args(args)));

    if read_only && !force {
        if let (Some(ref key), Some(ref cur_stamp)) = (&cache_key, &stamp) {
            if dedup_cache.get(key) == Some(cur_stamp) {
                return Ok(
                    "[dedup: unchanged since earlier call in this session; pass force=true to re-emit]"
                        .into(),
                );
            }
        }
    }

    let output = dispatch_tool(name, args)?;
    if read_only {
        if let (Some(key), Some(cur_stamp)) = (cache_key, stamp) {
            dedup_cache.insert(key, cur_stamp);
        }
    } else {
        dedup_cache.clear();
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
        let line = line.map_err(|e| e.to_string())?;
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
        if id.is_none() || (id == Some(Value::Null) && method.starts_with("notifications/")) {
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
        write_msg(&mut stdout, &response).map_err(|e| e.to_string())?;
    }
    Ok(())
}
