use aimem_core::context::{render_with_options, RenderMode, RenderOptions};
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
    let (proj, global, local, _cfg) = crate::load_context_memories(&store, &detected, pid, true)?;

    let (branch, hints) = git_context_hints(&detected.root_path);
    let is_prompt_hook = !prompt.is_empty();
    let opts = RenderOptions {
        mode: RenderMode::Compact,
        strict_query: is_prompt_hook,
        git_hints: hints,
        current_branch: branch,
        conflict_ids: store.conflicting_memory_ids(pid).unwrap_or_default(),
        ..Default::default()
    };
    let limit = if is_prompt_hook { 8 } else { 20 };
    let max_chars = if is_prompt_hook { 1800 } else { 4500 };
    let preview = render_with_options(&proj, global, local, &prompt, limit, max_chars, &opts);

    if is_prompt_hook && (preview.query_hits == 0 || preview.rendered.trim().is_empty()) {
        if !matches!(platform, HookPlatform::Codex) {
            println!("{{}}");
        }
        return Ok(());
    }

    let text = preview.rendered;
    match platform {
        HookPlatform::Claude | HookPlatform::Gemini => {
            let payload = serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": event_name,
                    "additionalContext": text
                }
            });
            println!("{}", serde_json::to_string(&payload).unwrap());
        }
        HookPlatform::Cursor => {
            let payload = serde_json::json!({ "additional_context": text });
            println!("{}", serde_json::to_string(&payload).unwrap());
        }
        HookPlatform::Codex => {
            print!("{text}");
        }
    }
    Ok(())
}
