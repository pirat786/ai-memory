# AI Memory (`aimem`)

[English version](README.md)

Лёгкая локальная кросс-агентная память для ИИ-инструментов (**Antigravity, Claude Code, Codex, Cursor, Gemini CLI**) на базе **SQLite + FTS5**, stdio **MCP-сервера** (`aimem mcp`), компактного **CLI** и синхронизации через **Google Drive** (`drive.appdata`).

> **Примечание:** Полная предыдущая версия (десктопное приложение Tauri 2, веб-UI, граф кода Tree-sitter, ONNX-вектора, фоновый демон, бенчмарки, трекинг регрессий и handoff) сохранена в ветке [`archive/full`](../../tree/archive/full). Ветка `main` сфокусирована только на быстрой и простой единой памяти.

## Возможности
- **Единая локальная БД SQLite + FTS5** (`memory.db`, схема `user_version = 4`, WAL) со стеммингом, OR-ослаблением, устойчивостью к опечаткам и LIKE-фоллбеком.
- **Stdio MCP-сервер (`aimem mcp`)** с 9 инструментами памяти и дедупликацией повторных чтений в сессии (автоматический сброс при любой записи).
- **Синхронизация через Google Drive** (`aimem auth` / `aimem sync` / `aimem_sync`) — слияние снимков между ПК через `drive.appdata`.
- **Автоопределение проекта** по нормализованному Git remote (глобальные предпочтения + факты проекта).
- **Настройка агентов и хуков** (`aimem setup`, `aimem install-rules`, `aimem hook <platform>`, `aimem doctor`) — обновляет только блок `<!-- AI-MEMORY-START --> ... <!-- AI-MEMORY-END -->` и регистрирует `aimem mcp`, не трогая другие MCP-серверы.
- **Read-only зеркало и inbox** (`aimem inbox setup|status|import`) для агентов в песочнице.

## Установка

### Требования
- Для сборки из исходников нужен **Rust / Cargo** (edition 2021+). Зависимости GUI, Tauri, Tree-sitter и ONNX не требуются.
- На Windows `aimem setup` устанавливает бинарник в `%LOCALAPPDATA%\ai-memory\bin\aimem.exe`. На macOS/Linux скрипт `scripts/install.sh` ставит в `~/.local/bin/aimem` (можно переопределить через `AIMEM_BIN_DIR`).

### Windows (PowerShell)

**Автоматическая установка одной командой** (из любой папки, без `git clone`):
```powershell
# Скачать последний релиз из GitHub Releases и автоматически выполнить setup (рекомендуется)
irm https://raw.githubusercontent.com/pirat786/ai-memory/main/scripts/install.ps1 | iex

# Или автоматически склонировать, собрать из исходников и выполнить setup
$env:AIMEM_FROM_SOURCE = "1"; irm https://raw.githubusercontent.com/pirat786/ai-memory/main/scripts/install.ps1 | iex
```

**Из клонированного репозитория:**
```powershell
git clone https://github.com/pirat786/ai-memory.git
cd ai-memory

# Сборка из исходников и setup
.\scripts\install.ps1 -FromSource

# Или загрузка последнего бинарника из GitHub Releases и setup
.\scripts\install.ps1
```

Либо вручную:
```powershell
cargo build --release --workspace
.\target\release\aimem.exe setup
```

### macOS / Linux

**Автоматическая установка одной командой** (из любой папки, без `git clone`):
```bash
# Скачать последний релиз из GitHub Releases и выполнить setup (Linux; macOS соберёт из исходников)
curl -fsSL https://raw.githubusercontent.com/pirat786/ai-memory/main/scripts/install.sh | bash

# Или автоматически склонировать, собрать из исходников и выполнить setup
curl -fsSL https://raw.githubusercontent.com/pirat786/ai-memory/main/scripts/install.sh | AIMEM_FROM_SOURCE=1 bash
```

**Из клонированного репозитория:**
```bash
git clone https://github.com/pirat786/ai-memory.git
cd ai-memory

# Сборка из исходников и setup
./scripts/install.sh --from-source

# Или загрузка последнего бинарника из GitHub Releases и setup
./scripts/install.sh
```

Либо вручную:
```bash
cargo build --release --workspace
./target/release/aimem setup
```

### Что делает `aimem setup`
1. Копирует `aimem` в стабильную директорию и добавляет её в пользовательский `PATH` (`%LOCALAPPDATA%\ai-memory\bin` на Windows, `~/.local/bin` на macOS/Linux).
2. Инициализирует `memory.db` (если её ещё нет), не затрагивая существующую базу `user_version = 4`.
3. Обновляет глобальные **MCP-first** правила и хуки для найденных агентов (меняется только блок `<!-- AI-MEMORY-START --> ... <!-- AI-MEMORY-END -->`):
   - Antigravity: `~/.gemini/antigravity/AGENTS.md`
   - Gemini CLI: `~/.gemini/GEMINI.md` и хуки в `~/.gemini/settings.json`
   - Claude Code: `~/.claude/CLAUDE.md` и разрешения/хуки в `~/.claude/settings.json`
   - Codex: `~/.codex/AGENTS.md` и `~/.codex/rules/default.rules`
   - Cursor: `~/.cursor/rules/aimem.mdc` и `~/.cursor/hooks.json`
4. Регистрирует `aimem mcp` в найденных MCP-конфигах (сохраняя все остальные MCP-серверы):
   - Antigravity: `~/.gemini/config/mcp_config.json` (или legacy `~/.gemini/antigravity/mcp_config.json`, если `~/.gemini/config` отсутствует)
   - Cursor: `~/.cursor/mcp.json`
   - Claude Code: `~/.claude.json`
   - Codex: `~/.codex/config.toml`

Дополнительные флаги `aimem setup`:
- `--all-rules` — записать правила и MCP-конфиги даже для агентов, чьи директории ещё не созданы.
- `--no-mcp` — не регистрировать `aimem` в MCP-конфигах.

### Проверка после установки
1. Открой новый терминал, чтобы обновился `PATH`.
2. Перезапусти Antigravity (или Cursor / Claude Code / Codex), чтобы среда подхватила новый MCP-сервер `aimem`.
3. Выполни проверку:
   ```powershell
   aimem --version
   aimem doctor
   aimem status
   ```

## Ручная настройка MCP

Если нужно прописать сервер вручную (или был использован `--no-mcp`):

**JSON-конфиги** (Antigravity `~/.gemini/config/mcp_config.json`, Cursor `~/.cursor/mcp.json`, Claude Code `~/.claude.json`):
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

### MCP-инструменты (9)

| Инструмент | Назначение |
|---|---|
| `aimem_context` | Компактный контекст глобальных и проектных воспоминаний (`query`, `mode`, `kind`, `tag`, `max_chars`, `cwd`, `force`) |
| `aimem_search` | Полнотекстовый поиск: FTS5, стемминг, OR-ослабление, опечатки и LIKE-фоллбек |
| `aimem_add` | Сохранение факта (`content`, `kind`, `tags`, `global`, `supersedes`, `pin`, `importance`, `expires`, `scope`, `agent`, `cwd`) |
| `aimem_edit` | Обновление записи по ID или префиксу (`id`, `content`, `kind`, `tags`) |
| `aimem_resolve` | Пометить баг/проблему как решённую (`status:resolved`) |
| `aimem_list` | Список проектов (`projects: true`) или последних записей |
| `aimem_show` | Полные данные записи по ID или префиксу |
| `aimem_delete` | Мягкое удаление записи по ID или префиксу |
| `aimem_sync` | Синхронизация локальной `memory.db` с Google Drive |

## Синхронизация через Google Drive

Вход выполняется одной командой — браузер откроется автоматически, и сразу после входа выполнится первая синхронизация:

```powershell
aimem auth           # открывает браузер -> вход в Google -> автоматический синк
aimem sync           # синхронизация в любой момент (или MCP-инструмент aimem_sync)
aimem auth --logout  # выйти и очистить сохранённые токены Google Drive
```

Готовые бинарники из GitHub Releases (установка через `.\scripts\install.ps1` / `./scripts/install.sh`) уже содержат OAuth-клиент Google, поэтому `aimem auth` работает без дополнительных флагов.

> **Сборка из исходников:** положи Google OAuth Desktop JSON в игнорируемый git файл `secrets/google_oauth.json` перед `cargo build --release` (или передай `AIMEM_GOOGLE_CLIENT_ID` / `AIMEM_GOOGLE_CLIENT_SECRET`), либо один раз выполни `aimem auth --credentials <путь/к/client_secret.json>`. Флаг `--no-sync` отключает первый синк сразу после входа.

## Агенты в песочнице (Inbox и Mirror)

Для агентов без права записи в SQLite:

```powershell
# Внутри проекта: создать приватное read-only зеркало и разрешить очередь записей
aimem inbox setup [--directory <ABSOLUTE_DIR>]

# Проверить статус inbox и количество ожидающих файлов
aimem inbox status

# Импортировать очередь в SQLite и обновить зеркало
aimem inbox import
```

## Основные команды CLI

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

## Пути к данным и обслуживание

Директория данных по умолчанию (переопределяется через `AIMEM_DATA_DIR`):
- **Windows:** `%APPDATA%\ai-memory\` (`memory.db`, `config.json`)
- **macOS / Linux:** `$XDG_DATA_HOME/ai-memory/` или `~/.ai-memory/`

Команды обслуживания:
```powershell
aimem doctor --fix     # Повторно настроить правила, хуки, MCP-конфиги и PATH
aimem backup           # Создать проверенную резервную копию SQLite
aimem compact          # Очистить tombstones, пересобрать FTS5 и выполнить VACUUM
aimem gc --days 90     # Очистить содержимое удалённых записей старше N дней (маркеры синка сохраняются)
```

## Разработка

```powershell
cargo clippy --workspace --all-targets -- -W clippy::all -D warnings
cargo test --workspace
cargo build --release --workspace
```

## Лицензия
MIT
