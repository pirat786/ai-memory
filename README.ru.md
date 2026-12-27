# AI Memory (`aimem`)

Лёгкая локальная кросс-агентная память для ИИ-инструментов (**Antigravity, Claude Code, Codex, Cursor, Gemini CLI**) на базе **SQLite + FTS5**, stdio **MCP-сервера** (`aimem mcp`), компактного **CLI** и синхронизации через **Google Drive** (`drive.appdata`).

> **Примечание:** Полная предыдущая версия (десктопное приложение Tauri 2, веб-UI, граф кода Tree-sitter, ONNX-вектора, фоновый демон, бенчмарки, трекинг регрессий и handoff) сохранена в ветке [`archive/full`](../../tree/archive/full). Ветка `main` сфокусирована только на быстрой и простой единой памяти.

## Возможности
- **Единая локальная БД SQLite + FTS5** (`memory.db`, схема `user_version = 4`, WAL) со стеммингом, OR-ослаблением, устойчивостью к опечаткам и LIKE-фоллбеком.
- **Stdio MCP-сервер (`aimem mcp`)** с 9 инструментами памяти и дедупликацией повторных чтений в сессии:
  - `aimem_context`, `aimem_search`, `aimem_add`, `aimem_edit`, `aimem_resolve`, `aimem_list`, `aimem_show`, `aimem_delete`, `aimem_sync`
- **Синхронизация через Google Drive** (`aimem auth` / `aimem sync` / `aimem_sync`) — слияние снимков между ПК через `drive.appdata`.
- **Автоопределение проекта** по нормализованному Git remote (глобальные предпочтения + факты проекта).
- **Настройка агентов и хуков** (`aimem setup`, `aimem install-rules`, `aimem hook <platform>`, `aimem doctor`) — обновляет только блок `<!-- AI-MEMORY-START --> ... <!-- AI-MEMORY-END -->` и регистрирует `aimem mcp`, не трогая другие MCP-серверы.
- **Read-only зеркало и inbox** (`aimem inbox setup|status|import`) для агентов в песочнице.

## Сборка и установка
```powershell
cargo build --release --workspace
.\target\release\aimem.exe setup
```

## Основные команды CLI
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
aimem auth; aimem sync
aimem doctor [--fix]
aimem mcp
```

## Разработка
```powershell
cargo clippy --workspace --all-targets -- -W clippy::all -D warnings
cargo test --workspace
```

## Лицензия
MIT
