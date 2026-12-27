# AI Memory (`aimem`)

Lean, local-first cross-agent memory for AI coding tools (**Antigravity, Claude Code, Codex, Cursor, Gemini CLI**) built on **SQLite + FTS5**, a stdio **MCP server** (`aimem mcp`), a compact **CLI**, and optional **Google Drive sync** (`drive.appdata`).

> **Note:** The previous full platform (Tauri 2 desktop app, web UI, Tree-sitter code graph, ONNX semantic vectors, background daemon, benchmarks, regression watches, and handoffs) is preserved on branch [`archive/full`](../../tree/archive/full). `main` focuses exclusively on fast, low-maintenance shared memory.

## Features
- **Single local SQLite + FTS5 database** (`memory.db`, schema `user_version = 4`, WAL mode) with stemming, OR relaxation, typo tolerance, and LIKE fallback.
- **Stdio MCP Server (`aimem mcp`)** exposing 9 memory tools with session read deduplication:
  - `aimem_context`, `aimem_search`, `aimem_add`, `aimem_edit`, `aimem_resolve`, `aimem_list`, `aimem_show`, `aimem_delete`, `aimem_sync`
- **Google Drive Sync** (`aimem auth` / `aimem sync` / `aimem_sync`) — encrypted-at-rest-compatible snapshot merge across machines using `drive.appdata`.
- **Automatic project detection** by normalized Git remote (global preferences + per-project facts).
- **Agent setup & hooks** (`aimem setup`, `aimem install-rules`, `aimem hook <platform>`, `aimem doctor`) — updates only the `<!-- AI-MEMORY-START --> ... <!-- AI-MEMORY-END -->` block and registers `aimem mcp` without touching sibling MCP servers.
- **Read-only mirror & inbox fallback** (`aimem inbox setup|status|import`) for sandboxed agents.

## Build & Install
```powershell
cargo build --release --workspace
.\target\release\aimem.exe setup
```

## Quick CLI Reference
```powershell
aimem context [--query "..."] [--mode compact|index|full|smart] [--max-chars N]
aimem search "<query>" [--project-only] [--kind K] [--limit N]
aimem add "<fact>" [--kind decision|arch|bug|note|pref] [--global] [--supersedes <id>] [--pin]
aimem edit <id> --content "<updated>"
aimem resolve <id>
aimem archive <id>
aimem rm <id>
aimem list [--projects] [--limit N]
aimem show <id>
aimem merge <target> <src...>
aimem consolidate
aimem auth && aimem sync
aimem doctor [--fix]
aimem mcp
```

## Development
```powershell
cargo clippy --workspace --all-targets -- -W clippy::all -D warnings
cargo test --workspace
```

## License
MIT
