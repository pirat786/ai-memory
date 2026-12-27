# AI Memory (`aimem` + Tauri Desktop)

**English** · [Русский](README.ru.md)

Unified local-first memory for AI coding agents (**Antigravity**, **Claude Code**, **Codex**, **Cursor**, **Gemini CLI**) without MCP — powered by a shared SQLite + FTS5 database, a **Tauri 2** desktop app (window + system tray + auto-updater + background sync), and cross-machine synchronization via **Google Drive (`drive.appdata`)**.

## Features

- **No MCP required:** Local agents interact via the fast `aimem` CLI (`aimem context`, `aimem add`, `aimem search`).
- **Smart project detection:** Automatically identifies projects by normalized `git remote origin` (matching HTTPS and SSH remotes identically), so the same repo on different PCs shares the same memory.
- **Full-text search (SQLite FTS5):** Instant search across architectural decisions, bug fixes, notes, and global preferences.
- **Tauri 2 Desktop App (`ai-memory.exe`):** Native window, system tray, automatic `PATH` & agent rules setup on launch, background sync every 5 minutes, and one-click auto-updates from GitHub Releases.
- **Universal Importer:** Imports existing memories from `~/.claude`, `~/.gemini`, `~/.codex`, `~/.cursor`, and project `README.md` / `CLAUDE.md` / `AGENTS.md` / `docs/ARCHITECTURE.md` files.
- **Google Drive Sync (`drive.appdata`):** Last-write-wins merge per memory UUID (`updated_at` and soft-delete tombstones).

## Project Structure

- `crates/aimem-core` — shared core: SQLite + FTS5, Git project detection, Google Drive sync, rule installer, universal importer.
- `crates/aimem-cli` — fast `aimem` CLI for AI agents and terminal use.
- `app/` — Tauri 2 desktop application (`ai-memory`) with system tray and auto-updater.
- `ui/` — desktop frontend (`index.html`).
- `docs/` — GitHub Pages landing page, Privacy Policy, and Terms of Service.

## Quick Install (CLI-only, no GUI)

Install only `aimem` CLI, configure `PATH`, initialize SQLite, and wire agent rules/hooks automatically (without Tauri/WebKit/GTK dependencies):

**Linux / macOS:**
```bash
curl -fsSL https://raw.githubusercontent.com/pirat786/ai-memory/main/scripts/install.sh | bash
```

**Windows (PowerShell):**
```powershell
irm https://raw.githubusercontent.com/pirat786/ai-memory/main/scripts/install.ps1 | iex
```

**From a local checkout (CLI-only):**
```bash
# Linux / macOS
bash scripts/install.sh --from-source
```
```powershell
# Windows
.\scripts\install.ps1 -FromSource
```
Or manually: `cargo build --release -p aimem-cli` and then `target/release/aimem setup`.

## Build from Source

```powershell
cargo test --workspace
cargo build --release --workspace
```

Built binaries:
- `target/release/aimem.exe` — CLI for AI agents.
- `target/release/ai-memory.exe` — desktop app with system tray.

## Quick Start

1. Launch `ai-memory.exe` — it automatically adds `aimem.exe` to your User `PATH`, configures global rules for Claude Code / Antigravity / Codex, and imports existing local memories on first run.
2. Click **Connect Google** in the app (or run `aimem auth`) to enable cross-PC sync via Google Drive.
3. Use `aimem` from any terminal or let your AI agents use it automatically:
   ```powershell
   aimem context
   aimem add "Use SQLite WAL + FTS5" --kind arch --tags "sqlite,db" --agent antigravity
   aimem search "FTS5"
   ```


## Task and verification workflow

```sh
aimem task "search files" --budget 3000 --tokens
aimem context --budget 1000 --tokens
aimem tokens "hello world"
aimem code verify
aimem code status
aimem code diff-impact --base main
aimem code tests --changed --base main
aimem code broken-refs --base main
aimem code outline crates/aimem-core/src/graph/inspect.rs
aimem code outline --min-lines 120 --limit 15
aimem code search "batch_search" "read_slices" --mode count
aimem code search "TODO" --glob "*.rs,*.py" --exclude "*test*"
aimem code slice "crates/aimem-core/src/text.rs:1-40,80-100" --session s1
aimem code pack render_task --budget 1200
aimem code check-diff
aimem code duplicates --tier all --limit 25
aimem code duplicates --tier ast --limit 20
aimem code duplicates --tier near --threshold 0.72
aimem code duplicates --tier drift
aimem code hotspots
aimem code unused
aimem checks run --affected --base main --jobs 2
aimem checks run --all
aimem checks failures
aimem checks history --limit 5
aimem release readiness --base main
aimem memory audit --days 90
aimem memory link-test BUG_ID tests/test_search.py
aimem memory feedback MEMORY_ID --agent codex --helpful
aimem memory stats
aimem inbox setup
```

- Task search ranks source text, paths, symbols, Python imports and call sites locally. Optional user aliases apply across projects.
- For local multilingual retrieval run `python scripts/install_semantic.py` from the repository root (Python 3.9+, one-time 531 MB [model](https://huggingface.co/minishlab/potion-multilingual-128M) and tokenizer download with SHA-256 verification). Restart long-running processes. Queries run offline. The first run builds a checksummed vocabulary cache (`tokenizer.aimem-v1`) next to the tokenizer. It contains no queries or project data. Read-only installations build the table in memory.
- `task` compares the query with paths and symbol names, `context --query` reranks memories, and `search` adds up to five semantic results after lexical hits. SQLite considers the most recent 10,000 memories per search scope for semantic retrieval. Static embeddings use simplified Unigram segmentation. Quality varies with language and identifier clarity.
- Point `AIMEM_MODEL_DIR` to a directory containing `model.safetensors` and `tokenizer.json`, or set it to `off` for lexical-only retrieval. Missing files also select lexical search. Compare builds with `python scripts/benchmark_multilingual.py BEFORE AFTER MODEL_DIR`.
- Text budgets count ordinary `o200k_base` tokens including headings and line breaks. Defaults are 3000 for `task` and 1300 for compact `context`. Use `--budget N` to override. Explicit `--max-chars`, index and full modes disable the default token ceiling. JSON context remains uncut. Add `--tokens` for the count on stderr, or use `aimem tokens` on stdin or a text argument. Counts exclude chat protocol overhead.
- Verification compares HEAD, paths, sizes and timestamps. Use `code index --rebuild` after restoring timestamps. Base comparisons include local edits plus changes since the merge base.
- References, affected tests, unused code, age and opposite statements are review hints. Duplicate detection runs in 4 tiers from the SQLite `fn_bodies` cache populated during indexing: exact byte-identical bodies (`[exact]`), parameterized Type-2 AST clones (`[ast-clone]`), Type-3 near-clones via inverted 5-shingle Jaccard similarity (`[near-clone XX%]`, default `--threshold 0.72`), and duplicated non-generic helper names across files (`[helper-drift]`). Hotspots combine the last 100 commits with caller counts.
- `code search` uses a pure-Rust `.gitignore`-aware walker (no `git ls-files` spawn) across source, config, doc, and markup files (`.toml`, `.json`, `.md`, `.html`, `.css`, `.yaml`, `.sql`, `.sh`, `.ps1`, etc.), excluding lockfiles, `secrets/`, and ignored directories. `code slice` enforces root/secret guards and range-scoped session deduplication so rereading the same unchanged slice returns a short marker while reading another line range of the same file works normally.
- Run checks only in trusted checkouts. The runner executes discovered Cargo, npm, pytest, Ruff and uv suites at the root and one level below. Affected runs select suites by path and linked tests. Local reports include error excerpts. Readiness requires a clean checkout, fresh graph, no flagged references and a successful full run for the same state. It never deploys or checks remote CI.
- Audits report possible renames without rewriting facts. Test paths are tagged on bugs. Helpful and unhelpful votes stay local. Inbox setup allows queued writes for this project and exports all active memories. Use a private, agent-accessible directory outside the repository, optionally specified by absolute `--directory`.

## Agent inbox for restricted workspaces

1. Create an inbox folder that the agents can write to. Use a dedicated folder rather than your SQLite or Google credentials directory.
2. In the desktop app, open **Settings → Agent memory inbox**, enter the absolute folder path and list the project IDs you want to accept. Run `aimem status` from the project root with regular access to see the ID, for example `local/my-project`.
3. Every agent can keep using `aimem add` with its own `--agent` value. When SQLite cannot be opened or written because of access restrictions, the CLI writes a project-scoped request to the inbox and prints `Queued`. If the desktop settings are unavailable to an agent, pass `--inbox <directory>` or set `AIMEM_INBOX_DIR` for that agent.

```powershell
aimem add "Validate build inputs" --kind decision --agent cursor
aimem add "Document the resulting file format" --kind arch --agent claude --queue --inbox "C:\Projects\aimem-inbox"
```

The desktop app imports approved projects every five seconds while running, including in the tray. Use **Import saved inbox now** to see how many requests were imported, skipped, or invalid. Requests remain on disk while the app is closed. Import is idempotent. The inbox accepts project memories only. Global preferences still require direct database access. `aimem context` and `aimem search` still read from SQLite.

## Optional MCP Server (`aimem mcp`)

CLI-only usage requires no MCP server. Agents that prefer stdio JSON-RPC 2.0 MCP tools can run `aimem mcp`, which shares the same core, SQLite caches, daemon path, and session read deduplication:

- **Memory & handoffs:** `aimem_context`, `aimem_task`, `aimem_search`, `aimem_add`, `aimem_handoff`, `aimem_memory_utility`, `aimem_session_read`.
- **Code inspection & graph:** `aimem_code_outline`, `aimem_code_search` (up to 20 queries in one pass with `glob`/`exclude`), `aimem_code_slice` (range-scoped session dedup), `aimem_code_pack` (Multi-LOD edit capsule), `aimem_code_check_diff` (zero-LSP broken refs, arity mismatches, and clone drift), `aimem_code_duplicates` (`tier`: `all|exact|ast|near|drift`, `threshold`), `aimem_code_brief`, `aimem_code_architecture`, `aimem_code_trace`, `aimem_code_impact`, `aimem_code_explain`.
- **Checks & release:** `aimem_checks_diagnose`, `aimem_checks_regressions`, `aimem_release_readiness`.

## Optional Background Daemon (`aimem daemon`)

The background daemon does **not** auto-start and is **not** required for everyday single-agent CLI or MCP usage: standalone CLI commands run directly against SQLite caches (single-digit ms for `slice`/`outline`, ~200–350 ms for cold `search`/`pack`/`task`), and `aimem mcp` already stays warm for the duration of a session.

Start it manually when working on large repositories (500+ files), running multiple concurrent agents sharing one warm RAM cache (`o200k_base` tokenizer, embeddings, 256-entry LRU), or wanting automatic 2-second background reindexing and `memory_links` verification:

```sh
aimem daemon start
aimem daemon status
aimem daemon stop
```

The daemon automatically exits after an idle timeout. Set `AIMEM_NO_DAEMON=1` to bypass a running daemon for any CLI command.

## Automated Releases (GitHub Actions)

The workflow in [.github/workflows/release.yml](.github/workflows/release.yml) builds, signs, and publishes the NSIS installer, `aimem.exe`, and `latest.json` updater manifest whenever `app/tauri.conf.json` version changes on `main`.

Required GitHub repository settings (**Settings → Secrets and variables → Actions**):
- Variables: `AIMEM_GOOGLE_CLIENT_ID`, `TAURI_SIGNING_PUBLIC_KEY`
- Secrets: `AIMEM_GOOGLE_CLIENT_SECRET`, `TAURI_SIGNING_PRIVATE_KEY` (and optional `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`)

## What's new in 0.9.0

- **Built-in native Rust `tree-sitter` parser:** 12 grammars (`Rust`, `Python`, `TypeScript/TSX`, `JavaScript/JSX`, `Go`, `C/C++`, `Java`, `C#`, `Ruby`, `PHP`, plus `<script>` extraction for `.vue`/`.svelte`) — no Node.js, npm, Docker, MCP, or Spanner server required. Optional `@google-cloud/spannercg` remains as fallback for `Swift`, `Kotlin`, `Dart`, `Scala`, and `Lua`.
- **Global Project Tree & Architecture Overview UI:** 2-pane interactive folder → file → symbol tree with incoming/outgoing call counts, module cards, cross-module links, most connected hubs, file overview, and auto-refresh on window focus.
- **Agent-focused code graph commands & accuracy:** `aimem code tree`, `aimem code brief <file|symbol>` (single-shot dossier with defs, callers/callees, impact, affected tests, and linked memories), `aimem code diff-impact`, language-aware cross-module edges, generic builtin noise filtering, and top-level `export const` / API object / Python singleton indexing.
- **Auto-index, `tree_cache`, non-Git support & hooks:** automatic indexing on first `aimem code ...` / `aimem doctor` call (and detached background indexing on `SessionStart`), safe recursive file walking for non-Git folders, synchronous refresh on Git `HEAD` switches, SQLite `tree_cache` (`meta.updated`-keyed), `Code Map` & `Code Hints` in `aimem hook`, and `aimem doctor --fix`.
- **Reliable Desktop Auto-Updater:** checks every 30 minutes in the background, on tray reopen (15-minute cooldown), via the tray menu **Check for updates**, and via **Settings → Check for updates**, with an always-visible update button in the top tab bar and startup-race protection.

### Reproducible Rust retrieval A/B test

Run from the repository root with Node.js and ripgrep on PATH. The fixture supplies search roots, queries, unique definition names and reviewed call-site anchors. The benchmark uses your current memory store, index and running daemon. Start a fresh daemon to separate initial requests from cache hits. It reports wall time and o200k_base output tokens, excluding model reasoning and tool overhead. Plain callers output lists sites only. JSON retains linked memories. Focused task queries shorten supporting sections automatically. Use --full for expanded sections or --code-only for definitions.

```sh
aimem benchmark --ab scripts/ab-suite.json --runs 4 --out target/ab-auto.json
aimem benchmark --ab scripts/ab-suite.json --runs 4 --code-only --out target/ab-code.json
```

### Token & latency benchmarks (with vs. without `aimem`)

Measured on Windows on a **1,491-file** Python + TypeScript/TSX repository (11,858 symbols, 90,227 call sites). Timings are medians of 5–7 runs after 1 warm-up; token estimates use `chars/4` applied identically to baseline and `aimem` outputs.

| Scenario | Without `aimem` | With `aimem 0.9.0` | Token savings | `aimem` latency |
|---|---:|---:|---:|---:|
| Architecture overview (`git ls-files` vs `code tree`) | 21,198 tok | **366 tok** | **−98.3% (58×)** | 81.7 ms |
| Session startup (`git ls-files` vs `hook SessionStart` = memory + `Code Map`) | 21,198 tok | **1,589 tok** | **−92.5% (13×)** | 82.9 ms |
| Python parser class (`git grep` + file vs `code brief` / `context --code --limit 0`) | 6,549 tok | **675 / 181 tok** | **−89.7% / −97.2%** | 92.6 / 23.1 ms |
| TypeScript React hook (`git grep` + file vs `code brief` / `context --code --limit 0`) | 10,248 tok | **1,001 / 361 tok** | **−90.2% / −96.5%** | 95.0 / 25.3 ms |
| Shared TypeScript helper (`git grep` + file vs `code brief` / `context --code --limit 0`) | 8,045 tok | **792 / 214 tok** | **−90.2% / −97.3%** | 92.5 / 25.5 ms |
| Python DB session class (`git grep` + file vs `code brief` / `context --code --limit 0`) | 12,911 tok | **750 / 201 tok** | **−94.2% / −98.4%** | 95.4 / 24.3 ms |
| File dossier — TS API client (file + `git grep` vs `code brief <file>`) | 10,614 tok | **860 tok** | **−91.9% (12.3×)** | 86.7 ms |
| File dossier — Python module (file + `git grep` vs `code brief <file>`) | 6,341 tok | **734 tok** | **−88.4% (8.6×)** | 86.3 ms |
| `UserPromptSubmit` hook (relevant / irrelevant prompt) | — | **~520–540 / 1 tok** (`{}`) | zero noise | ~91 / 82 ms |

- With SQLite `tree_cache`, `aimem code tree` sped up from `428.1 ms` to **`81.7 ms` (5.2× faster)** and `hook SessionStart` from `426.9 ms` to **`82.9 ms` (5.1× faster)** — roughly 60 ms of that is `git status --porcelain` freshness checking on Windows.

### Code inspection & 4-tier duplicate detection benchmarks

Measured on Windows (release CLI) on a **180-file** Rust + Python repository (2,138 symbols, 22,318 call sites, 6.06 MiB graph SQLite):

| Command | Time | Notes |
|---|---:|---|
| `aimem code index` (cold build) | 1,545 ms | Full native `tree-sitter` + `fn_bodies` cache |
| `aimem code index` (incremental no-op) | 83.4 ms | Skips ML encoder, vocab & `tree_cache` rewrite |
| `aimem code outline --min-lines 150` | 18.3 ms | Direct SQLite query on `nodes.end_line` |
| `aimem code outline <file>` | 16.6 ms | File-scoped call counts + line spans |
| `aimem code search` (1 query / 10-query batch) | 38.3 / 42.8 ms | Pure-Rust `.gitignore` walker, single pass |
| `aimem code search --glob "*.json,*.md"` | 19.7 ms | Covers configs, docs, and markup |
| `aimem code slice` (cold / unchanged range dedup) | 35.4 / 12.6 ms | Range-scoped session dedup |
| `aimem code duplicates --tier all / ast / drift` | 154.5 / 88.2 / 84.3 ms | Cached `fn_bodies` (no AST re-parse) |
| `aimem mcp` (5 stdio RPC calls incl. dup + dedup) | 174.2 ms | Single persistent process |

## What's new in 0.7.1

[Spanner Code Graph (SpannerCG)](https://github.com/cloudspannerecosystem/spannercg) inspired the idea of using call relationships to select context for agents. We use the extraction modules from [@google-cloud/spannercg](https://www.npmjs.com/package/@google-cloud/spannercg) to identify symbols and calls. AI Memory provides the per-project SQLite index, CLI queries and interactive graph viewer. Everything runs locally without Docker, MCP or a Spanner server.

### Benchmark on a large Python and TypeScript project

On Windows, we indexed **1,514 files** with 13,583 symbols and 91,943 call sites. The index occupied **14.08 MiB** separately from the memory database. Calls are matched by name, so the call site count can include repeated or ambiguous relationships.

| Command | 0.6.0 ms | 0.7.1 ms | 0.6.0 tokens | 0.7.1 tokens |
|---|---:|---:|---:|---:|
| `aimem context` | 42.1 | 59.9 | 2,941 | 2,331 |
| `aimem context --query <TS> --code` | 337.9 | 67.0 | 2,923 | 772 |
| `aimem context --query <TS> --code --limit 0` | 355.0 | 69.4 | 264 | 206 |
| `aimem context --query <Python> --code --limit 0` | 713.0 | 70.1 | 170 | 151 |

Both versions used the same symbol for each language. Times are medians of seven runs after one warm-up and include CLI startup. Version 0.6.0 parsed code on demand and 0.7.1 used a ready index. Timings exclude initial indexing and model latency. Token counts cover CLI output only, measured with `tiktoken` (`o200k_base`). Actual usage depends on the model and the rest of the prompt.

- Plain `context` returned the same 41 entries about 18 ms slower and saved **610 tokens (21%)** by omitting metadata. `--full` restored the 2,941-token output. SQLite retained the full text.
- The smaller memory budget accounts for some of the savings with `--code`. The two code-only queries with `--limit 0` ran **5.1× and 10.2× faster**.
- `aimem context --max-chars 6000` returned 20 entries and 1,176 tokens. Lowering the budget reduces coverage. Compacting the database file alone saves no prompt tokens.

## Local project graph and disk usage

The Code Graph tab opens with a **Global Project Tree** (folders → files → symbols with incoming/outgoing call counts) and an **Architecture Overview** (modules, cross-module call links, and most connected symbols). Click any file to inspect its symbols, or click any symbol to open its 3-column call diagram. Use `aimem code tree` for a compact module/hub summary, `aimem code brief <file|symbol>` for a single-shot dossier (defs, callers, callees, tests, linked memories), and `aimem code diff-impact` to analyze the blast radius of current Git changes. Existing indexes auto-refresh changed files on query before returning results, including after Git `HEAD` changes, missing indexes auto-build on first `aimem code ...` or `aimem doctor` run (and in the background on `SessionStart`), non-Git local project folders are supported via safe directory walking, a SQLite `tree_cache` keeps `tree` / `SessionStart` fast, and `aimem hook` injects a compact Code Map on `SessionStart` plus exact symbol/file hints when referenced in prompts. The desktop app checks for updates every 30 minutes, on tray reopen, from the tray menu, and via **Settings → Check for updates**, and auto-refreshes an open Code Graph when its index changes externally. Plain `aimem context` omits ID and author labels and suppresses identical entries within the same project, kind and tags. `--full` restores those labels and records. JSON and the underlying memory database are unchanged.

### Built-in parser & optional fallback

- Local code graph indexing uses a **built-in native Rust `tree-sitter` parser** — **no Node.js, npm, Docker, MCP, or Spanner server is required** for Rust, Python, TypeScript/TSX, JavaScript/JSX, Vue, Svelte, Go, C/C++, Java, C#, Ruby, and PHP.
- For Swift, Kotlin, Dart, Scala, or Lua, you can optionally install Node.js and `@google-cloud/spannercg` globally (`npm install -g @google-cloud/spannercg`) with the global npm directory on `PATH` as a fallback.

```powershell
aimem code index
aimem code tree
aimem code brief crates/aimem-core/src/graph/query.rs
aimem code diff-impact
aimem code find Component
aimem code callers get_logger --limit 6
aimem code callees setAppUnsavedChanges
aimem code impact getAppTimeZone
aimem code tests getAppTimeZone
aimem code status
aimem code storage
aimem context --query "sync_with_drive" --code --limit 0
aimem context --query "authenticate" --code --repo owner/repo
aimem health
aimem doctor --fix
aimem backup
aimem link local/demo github.com/owner/demo
aimem link local/demo github.com/owner/demo --apply
aimem unlink local/demo
```

Select a project in **Code graph**, enter its absolute Git folder and build the index. The app checks project identity before parsing. Browse definitions, incoming and outgoing calls, file locations and paged results. Click a node to follow it. Name-based matches can mix overloads and miss dynamic calls. Refresh after edits. Incremental refresh compares file size and modification time. Use `aimem code index --rebuild` after restoring files with preserved timestamps.

Each indexed project has a separate local SQLite file in `graphs/`. Source bodies are excluded. Indexes are never sent to Drive or the agent inbox. **Settings → Storage** shows memory, SQLite sidecars, backups and local indexes. The default 256 MiB budget applies to all graph files together (16–8192 MiB). Older refreshed indexes are evicted first. Clearing an index leaves the original files and project memories intact. Space for memory, backups and temporary journals is separate.

The parser uses the built-in native Rust `tree-sitter` grammars for the main languages and optionally falls back to `@google-cloud/spannercg` (tested with 0.1.19) for Swift, Kotlin, Dart, Scala, and Lua. No Docker, MCP, Spanner server or remote indexing is needed. Git enumerates tracked and non-ignored untracked source files. Minified bundles, dependencies and files over 1 MiB are skipped. A first live lookup without an index parses up to 80 matching files, 8 MiB total. If the parser is unavailable Git returns matching paths. `--repo owner/repo` selects a matching local sibling checkout. `context --code` defaults to five records per section and 3,600 characters for text. Use `--limit 0` for code alone. A small offline vocabulary expands Russian memory queries. `impact` and `tests` approximate dependencies up to three levels with bounded traversal.

Pin, set priority (1–5), or change status in the editor. These controls use tags such as `pinned, importance:5, status:resolved`. Resolved, archived, obsolete, expired (`expires:YYYY-MM-DD`, through that UTC date), and superseded (`superseded_by:ID`) entries stay searchable. JSON context returns full selected records without the text budget.

`link` previews a one-way context link. Apply only after confirming project identity. Links are device-local and leave source rows intact. `health` reports counts and potential links. Desktop keeps seven daily and four weekly verified SQLite backups in `backups/` alongside the database. Manual backups are retained. The backups contain private memory data. `gc` scrubs payloads but retains deletion IDs for offline replicas. Older clients may still purge IDs.
