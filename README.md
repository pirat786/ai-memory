# AI Memory (`aimem`)

[Русская версия](README.ru.md)

Lean, local-first cross-agent memory for AI coding tools (**Antigravity, Claude Code, Codex, Cursor, Gemini CLI**) built on **SQLite + FTS5**, a stdio **MCP server** (`aimem mcp`), a compact **CLI**, and optional **Google Drive sync** (`drive.appdata`).

> **Note:** The previous full platform (Tauri 2 desktop app, web UI, Tree-sitter code graph, ONNX semantic vectors, background daemon, benchmarks, regression watches, and handoffs) is preserved on branch [`archive/full`](../../tree/archive/full). `main` focuses exclusively on fast, low-maintenance shared memory.

## Features
- **Single local SQLite + FTS5 database** (`memory.db`, schema `user_version = 4`, WAL mode) with stemming, OR relaxation, typo tolerance, and LIKE fallback.
- **Stdio MCP server (`aimem mcp`)** exposing 9 memory tools with session read deduplication (invalidated automatically on any write).
- **Google Drive sync** (`aimem auth` / `aimem sync` / `aimem_sync`) — snapshot merge across machines using `drive.appdata`.
- **Automatic project detection** by normalized Git remote (global preferences + per-project facts).
- **Agent setup & hooks** (`aimem setup`, `aimem install-rules`, `aimem hook <platform>`, `aimem doctor`) — updates only the `<!-- AI-MEMORY-START --> ... <!-- AI-MEMORY-END -->` block and registers `aimem mcp` without touching sibling MCP servers.
- **Read-only mirror & inbox fallback** (`aimem inbox setup|status|import`) for sandboxed agents.

## Installation

### Prerequisites
- Building from source requires **Rust / Cargo** (edition 2021+). No GUI, Tauri, Tree-sitter, or ONNX dependencies are needed.
- On Windows, the default `aimem setup` installs to `%LOCALAPPDATA%\ai-memory\bin\aimem.exe`. On macOS/Linux, `scripts/install.sh` installs to `~/.local/bin/aimem` (override with `AIMEM_BIN_DIR`).

### Windows (PowerShell)

**One-command automatic install** (run from any folder, no `git clone` needed):
```powershell
# Download latest GitHub Release binary and run setup automatically (recommended)
irm https://raw.githubusercontent.com/pirat786/ai-memory/main/scripts/install.ps1 | iex

# Or automatically clone, build from source, and run setup
$env:AIMEM_FROM_SOURCE = "1"; irm https://raw.githubusercontent.com/pirat786/ai-memory/main/scripts/install.ps1 | iex
```

**From a cloned repository:**
```powershell
git clone https://github.com/pirat786/ai-memory.git
cd ai-memory

# Build from source and run setup
.\scripts\install.ps1 -FromSource

# Or download the latest GitHub Release binary and run setup
.\scripts\install.ps1
```

Or build and run setup manually:
```powershell
cargo build --release --workspace
.\target\release\aimem.exe setup
```

### macOS / Linux

**One-command automatic install** (run from any folder, no `git clone` needed):
```bash
# Download latest GitHub Release binary and run setup automatically (Linux; macOS builds from source)
curl -fsSL https://raw.githubusercontent.com/pirat786/ai-memory/main/scripts/install.sh | bash

# Or automatically clone, build from source, and run setup
curl -fsSL https://raw.githubusercontent.com/pirat786/ai-memory/main/scripts/install.sh | AIMEM_FROM_SOURCE=1 bash
```

**From a cloned repository:**
```bash
git clone https://github.com/pirat786/ai-memory.git
cd ai-memory

# Build from source and run setup
./scripts/install.sh --from-source

# Or download the latest GitHub Release binary and run setup
./scripts/install.sh
```

Or build and run setup manually:
```bash
cargo build --release --workspace
./target/release/aimem setup
```

### What `aimem setup` configures
1. Copies `aimem` to a stable binary directory and adds it to your user `PATH` (`%LOCALAPPDATA%\ai-memory\bin` on Windows, `~/.local/bin` on macOS/Linux).
2. Initializes `memory.db` (if missing) while keeping existing `user_version = 4` databases intact.
3. Updates global **MCP-first** agent rules and hooks for detected tools (only inside `<!-- AI-MEMORY-START --> ... <!-- AI-MEMORY-END -->`):
   - Antigravity: `~/.gemini/antigravity/AGENTS.md`
   - Gemini CLI: `~/.gemini/GEMINI.md` and hooks in `~/.gemini/settings.json`
   - Claude Code: `~/.claude/CLAUDE.md` and permissions/hooks in `~/.claude/settings.json`
   - Codex: `~/.codex/AGENTS.md` and `~/.codex/rules/default.rules`
   - Cursor: `~/.cursor/rules/aimem.mdc` and `~/.cursor/hooks.json`
4. Registers `aimem mcp` in detected agent MCP configs (preserving all existing MCP servers):
   - Antigravity: `~/.gemini/config/mcp_config.json` (or legacy `~/.gemini/antigravity/mcp_config.json` if `~/.gemini/config` does not exist)
   - Cursor: `~/.cursor/mcp.json`
   - Claude Code: `~/.claude.json`
   - Codex: `~/.codex/config.toml`

Optional flags for `aimem setup`:
- `--all-rules` — write rule and MCP config files even for agents whose config directories do not exist yet.
- `--no-mcp` — skip registering `aimem` in MCP configuration files.

### Post-install verification
1. Open a new shell so updated `PATH` takes effect.
2. Reload/restart Antigravity (or Cursor / Claude Code / Codex) so it picks up the newly registered `aimem` MCP server.
3. Verify the installation:
   ```powershell
   aimem --version
   aimem doctor
   aimem status
   ```

## Manual MCP Configuration

If you prefer configuring MCP manually (or used `--no-mcp`):

**JSON configs** (Antigravity `~/.gemini/config/mcp_config.json`, Cursor `~/.cursor/mcp.json`, Claude Code `~/.claude.json`):
```json
{
  "mcpServers": {
    "aimem": {
      "command": "aimem",
      "args": ["mcp"]
    }
  }
}
```

**Codex** (`~/.codex/config.toml`):
```toml
[mcp_servers.aimem]
command = "aimem"
args = ["mcp"]
```

### MCP Tools (9)

| Tool | Purpose |
|---|---|
| `aimem_context` | Load compact global + project memory context (`query`, `mode`, `kind`, `tag`, `max_chars`, `cwd`, `force`) |
| `aimem_search` | Hybrid lexical search with FTS5, stemming, OR relaxation, typo tolerance, and LIKE fallback |
| `aimem_add` | Save a durable fact (`content`, `kind`, `tags`, `global`, `supersedes`, `pin`, `importance`, `expires`, `scope`, `agent`, `cwd`) |
| `aimem_edit` | Update an existing memory entry by ID or prefix (`id`, `content`, `kind`, `tags`) |
| `aimem_resolve` | Mark a bug/issue as resolved (`status:resolved`) |
| `aimem_list` | List projects (`projects: true`) or recent memories |
| `aimem_show` | Show full details of a memory entry by ID or prefix |
| `aimem_delete` | Soft-delete a memory entry by ID or prefix |
| `aimem_sync` | Synchronize local `memory.db` with Google Drive |

## Google Drive Sync

Sign in with one command — your browser opens automatically, and initial sync runs right after login:

```powershell
aimem auth           # opens browser -> sign in with Google -> syncs automatically
aimem sync           # sync anytime (or MCP tool aimem_sync)
aimem auth --logout  # clear saved Google Drive tokens
```

Prebuilt GitHub Release binaries (installed via `.\scripts\install.ps1` / `./scripts/install.sh`) already include the Google OAuth client, so `aimem auth` works with zero flags.

> **Building from source?** Put your Google OAuth Desktop JSON in gitignored `secrets/google_oauth.json` before `cargo build --release` (or pass `AIMEM_GOOGLE_CLIENT_ID` / `AIMEM_GOOGLE_CLIENT_SECRET`), or run `aimem auth --credentials <path/to/client_secret.json>` once. Use `--no-sync` to skip the initial sync after login.

## Sandboxed Agents (Inbox & Mirror)

For agents running in a sandbox without write access to SQLite:

```powershell
# Inside a project repo: create a private read-only mirror and enable queued writes
aimem inbox setup [--directory <ABSOLUTE_DIR>]

# Check inbox status and pending queued files
aimem inbox status

# Import queued entries into SQLite and refresh the mirror
aimem inbox import
```

## Quick CLI Reference

```powershell
aimem context [--query "..."] [--mode compact|index|full|smart] [--max-chars N]
aimem search "<query>" [--project-only] [--kind K] [--tag T] [--include-inactive] [--limit N]
aimem add "<fact>" [--kind decision|arch|bug|note|pref] [--global] [--supersedes <id>] [--pin] [--stdin]
aimem edit <id> --content "<updated>" [--kind K] [--tags T] [--stdin]
aimem resolve <id>
aimem archive <id>
aimem rm <id>
aimem list [--projects] [--project ID] [--limit N]
aimem show <id> [--json]
aimem merge <target> <src...> [--delete-sources]
aimem consolidate [--project ID] [--json]
aimem project-summary [--set "..."]
aimem import [--projects-dir <DIR>]
aimem alias [--set key=value | --rm key]
aimem link <source> <target> [--apply]
aimem unlink <source>
aimem install-rules [--local] [--all]
aimem doctor [--fix]
aimem health
aimem status
aimem mcp
```

## Data Paths & Maintenance

Default data directory (override with `AIMEM_DATA_DIR`):
- **Windows:** `%APPDATA%\ai-memory\` (`memory.db`, `config.json`)
- **macOS / Linux:** `$XDG_DATA_HOME/ai-memory/` or `~/.ai-memory/`

Maintenance commands:
```powershell
aimem doctor --fix     # Re-apply rules, hooks, MCP configs, and PATH
aimem backup           # Create a verified SQLite backup
aimem compact          # Scrub tombstones, rebuild/optimize FTS5, and VACUUM
aimem gc --days 90     # Scrub deleted payloads older than N days (sync markers preserved)
```

## Development

```powershell
cargo clippy --workspace --all-targets -- -W clippy::all -D warnings
cargo test --workspace
cargo build --release --workspace
```

## License
MIT
