use aimem_core::context::{render_with_options, RenderMode, RenderOptions};
use aimem_core::db::{load_config, Project};
use aimem_core::project::{detect_project, git_context_hints};
use clap::ValueEnum;
use std::io::Read;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum HookPlatform {
    Claude,
    Gemini,
    Cursor,
    Codex,
}

pub fn run(platform: HookPlatform, cwd_override: Option<&std::path::Path>) {
    if let Err(err) = run_inner(platform, cwd_override) {
        eprintln!("aimem hook error: {err}");
        if !matches!(platform, HookPlatform::Codex) {
            println!("{{}}");
        }
    }
}

fn run_inner(platform: HookPlatform, cwd_override: Option<&std::path::Path>) -> Result<(), String> {
    let mut raw = String::new();
    let _ = std::io::stdin().read_to_string(&mut raw);
    let input: serde_json::Value = if raw.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(&raw).unwrap_or_else(|_| serde_json::json!({}))
    };

    let cwd_from_json = input
        .get("cwd")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let cwd = cwd_override.map(PathBuf::from).or(cwd_from_json);

    let prompt = input
        .get("prompt")
        .or_else(|| input.get("user_prompt"))
        .or_else(|| input.get("message"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    let event_name = input
        .get("hook_event_name")
        .or_else(|| input.get("event"))
        .and_then(|v| v.as_str())
        .unwrap_or(if prompt.is_empty() {
            "SessionStart"
        } else if matches!(platform, HookPlatform::Gemini) {
            "BeforeAgent"
        } else {
            "UserPromptSubmit"
        })
        .to_string();

    let store = crate::open_read_store()?;
    let detected = detect_project(cwd.as_deref());
    let pid = &detected.id;
    crate::stats::set_project(pid);
    crate::stats::record_input(&prompt);
    let proj = store.get_project(pid)?.unwrap_or_else(|| Project {
        id: pid.clone(),
        name: detected.name.clone(),
        git_remote: detected.git_remote.clone(),
        summary: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
    });

    let global = store.list_memories(Some("global"), i64::MAX as usize)?;
    let mut local = if pid == "global" {
        Vec::new()
    } else {
        store.list_memories(Some(pid), i64::MAX as usize)?
    };
    let cfg = load_config();
    for source in cfg.sources_for(pid) {
        local.extend(store.list_memories(Some(&source), i64::MAX as usize)?);
    }
    local.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

    let (branch, hints) = git_context_hints(&detected.root_path);
    let is_prompt_hook = !prompt.is_empty();
    let opts = RenderOptions {
        mode: RenderMode::Compact,
        strict_query: is_prompt_hook,
        git_hints: hints,
        current_branch: branch,
        ..Default::default()
    };
    let limit = if is_prompt_hook { 8 } else { 20 };
    let max_chars = if is_prompt_hook { 1800 } else { 6000 };
    let preview = render_with_options(&proj, global, local, &prompt, limit, max_chars, &opts);

    let graph_ready = pid != "global"
        && aimem_core::graph::status(pid)
            .ok()
            .flatten()
            .is_some_and(|st| {
                detected
                    .root_path
                    .canonicalize()
                    .ok()
                    .as_deref()
                    == Some(std::path::Path::new(&st.root))
            });

    let text = if is_prompt_hook {
        let refs = aimem_core::db::extract_code_refs(&prompt, "");
        let code_hints = if graph_ready && !refs.is_empty() {
            aimem_core::graph::prompt_hints(pid, &refs, 500)
        } else {
            None
        };
        if preview.query_hits == 0 && code_hints.is_none() {
            if !matches!(platform, HookPlatform::Codex) {
                println!("{{}}");
            }
            return Ok(());
        }
        let mut parts = Vec::new();
        if preview.query_hits > 0 && !preview.rendered.trim().is_empty() {
            parts.push(preview.rendered);
        }
        if let Some((hints_text, matched_files)) = code_hints {
            parts.push(hints_text);
            if preview.query_hits == 0 {
                if let Ok(db) = aimem_core::db::Database::open_read_only_default() {
                    let top_sym = refs
                        .iter()
                        .find(|(k, _)| k != "file")
                        .map(|(_, v)| v.as_str())
                        .unwrap_or("");
                    if let Ok(linked) = db.memories_for_code(pid, top_sym, &matched_files, 3) {
                        if !linked.is_empty() {
                            let mut mem_lines = vec!["## Linked Memories".to_string()];
                            for (m, via) in linked {
                                let flat = m.content.split_whitespace().collect::<Vec<_>>().join(" ");
                                let short: String = if flat.chars().count() > 140 {
                                    let mut s: String = flat.chars().take(139).collect();
                                    s.push('…');
                                    s
                                } else {
                                    flat
                                };
                                mem_lines.push(format!(
                                    "- [{}#{}] ({via}) {short}",
                                    m.kind,
                                    m.id.get(..8).unwrap_or(&m.id)
                                ));
                            }
                            parts.push(mem_lines.join("\n"));
                        }
                    }
                }
            }
        }
        parts.join("\n\n")
    } else {
        let map_text = if graph_ready {
            aimem_core::graph::compact_map(pid, 600)
        } else {
            None
        };
        let map_cost = map_text
            .as_deref()
            .map(|m| crate::tokens::count(m) + 4)
            .unwrap_or(0)
            .min(180);
        let mem_budget = crate::tokens::DEFAULT_CONTEXT.saturating_sub(map_cost).max(200);
        let mut out = crate::tokens::context(&preview, "", "", mem_budget);
        if let Some(map) = map_text {
            let room = crate::tokens::DEFAULT_CONTEXT.saturating_sub(crate::tokens::count(&out) + 2);
            if room >= 20 {
                let mut candidate = out.clone();
                if !candidate.ends_with('\n') {
                    candidate.push('\n');
                }
                candidate.push('\n');
                candidate.push_str(&map);
                candidate.push('\n');
                if crate::tokens::count(&candidate) <= crate::tokens::DEFAULT_CONTEXT {
                    out = candidate;
                }
            }
        }
        if let Ok(handoffs) = aimem_core::telemetry::list_handoffs(pid, false) {
            if !handoffs.is_empty() {
                let mut h_lines = vec!["## Pending Handoffs".to_string()];
                for h in handoffs.iter().take(2) {
                    h_lines.push(format!("- [{}#{}] {}", h.status, h.id, h.title));
                }
                let block = h_lines.join("\n");
                if crate::tokens::count(&out) + crate::tokens::count(&block) + 2
                    <= crate::tokens::DEFAULT_CONTEXT + 60
                {
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push('\n');
                    out.push_str(&block);
                    out.push('\n');
                }
            }
        } else if pid != "global"
            && detected.root_path.is_dir()
            && (detected.root_path.join(".git").exists()
                || (detected.root_path != aimem_core::rules::home_dir()
                    && detected.root_path.parent().is_some()))
        {
            if let Ok(exe) = std::env::current_exe() {
                let mut cmd = std::process::Command::new(exe);
                cmd.args(["code", "index"])
                    .current_dir(&detected.root_path)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    cmd.creation_flags(0x08000000);
                }
                let _ = cmd.spawn();
            }
        }
        out
    };
    match platform {
        HookPlatform::Claude | HookPlatform::Gemini => {
            let payload = serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": event_name,
                    "additionalContext": text
                }
            });
            let out = format!("{}\n", serde_json::to_string(&payload).unwrap());
            crate::stats::emit_stdout(&out);
        }
        HookPlatform::Cursor => {
            let payload = serde_json::json!({
                "additional_context": text
            });
            let out = format!("{}\n", serde_json::to_string(&payload).unwrap());
            crate::stats::emit_stdout(&out);
        }
        HookPlatform::Codex => {
            crate::stats::emit_stdout(&text);
        }
    }
    Ok(())
}
