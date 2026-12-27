# AGENTS.md — AI Memory (`aimem`)

## Назначение
Лёгкая единая локальная память для ИИ-агентов (Antigravity, Claude Code, Codex, Cursor, Gemini CLI) на базе SQLite + FTS5, stdio MCP-сервера (`aimem mcp`), базового CLI (`aimem`) и синхронизации через Google Drive (`drive.appdata`).

Полная архивная версия с десктопным приложением Tauri 2, веб-UI, графом кода Tree-sitter, ONNX-векторами, демоном и бенчмарками сохранена в ветке `archive/full`.

## Структура
- `crates/aimem-core` — ядро: SQLite + FTS5 (`db.rs`, `db/`), ранжирование и рендер контекста (`context.rs`), определение проекта по Git remote (`project.rs`), Google Drive sync (`sync.rs`), установщик правил и MCP-конфигов (`rules.rs`), импортёр (`importer.rs`), inbox/mirror (`inbox.rs`).
- `crates/aimem-cli` — CLI `aimem` и stdio MCP-сервер (`mcp.rs`, 9 инструментов памяти), хуки (`hook.rs`), добавление записей (`add.rs`).
- `docs/` — GitHub Pages, Privacy Policy, Terms of Service.
- `secrets/` — локальные OAuth-секреты (в `.gitignore`, **не коммитить**).

## Команды сборки и проверки
```powershell
cargo clippy --workspace --all-targets -- -W clippy::all -D warnings
cargo test --workspace
cargo build --release --workspace
```

## Правила
- `rules.rs` обновляет только блок `<!-- AI-MEMORY-START --> ... <!-- AI-MEMORY-END -->`, сохраняя остальные пользовательские правила в глобальных файлах.
- Не коммитить `secrets/` и любые OAuth-токены.
- Совместимость со схемой `memory.db` (`user_version = 4`) сохраняется; не удалять существующие таблицы пользователя.
