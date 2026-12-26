use std::path::{Path, PathBuf};

pub(crate) const START_MARKER: &str = "<!-- AI-MEMORY-START -->";
pub(crate) const END_MARKER: &str = "<!-- AI-MEMORY-END -->";
const CURSOR_FRONTMATTER: &str =
    "---\ndescription: Unified cross-agent AI memory (aimem)\nalwaysApply: true\n---";

pub fn rule_block_for(agent: &str, has_hook: bool) -> String {
    let startup = if has_hook {
        "- Keep reusable software project-independent. Derive domain terms, paths and identifiers from data or configuration. Never encode expected benchmark answers in production logic. Verify on unrelated examples.
- **At the start of a task** in any project, if memory context was not already injected by a hook, run `aimem context`."
    } else {
        "- **At the start of a task** in any project, run `aimem context` to load global user preferences and project-specific memory."
    };
    format!(
        r#"<!-- AI-MEMORY-START -->
## Unified AI Memory (`aimem`)

You have access to a shared cross-agent memory CLI (`aimem`) synced across the user's machines.
{startup}
- For a task overview, use `aimem task "<query>" --budget 3000`. For branch review use `aimem code diff-impact --base <ref>`, `aimem code tests --changed --base <ref>` and `aimem code verify`.
- After loading context, use `aimem code tree` for module overview, `aimem code brief <file|symbol>` for a compact dossier (defs, callers, callees, tests, linked memories), `aimem code diff-impact` for git change risk, or `aimem code find|callers|callees <symbol>`. Missing indexes auto-build on first use and changed files auto-refresh automatically; run `aimem code index --rebuild` only after timestamp restores. Without an index use `aimem context --query <symbol> --code --limit 0`.
- For fast multi-file inspection use `aimem code outline [files...] [--min-lines N]`, `aimem code search <p1> [p2...] [--mode count|files|content] [--glob <pat>]`, `aimem code slice <path:start-end,...>`, `aimem code pack <target> [--budget N]`, `aimem code check-diff [--base <ref>]`, and `aimem code duplicates [--tier all|exact|ast|near|drift]` (MCP equivalents: `aimem_code_outline`, `aimem_code_search`, `aimem_code_slice`, `aimem_code_pack`, `aimem_code_check_diff`, `aimem_code_duplicates`).
- For multi-agent continuity and regression tracking, use `aimem code slice --session <id>`, `aimem handoff save|inspect|claim|done` (MCP: `aimem_handoff`), and `aimem checks regressions` (MCP: `aimem_checks_regressions`).
- **When searching past decisions or bugs**, run `aimem search "<query>"`. Use `--brief` for a compact map or `aimem show <id>` for full entry details.
- **Before your final reply**, check whether the conversation produced a durable fact worth reusing in a future session: an agreed project decision, a confirmed architectural constraint, a verified bug cause or fix, or an explicitly stated lasting preference. Save or update facts without waiting for the user to ask:
  - New project fact: `aimem add "<fact>" --kind <decision|arch|bug|note> --agent {agent}` (use `--stdin` for multi-line or symbol-heavy text)
  - Update existing fact: `aimem edit <id> --content "<updated>"`
  - Replace outdated fact: `aimem add "<new-fact>" --supersedes <old-id> --kind <kind> --agent {agent}`
  - Close fixed bug: `aimem resolve <id>`
  - Lasting cross-project preference: `aimem add "<preference>" --global --kind pref --agent {agent}`
  - Write saved facts in concise English (1–2 sentences). Skip duplicates, tentative ideas, temporary details, transcripts, and secrets.
  - If SQLite is inaccessible, use the configured inbox for project facts. Treat `Queued` as pending import, and report a write failure if the fact was neither saved nor queued.
<!-- AI-MEMORY-END -->"#
    )
}

pub fn home_dir() -> PathBuf {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

pub fn install_global_rules() -> std::io::Result<Vec<PathBuf>> {
    install_global_rules_selective(true)
}

pub fn install_global_rules_selective(include_all: bool) -> std::io::Result<Vec<PathBuf>> {
    let home = home_dir();
    let targets = [
        (home.join(".claude").join("CLAUDE.md"), "claude", true),
        (
            home.join(".gemini").join("antigravity").join("AGENTS.md"),
            "antigravity",
            false,
        ),
        (home.join(".gemini").join("GEMINI.md"), "gemini", true),
        (home.join(".codex").join("AGENTS.md"), "codex", false),
        (
            home.join(".cursor").join("rules").join("aimem.mdc"),
            "cursor",
            true,
        ),
    ];

    let mut updated = Vec::new();
    for (path, agent, has_hook) in targets {
        let root_exists = path
            .parent()
            .and_then(|p| {
                if agent == "cursor" {
                    p.parent()
                } else {
                    Some(p)
                }
            })
            .is_some_and(|p| p.exists());
        if include_all || root_exists {
            let block = rule_block_for(agent, has_hook);
            upsert_rule_file_with_block(&path, &block)?;
            updated.push(path);
        }
    }
    if include_all || home.join(".claude").exists() {
        if let Ok(settings_path) = install_claude_settings() {
            updated.push(settings_path);
        }
    }
    if include_all || home.join(".gemini").exists() {
        if let Ok(gemini_path) = install_gemini_hooks() {
            updated.push(gemini_path);
        }
    }
    if include_all || home.join(".cursor").exists() {
        if let Ok(cursor_path) = install_cursor_hooks() {
            updated.push(cursor_path);
        }
    }
    if include_all || home.join(".codex").exists() {
        if let Ok(codex_path) = install_codex_rules() {
            updated.push(codex_path);
        }
    }
    Ok(updated)
}

pub fn install_claude_settings() -> std::io::Result<PathBuf> {
    let path = home_dir().join(".claude").join("settings.json");
    upsert_claude_settings(&path)?;
    Ok(path)
}

fn ensure_hook_command(hooks_obj: &mut serde_json::Map<String, serde_json::Value>, event: &str, cmd: &str) {
    let arr_val = hooks_obj
        .entry(event)
        .or_insert_with(|| serde_json::json!([]));
    if let Some(arr) = arr_val.as_array_mut() {
        for entry in arr.iter_mut() {
            if let Some(inner) = entry.get_mut("hooks").and_then(|h| h.as_array_mut()) {
                for item in inner.iter_mut() {
                    if let Some(existing) = item.get("command").and_then(|c| c.as_str()) {
                        if existing == "aimem context" || existing == cmd {
                            item["command"] = serde_json::Value::String(cmd.to_string());
                            return;
                        }
                    }
                }
            }
        }
        arr.push(serde_json::json!({
            "hooks": [
                {
                    "type": "command",
                    "command": cmd
                }
            ]
        }));
    }
}

fn upsert_json_file(
    path: &Path,
    default_root: serde_json::Value,
    root_err: &str,
    mutate: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut root: serde_json::Value = match std::fs::read_to_string(path) {
        Ok(raw) if !raw.trim().is_empty() => serde_json::from_str(&raw)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?,
        _ => default_root,
    };
    let obj = root
        .as_object_mut()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, root_err))?;
    mutate(obj)?;
    write_json_atomic(path, &root)
}

pub fn upsert_claude_settings(path: &Path) -> std::io::Result<()> {
    upsert_json_file(
        path,
        serde_json::json!({}),
        "settings.json root must be an object",
        |obj| {
            // 1. permissions.allow += "Bash(aimem *)" (migrate deprecated "Bash(aimem:*)" if present)
            let perms = obj
                .entry("permissions")
                .or_insert_with(|| serde_json::json!({}));
            if let Some(perms_obj) = perms.as_object_mut() {
                let allow = perms_obj
                    .entry("allow")
                    .or_insert_with(|| serde_json::json!([]));
                if let Some(arr) = allow.as_array_mut() {
                    let modern = "Bash(aimem *)";
                    arr.retain(|v| v.as_str() != Some("Bash(aimem:*)"));
                    if !arr.iter().any(|v| v.as_str() == Some(modern)) {
                        arr.push(serde_json::Value::String(modern.to_string()));
                    }
                }
            }

            // 2. hooks.SessionStart & hooks.UserPromptSubmit -> "aimem hook claude"
            let hooks = obj.entry("hooks").or_insert_with(|| serde_json::json!({}));
            if let Some(hooks_obj) = hooks.as_object_mut() {
                ensure_hook_command(hooks_obj, "SessionStart", "aimem hook claude");
                ensure_hook_command(hooks_obj, "UserPromptSubmit", "aimem hook claude");
            }
            Ok(())
        },
    )
}

pub fn install_gemini_hooks() -> std::io::Result<PathBuf> {
    let path = home_dir().join(".gemini").join("settings.json");
    upsert_gemini_settings(&path)?;
    Ok(path)
}

pub fn upsert_gemini_settings(path: &Path) -> std::io::Result<()> {
    upsert_json_file(
        path,
        serde_json::json!({}),
        "gemini settings.json root must be an object",
        |obj| {
            let cfg = obj
                .entry("hooksConfig")
                .or_insert_with(|| serde_json::json!({}));
            if let Some(cfg_obj) = cfg.as_object_mut() {
                cfg_obj.insert("enabled".to_string(), serde_json::Value::Bool(true));
            }
            let hooks = obj.entry("hooks").or_insert_with(|| serde_json::json!({}));
            if let Some(hooks_obj) = hooks.as_object_mut() {
                ensure_hook_command(hooks_obj, "SessionStart", "aimem hook gemini");
                ensure_hook_command(hooks_obj, "BeforeAgent", "aimem hook gemini");
            }
            Ok(())
        },
    )
}

pub fn install_cursor_hooks() -> std::io::Result<PathBuf> {
    let path = home_dir().join(".cursor").join("hooks.json");
    upsert_cursor_hooks(&path)?;
    Ok(path)
}

pub fn upsert_cursor_hooks(path: &Path) -> std::io::Result<()> {
    upsert_json_file(
        path,
        serde_json::json!({ "version": 1 }),
        "cursor hooks.json root must be an object",
        |obj| {
            obj.entry("version").or_insert_with(|| serde_json::json!(1));
            let hooks = obj.entry("hooks").or_insert_with(|| serde_json::json!({}));
            if let Some(hooks_obj) = hooks.as_object_mut() {
                let arr_val = hooks_obj
                    .entry("sessionStart")
                    .or_insert_with(|| serde_json::json!([]));
                if let Some(arr) = arr_val.as_array_mut() {
                    let has_cmd = arr.iter().any(|item| {
                        item.get("command").and_then(|c| c.as_str()) == Some("aimem hook cursor")
                    });
                    if !has_cmd {
                        arr.push(serde_json::json!({ "command": "aimem hook cursor" }));
                    }
                }
            }
            Ok(())
        },
    )
}

pub fn install_codex_rules() -> std::io::Result<PathBuf> {
    let path = home_dir().join(".codex").join("rules").join("default.rules");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let rule_line = r#"prefix_rule(pattern=["aimem"], decision="allow")"#;
    if !existing.contains(rule_line) {
        let trimmed = existing.trim_end();
        let next = if trimmed.is_empty() {
            format!("{rule_line}\n")
        } else {
            format!("{trimmed}\n{rule_line}\n")
        };
        std::fs::write(&path, next)?;
    }
    Ok(path)
}

pub fn upsert_mcp_json(path: &Path) -> std::io::Result<()> {
    upsert_json_file(
        path,
        serde_json::json!({}),
        "MCP config root must be a JSON object",
        |obj| {
            let servers = obj
                .entry("mcpServers")
                .or_insert_with(|| serde_json::json!({}));
            let servers_obj = servers.as_object_mut().ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "mcpServers must be a JSON object",
                )
            })?;
            servers_obj
                .entry("aimem")
                .or_insert_with(|| serde_json::json!({ "command": "aimem", "args": ["mcp"] }));
            Ok(())
        },
    )
}

pub fn upsert_codex_mcp_toml(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    if existing.contains("[mcp_servers.aimem]") {
        return Ok(());
    }
    let block = "[mcp_servers.aimem]\ncommand = \"aimem\"\nargs = [\"mcp\"]\n";
    let trimmed = existing.trim_end();
    let next = if trimmed.is_empty() {
        block.to_string()
    } else {
        format!("{trimmed}\n\n{block}")
    };
    std::fs::write(path, next)
}

pub fn install_mcp_configs_selective(include_all: bool) -> std::io::Result<Vec<PathBuf>> {
    let home = home_dir();
    let mut updated = Vec::new();
    let json_targets = [
        (home.join(".cursor"), home.join(".cursor").join("mcp.json")),
        (home.join(".claude"), home.join(".claude.json")),
        (
            home.join(".gemini").join("antigravity"),
            home.join(".gemini").join("antigravity").join("mcp_config.json"),
        ),
    ];
    for (dir, cfg) in json_targets {
        if include_all || dir.exists() {
            upsert_mcp_json(&cfg)?;
            updated.push(cfg);
        }
    }
    if include_all || home.join(".codex").exists() {
        let cfg = home.join(".codex").join("config.toml");
        upsert_codex_mcp_toml(&cfg)?;
        updated.push(cfg);
    }
    Ok(updated)
}

fn write_json_atomic(path: &Path, root: &serde_json::Value) -> std::io::Result<()> {
    let mut formatted = serde_json::to_string_pretty(root)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    formatted.push('\n');
    crate::inbox::write_atomic(path, formatted.as_bytes()).map_err(|e| match e {
        crate::db::DbError::Io(io) => io,
        other => std::io::Error::other(other.to_string()),
    })
}

pub fn install_local_rules(project_root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut updated = Vec::new();
    for (path, agent, has_hook) in [
        (project_root.join("AGENTS.md"), "user", false),
        (project_root.join("CLAUDE.md"), "claude", true),
    ] {
        upsert_rule_file_with_block(&path, &rule_block_for(agent, has_hook))?;
        updated.push(path);
    }
    if project_root.join(".cursor").exists() {
        let mdc = project_root.join(".cursor").join("rules").join("aimem.mdc");
        upsert_rule_file_with_block(&mdc, &rule_block_for("cursor", true))?;
        updated.push(mdc);
    }
    Ok(updated)
}

#[cfg(test)]
fn upsert_rule_file(path: &Path) -> std::io::Result<()> {
    upsert_rule_file_with_block(path, &rule_block_for("user", false))
}

fn upsert_rule_file_with_block(path: &Path, block: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let is_mdc = path.extension().and_then(|e| e.to_str()) == Some("mdc");
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let base = if is_mdc && existing.trim().is_empty() {
        CURSOR_FRONTMATTER.to_string()
    } else {
        existing
    };
    let next = if let (Some(start), Some(end)) = (base.find(START_MARKER), base.find(END_MARKER)) {
        if end >= start {
            let end_idx = end + END_MARKER.len();
            format!("{}{}{}", &base[..start], block, &base[end_idx..])
        } else {
            append_block(&base, block)
        }
    } else {
        append_block(&base, block)
    };

    std::fs::write(path, next)
}

fn append_block(existing: &str, block: &str) -> String {
    let trimmed = existing.trim_end();
    if trimmed.is_empty() {
        format!("{block}\n")
    } else {
        format!("{trimmed}\n\n{block}\n")
    }
}

pub fn ensure_aimem_in_path() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Some(dir) = exe.parent() else {
        return false;
    };
    ensure_dir_in_path(dir)
}

pub fn ensure_dir_in_path(dir: &Path) -> bool {
    #[cfg(target_os = "windows")]
    {
        if !dir.join("aimem.exe").is_file() {
            return false;
        }
        let dir_str = dir.to_string_lossy().to_string();
        let current_path = std::env::var("PATH").unwrap_or_default();
        if current_path
            .split(';')
            .any(|p| p.trim().eq_ignore_ascii_case(&dir_str))
        {
            return true;
        }
        // Read User PATH via reg.exe (much faster than spawning powershell.exe)
        let mut reg_query = std::process::Command::new("reg");
        crate::project::no_window(&mut reg_query);
        let existing_user_path = reg_query
            .args(["query", r"HKCU\Environment", "/v", "Path"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| {
                let text = String::from_utf8_lossy(&o.stdout);
                text.lines()
                    .find(|l| l.contains("REG_"))
                    .and_then(|l| {
                        l.split_once("REG_EXPAND_SZ")
                            .or_else(|| l.split_once("REG_SZ"))
                    })
                    .map(|(_, val)| val.trim().to_string())
            })
            .unwrap_or_default();

        if existing_user_path
            .split(';')
            .any(|p| p.trim().eq_ignore_ascii_case(&dir_str))
        {
            return true;
        }

        let next_path = if existing_user_path.trim().is_empty() {
            dir_str
        } else {
            format!("{};{}", existing_user_path.trim_end_matches(';'), dir_str)
        };
        let mut reg_add = std::process::Command::new("reg");
        crate::project::no_window(&mut reg_add);
        let status = reg_add
            .args([
                "add",
                r"HKCU\Environment",
                "/v",
                "Path",
                "/t",
                "REG_EXPAND_SZ",
                "/d",
                &next_path,
                "/f",
            ])
            .status();
        status.map(|s| s.success()).unwrap_or(false)
    }
    #[cfg(not(target_os = "windows"))]
    {
        if !dir.join("aimem").is_file() {
            return false;
        }
        let dir_str = dir.to_string_lossy().to_string();
        let current_path = std::env::var("PATH").unwrap_or_default();
        if current_path.split(':').any(|p| p.trim() == dir_str) {
            return true;
        }
        let home = home_dir();
        let export_line = format!("export PATH=\"{dir_str}:$PATH\"");
        let candidates = [
            home.join(".bashrc"),
            home.join(".zshrc"),
            home.join(".profile"),
        ];
        let mut targets: Vec<PathBuf> = candidates.into_iter().filter(|p| p.is_file()).collect();
        if targets.is_empty() {
            targets.push(home.join(".profile"));
        }
        let mut ok = true;
        for profile in targets {
            let existing = std::fs::read_to_string(&profile).unwrap_or_default();
            if existing.contains(&dir_str) {
                continue;
            }
            let trimmed = existing.trim_end();
            let next = if trimmed.is_empty() {
                format!("# AI Memory CLI\n{export_line}\n")
            } else {
                format!("{trimmed}\n\n# AI Memory CLI\n{export_line}\n")
            };
            if std::fs::write(&profile, next).is_err() {
                ok = false;
            }
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsert_rule_file_preserves_user_content_and_is_idempotent() {
        let dir = std::env::temp_dir().join(format!("aimem_rules_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("CLAUDE.md");

        std::fs::write(&file, "# My Rules\nKeep it simple.\n").unwrap();
        upsert_rule_file(&file).unwrap();
        let first = std::fs::read_to_string(&file).unwrap();
        assert!(first.contains("# My Rules\nKeep it simple."));
        assert!(first.contains(START_MARKER));
        assert!(first.contains(END_MARKER));

        // Second run must not duplicate the block
        upsert_rule_file(&file).unwrap();
        let second = std::fs::read_to_string(&file).unwrap();
        assert_eq!(first, second);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cursor_mdc_gets_frontmatter_and_is_idempotent() {
        let dir = std::env::temp_dir().join(format!("aimem_mdc_test_{}", uuid::Uuid::new_v4()));
        let file = dir.join("rules").join("aimem.mdc");

        upsert_rule_file(&file).unwrap();
        let first = std::fs::read_to_string(&file).unwrap();
        assert!(first.starts_with("---\ndescription:"));
        assert!(first.contains("alwaysApply: true"));
        assert!(first.contains(START_MARKER));

        upsert_rule_file(&file).unwrap();
        let second = std::fs::read_to_string(&file).unwrap();
        assert_eq!(first, second);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn upsert_claude_settings_is_idempotent_and_preserves_existing() {
        let dir = std::env::temp_dir().join(format!("aimem_claude_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");

        std::fs::write(
            &file,
            r#"{"permissions":{"allow":["Bash(find:*)"]},"theme":"dark"}"#,
        )
        .unwrap();

        upsert_claude_settings(&file).unwrap();
        let first = std::fs::read_to_string(&file).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&first).unwrap();
        assert_eq!(parsed["theme"], "dark");
        let allow = parsed["permissions"]["allow"].as_array().unwrap();
        assert!(allow.iter().any(|v| v == "Bash(find:*)"));
        assert!(allow.iter().any(|v| v == "Bash(aimem *)"));
        assert_eq!(parsed["hooks"]["SessionStart"].as_array().unwrap().len(), 1);
        assert_eq!(parsed["hooks"]["UserPromptSubmit"].as_array().unwrap().len(), 1);

        upsert_claude_settings(&file).unwrap();
        let second = std::fs::read_to_string(&file).unwrap();
        assert_eq!(first, second);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn upsert_mcp_configs_are_idempotent_and_preserve_siblings() {
        let dir = std::env::temp_dir().join(format!("aimem_mcp_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let json_path = dir.join("mcp.json");
        std::fs::write(
            &json_path,
            r#"{"mcpServers":{"other":{"command":"node","args":["s.js"]}},"custom":true}"#,
        )
        .unwrap();
        upsert_mcp_json(&json_path).unwrap();
        let first = std::fs::read_to_string(&json_path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&first).unwrap();
        assert_eq!(parsed["custom"], true);
        assert_eq!(parsed["mcpServers"]["other"]["command"], "node");
        assert_eq!(parsed["mcpServers"]["aimem"]["command"], "aimem");
        upsert_mcp_json(&json_path).unwrap();
        assert_eq!(first, std::fs::read_to_string(&json_path).unwrap());

        let toml_path = dir.join("config.toml");
        std::fs::write(&toml_path, "model = \"o3\"\n").unwrap();
        upsert_codex_mcp_toml(&toml_path).unwrap();
        let first_toml = std::fs::read_to_string(&toml_path).unwrap();
        assert!(first_toml.contains("model = \"o3\""));
        assert!(first_toml.contains("[mcp_servers.aimem]"));
        upsert_codex_mcp_toml(&toml_path).unwrap();
        assert_eq!(first_toml, std::fs::read_to_string(&toml_path).unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
