#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod graph;
mod inbox;

use aimem_core::db::{
    data_dir, load_config, mark_compacted, save_config, should_auto_compact, CompactReport,
    ContextPreview, Database, DuplicateGroup, Memory, MemoryAnalytics,
};
use aimem_core::importer::{import_all, ImportReport};
use aimem_core::inbox::{InboxSettings, MIRROR_FILENAME};
use aimem_core::rules::{ensure_aimem_in_path, home_dir, install_global_rules};
use aimem_core::sync::{
    authenticate_google, default_device_name, resolve_client_creds, sync_with_drive, SyncReport,
};
use serde::Serialize;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, WindowEvent};

static LAST_SYNC_ERROR: Mutex<Option<String>> = Mutex::new(None);
static AVAILABLE_UPDATE: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static LAST_UPDATE_CHECK: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();

fn get_available_update() -> Option<String> {
    AVAILABLE_UPDATE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()
        .and_then(|g| g.clone())
}

fn set_available_update(version: Option<String>) {
    if let Ok(mut g) = AVAILABLE_UPDATE.get_or_init(|| Mutex::new(None)).lock() {
        *g = version;
    }
}

fn should_recheck_updates(min_interval_secs: u64) -> bool {
    let lock = LAST_UPDATE_CHECK.get_or_init(|| Mutex::new(None));
    match lock.lock() {
        Ok(g) => g.is_none_or(|t| t.elapsed() >= Duration::from_secs(min_interval_secs)),
        Err(_) => false,
    }
}

fn mark_update_checked() {
    if let Ok(mut g) = LAST_UPDATE_CHECK.get_or_init(|| Mutex::new(None)).lock() {
        *g = Some(Instant::now());
    }
}

async fn perform_update_check(app: tauri::AppHandle) -> Result<Option<String>, String> {
    use tauri_plugin_updater::UpdaterExt;
    mark_update_checked();
    let updater = app.updater().map_err(|e| e.to_string())?;
    let found = updater.check().await.map_err(|e| e.to_string())?;
    let version = found.map(|u| u.version);
    set_available_update(version.clone());
    if let Some(ref v) = version {
        let _ = app.emit("update-available", v.clone());
        if let Some(tray) = app.tray_by_id("main") {
            let _ = tray.set_tooltip(Some(format!("AI Memory — обновление v{v}")));
        }
    } else if let Some(tray) = app.tray_by_id("main") {
        let _ = tray.set_tooltip(Some("AI Memory"));
    }
    Ok(version)
}

fn set_last_sync_error(err: Option<String>) {
    if let Ok(mut guard) = LAST_SYNC_ERROR.lock() {
        *guard = err;
    }
}

fn get_last_sync_error() -> Option<String> {
    LAST_SYNC_ERROR.lock().ok().and_then(|g| g.clone())
}

#[derive(Serialize)]
struct ProjectWithCount {
    id: String,
    name: String,
    git_remote: Option<String>,
    summary: String,
    updated_at: String,
    count: usize,
}

#[derive(Serialize)]
struct StatusDto {
    version: String,
    data_dir: String,
    projects_count: usize,
    memories_count: usize,
    google_client_id: Option<String>,
    google_connected: bool,
    last_sync_at: Option<String>,
    device_name: String,
    auto_sync: bool,
    scan_dirs: Vec<String>,
    last_sync_error: Option<String>,
    context_max_chars: usize,
    available_update: Option<String>,
}

#[derive(Serialize)]
struct DoctorCheckDto {
    status: String,
    name: String,
    detail: String,
}

#[tauri::command]
fn get_status() -> Result<StatusDto, String> {
    let db = Database::open_default().map_err(|e| e.to_string())?;
    let cfg = load_config();
    let projects = db.list_projects().map_err(|e| e.to_string())?;
    let memories_count = db.count_memories().map_err(|e| e.to_string())?;
    let client_id = resolve_client_creds(&cfg).ok().map(|(id, _)| id);
    Ok(StatusDto {
        version: env!("CARGO_PKG_VERSION").to_string(),
        data_dir: data_dir().display().to_string(),
        projects_count: projects.len(),
        memories_count,
        google_client_id: client_id,
        google_connected: cfg.google_refresh_token.is_some(),
        last_sync_at: cfg.last_sync_at,
        device_name: cfg.device_name.unwrap_or_else(default_device_name),
        auto_sync: cfg.auto_sync,
        scan_dirs: cfg.scan_dirs,
        last_sync_error: get_last_sync_error(),
        context_max_chars: cfg.context_max_chars,
        available_update: get_available_update(),
    })
}

#[tauri::command]
fn get_analytics(project_id: Option<String>) -> Result<MemoryAnalytics, String> {
    let db_path = data_dir().join("memory.db");
    let cfg = load_config();
    let db = Database::open_default().map_err(|e| e.to_string())?;
    db.get_analytics(project_id.as_deref(), &db_path, cfg.context_max_chars)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn memory_health() -> Result<aimem_core::db::Health, String> {
    Database::open_default()
        .and_then(|db| db.health())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn preview_context(
    project_id: Option<String>,
    query: Option<String>,
) -> Result<ContextPreview, String> {
    let cfg = load_config();
    let db = Database::open_default().map_err(|e| e.to_string())?;
    let pid = project_id
        .filter(|s| !s.is_empty() && s != "all")
        .unwrap_or_else(|| "global".to_string());
    db.context_for_query(
        &pid,
        cfg.context_max_chars,
        query.as_deref().unwrap_or_default(),
    )
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn bulk_delete_memories(ids: Vec<String>) -> Result<usize, String> {
    let mut db = Database::open_default().map_err(|e| e.to_string())?;
    db.bulk_soft_delete(&ids).map_err(|e| e.to_string())
}

#[tauri::command]
fn bulk_update_memories(
    ids: Vec<String>,
    kind: Option<String>,
    project_id: Option<String>,
) -> Result<usize, String> {
    let mut db = Database::open_default().map_err(|e| e.to_string())?;
    db.bulk_update(&ids, kind.as_deref(), project_id.as_deref())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn find_duplicates(project_id: Option<String>) -> Result<Vec<DuplicateGroup>, String> {
    let db = Database::open_default().map_err(|e| e.to_string())?;
    db.find_duplicates(project_id.as_deref())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn run_doctor() -> Result<Vec<DoctorCheckDto>, String> {
    let mut checks = Vec::new();
    let db_path = data_dir().join("memory.db");

    match Database::open_default() {
        Ok(db) => {
            let count = db.count_memories().unwrap_or(0);
            let size = std::fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
            checks.push(DoctorCheckDto {
                status: "ok".into(),
                name: "SQLite DB".into(),
                detail: format!(
                    "{} ({} KB, {} active)",
                    db_path.display(),
                    size / 1024,
                    count
                ),
            });
        }
        Err(e) => checks.push(DoctorCheckDto {
            status: "err".into(),
            name: "SQLite DB".into(),
            detail: e.to_string(),
        }),
    }

    let aimem_in_path = std::env::var_os("PATH")
        .map(|p| {
            std::env::split_paths(&p)
                .any(|d| d.join("aimem.exe").is_file() || d.join("aimem").is_file())
        })
        .unwrap_or(false);
    checks.push(DoctorCheckDto {
        status: if aimem_in_path { "ok" } else { "warn" }.into(),
        name: "aimem CLI in PATH".into(),
        detail: if aimem_in_path {
            "aimem found in PATH".into()
        } else {
            "aimem not found in current PATH".into()
        },
    });

    let home = home_dir();
    let rule_targets = [
        ("Antigravity", home.join(".gemini/GEMINI.md")),
        ("Claude Code", home.join(".claude/CLAUDE.md")),
        ("Codex", home.join(".codex/AGENTS.md")),
    ];
    let mut rules_ok = 0usize;
    for (_, path) in &rule_targets {
        if std::fs::read_to_string(path).is_ok_and(|c| c.contains("AI-MEMORY-START")) {
            rules_ok += 1;
        }
    }
    checks.push(DoctorCheckDto {
        status: if rules_ok > 0 { "ok" } else { "warn" }.into(),
        name: "Global Agent Rules".into(),
        detail: format!(
            "{rules_ok}/{} global rule files configured",
            rule_targets.len()
        ),
    });

    let cfg = load_config();
    let sync_err = get_last_sync_error();
    checks.push(DoctorCheckDto {
        status: if sync_err.is_some() {
            "err"
        } else if cfg.google_refresh_token.is_some() {
            "ok"
        } else {
            "warn"
        }
        .into(),
        name: "Google Drive Sync".into(),
        detail: match sync_err {
            Some(e) => format!("Error: {e}"),
            None if cfg.google_refresh_token.is_some() => format!(
                "Connected (auto_sync={}, last={})",
                cfg.auto_sync,
                cfg.last_sync_at.as_deref().unwrap_or("never")
            ),
            None => "Not connected".into(),
        },
    });

    let inbox = InboxSettings::load().ok();
    let inbox_detail = match inbox.as_ref().and_then(|s| s.directory.as_ref()) {
        Some(dir) if dir.is_dir() => {
            let mirror = dir.join(MIRROR_FILENAME).is_file();
            format!("{} (mirror={mirror})", dir.display())
        }
        Some(dir) => format!("Missing directory: {}", dir.display()),
        None => "Not configured".into(),
    };
    let inbox_status = match inbox.as_ref().and_then(|s| s.directory.as_ref()) {
        Some(dir) if dir.is_dir() => "ok",
        Some(_) => "err",
        None => "warn",
    };
    checks.push(DoctorCheckDto {
        status: inbox_status.into(),
        name: "Agent Inbox".into(),
        detail: inbox_detail,
    });

    Ok(checks)
}

#[tauri::command]
async fn compact_db() -> Result<CompactReport, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let db_path = data_dir().join("memory.db");
        let mut db = Database::open_default().map_err(|e| e.to_string())?;
        let report = db.compact(&db_path, None).map_err(|e| e.to_string())?;
        let mut cfg = load_config();
        mark_compacted(&mut cfg);
        let _ = save_config(&mut cfg);
        Ok(report)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn list_projects() -> Result<Vec<ProjectWithCount>, String> {
    let db = Database::open_default().map_err(|e| e.to_string())?;
    let projects = db.list_projects_with_counts().map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(projects.len());
    for (p, count) in projects {
        if count == 0 && p.id != "global" {
            continue;
        }
        out.push(ProjectWithCount {
            id: p.id,
            name: p.name,
            git_remote: p.git_remote,
            summary: p.summary,
            updated_at: p.updated_at,
            count,
        });
    }
    Ok(out)
}

#[tauri::command]
fn list_memories(
    project_id: Option<String>,
    query: Option<String>,
    kind: Option<String>,
    agent: Option<String>,
    sort: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
) -> Result<Vec<Memory>, String> {
    let db = Database::open_default().map_err(|e| e.to_string())?;
    let pid = project_id.filter(|s| !s.is_empty() && s != "all");
    let q = query.filter(|s| !s.trim().is_empty());
    let lim = limit.unwrap_or(100).clamp(1, 500);
    let off = offset.unwrap_or(0);
    if let Some(q_str) = q {
        let mut items = db
            .search_memories(&q_str, pid.as_deref(), lim + off)
            .map_err(|e| e.to_string())?;
        if let Some(k) = kind.as_deref().filter(|s| !s.is_empty() && *s != "all") {
            items.retain(|m| m.kind == k);
        }
        if let Some(a) = agent.as_deref().filter(|s| !s.is_empty() && *s != "all") {
            items.retain(|m| m.source_agent == a);
        }
        if sort.as_deref() == Some("largest") {
            items.sort_by(|a, b| b.content.len().cmp(&a.content.len()));
        } else if sort.as_deref() == Some("oldest") {
            items.sort_by(|a, b| a.updated_at.cmp(&b.updated_at));
        }
        Ok(items.into_iter().skip(off).take(lim).collect())
    } else {
        db.list_memories_filtered(
            pid.as_deref(),
            kind.as_deref(),
            agent.as_deref(),
            sort.as_deref(),
            lim,
            off,
        )
        .map_err(|e| e.to_string())
    }
}

#[tauri::command]
fn add_memory(
    project_id: Option<String>,
    kind: Option<String>,
    content: String,
    tags: Option<String>,
    source_agent: Option<String>,
) -> Result<Memory, String> {
    let db = Database::open_default().map_err(|e| e.to_string())?;
    let pid = project_id
        .filter(|s| !s.is_empty() && s != "all")
        .unwrap_or_else(|| "global".to_string());
    if db.get_project(&pid).map_err(|e| e.to_string())?.is_none() {
        db.ensure_project(&pid, &pid, None)
            .map_err(|e| e.to_string())?;
    }
    db.add_memory(
        &pid,
        kind.as_deref().unwrap_or("note"),
        &content,
        tags.as_deref().unwrap_or(""),
        source_agent.as_deref().unwrap_or("user"),
    )
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn update_memory(
    id: String,
    kind: Option<String>,
    content: Option<String>,
    tags: Option<String>,
) -> Result<Option<Memory>, String> {
    let db = Database::open_default().map_err(|e| e.to_string())?;
    db.update_memory(&id, kind.as_deref(), content.as_deref(), tags.as_deref())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn delete_memory(id: String) -> Result<bool, String> {
    let db = Database::open_default().map_err(|e| e.to_string())?;
    db.soft_delete_memory(&id).map_err(|e| e.to_string())
}

#[tauri::command]
fn save_settings(
    device_name: Option<String>,
    google_client_id: Option<String>,
    google_client_secret: Option<String>,
    auto_sync: Option<bool>,
    scan_dirs: Option<Vec<String>>,
    context_max_chars: Option<usize>,
) -> Result<(), String> {
    let mut cfg = load_config();
    if let Some(d) = device_name {
        cfg.device_name = if d.trim().is_empty() {
            None
        } else {
            Some(d.trim().to_string())
        };
    }
    if let Some(id) = google_client_id {
        cfg.google_client_id = if id.trim().is_empty() {
            None
        } else {
            Some(id.trim().to_string())
        };
    }
    if let Some(sec) = google_client_secret {
        if !sec.trim().is_empty() {
            cfg.google_client_secret = Some(sec.trim().to_string());
        }
    }
    if let Some(v) = auto_sync {
        cfg.auto_sync = v;
    }
    if let Some(dirs) = scan_dirs {
        cfg.scan_dirs = dirs
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    if let Some(limit) = context_max_chars {
        cfg.context_max_chars = limit.clamp(2_000, 100_000);
    }
    save_config(&mut cfg).map_err(|e| e.to_string())
}

#[tauri::command]
async fn auth_google() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(|| {
        let mut cfg = load_config();
        authenticate_google(&mut cfg).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn sync_now() -> Result<SyncReport, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let mut db = Database::open_default().map_err(|e| e.to_string())?;
        let mut cfg = load_config();
        match sync_with_drive(&mut db, &mut cfg) {
            Ok(report) => {
                set_last_sync_error(None);
                Ok(report)
            }
            Err(e) => {
                let msg = e.to_string();
                set_last_sync_error(Some(msg.clone()));
                Err(msg)
            }
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn install_rules() -> Result<Vec<String>, String> {
    let files = install_global_rules().map_err(|e| e.to_string())?;
    Ok(files.into_iter().map(|p| p.display().to_string()).collect())
}

#[tauri::command]
async fn import_memories(projects_dir: Option<String>) -> Result<ImportReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let db = Database::open_default().map_err(|e| e.to_string())?;
        let p = projects_dir
            .filter(|s| !s.trim().is_empty())
            .map(std::path::PathBuf::from);
        import_all(&db, p.as_deref())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn disconnect_google() -> Result<(), String> {
    let mut cfg = load_config();
    cfg.google_refresh_token = None;
    cfg.google_access_token = None;
    cfg.google_token_expires_at = None;
    cfg.drive_file_id = None;
    cfg.last_sync_at = None;
    cfg.last_remote_md5 = None;
    cfg.last_snapshot_hash = None;
    cfg.last_synced_local_ts = None;
    save_config(&mut cfg).map_err(|e| e.to_string())
}

#[tauri::command]
fn get_autostart(app: tauri::AppHandle) -> bool {
    use tauri_plugin_autostart::ManagerExt;
    app.autolaunch().is_enabled().unwrap_or(false)
}

#[tauri::command]
fn set_autostart(app: tauri::AppHandle, enabled: bool) -> Result<bool, String> {
    use tauri_plugin_autostart::ManagerExt;
    let mgr = app.autolaunch();
    if enabled {
        mgr.enable().map_err(|e| e.to_string())?;
    } else {
        mgr.disable().map_err(|e| e.to_string())?;
    }
    Ok(mgr.is_enabled().unwrap_or(enabled))
}

#[tauri::command]
async fn check_update(app: tauri::AppHandle) -> Result<Option<String>, String> {
    perform_update_check(app).await
}

#[tauri::command]
async fn install_update(app: tauri::AppHandle) -> Result<bool, String> {
    use tauri_plugin_updater::UpdaterExt;
    let updater = app.updater().map_err(|e| e.to_string())?;
    if let Some(update) = updater.check().await.map_err(|e| e.to_string())? {
        update
            .download_and_install(|_, _| {}, || {})
            .await
            .map_err(|e| e.to_string())?;
        app.restart();
    }
    Ok(false)
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
    if should_recheck_updates(900) {
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            let _ = perform_update_check(handle).await;
        });
    }
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .invoke_handler(tauri::generate_handler![
            get_status,
            graph::graph_index,
            graph::graph_status,
            graph::graph_view,
            graph::graph_storage,
            graph::graph_clear,
            graph::graph_limit,
            graph::graph_tree,
            graph::graph_file,
            get_analytics,
            preview_context,
            memory_health,
            bulk_delete_memories,
            bulk_update_memories,
            find_duplicates,
            run_doctor,
            compact_db,
            list_projects,
            list_memories,
            add_memory,
            update_memory,
            delete_memory,
            save_settings,
            inbox::get_inbox_settings,
            inbox::save_inbox_settings,
            inbox::import_inbox_now,
            auth_google,
            sync_now,
            install_rules,
            import_memories,
            disconnect_google,
            check_update,
            install_update,
            get_autostart,
            set_autostart,
        ])
        .setup(|app| {
            let open_item =
                MenuItem::with_id(app, "open", "Открыть AI Memory", true, None::<&str>)?;
            let sync_item =
                MenuItem::with_id(app, "sync", "Синхронизировать сейчас", true, None::<&str>)?;
            let check_upd_item =
                MenuItem::with_id(app, "check_update", "Проверить обновления", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Выход", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open_item, &sync_item, &check_upd_item, &quit_item])?;

            let mut builder = TrayIconBuilder::with_id("main")
                .menu(&menu)
                .tooltip("AI Memory")
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => show_main_window(app),
                    "sync" => {
                        let handle = app.clone();
                        std::thread::spawn(move || {
                            if let Ok(mut db) = Database::open_default() {
                                let mut cfg = load_config();
                                if sync_with_drive(&mut db, &mut cfg).is_ok() {
                                    let _ = handle.emit("memory-synced", ());
                                }
                            }
                        });
                    }
                    "check_update" => {
                        show_main_window(app);
                        let handle = app.clone();
                        tauri::async_runtime::spawn(async move {
                            match perform_update_check(handle.clone()).await {
                                Ok(ver) => {
                                    let _ = handle.emit("update-check-done", ver);
                                }
                                Err(err) => {
                                    let _ = handle.emit("update-check-error", err);
                                }
                            }
                        });
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                });

            if let Some(icon) = app.default_window_icon() {
                builder = builder.icon(icon.clone());
            }
            let _tray = builder.build(app)?;

            inbox::start(app.handle().clone());

            // Auto-configure PATH, agent rules, first-run import, and background sync + updater
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let _ = ensure_aimem_in_path();
                let _ = install_global_rules();

                let mut cfg = load_config();
                if !cfg.autostart_configured {
                    use tauri_plugin_autostart::ManagerExt;
                    let _ = handle.autolaunch().enable();
                    cfg.autostart_configured = true;
                    let _ = save_config(&mut cfg);
                }
                if !cfg.auto_import_done {
                    if let Ok(db) = Database::open_default() {
                        if import_all(&db, None).is_ok() {
                            cfg.auto_import_done = true;
                            let _ = save_config(&mut cfg);
                            let _ = handle.emit("memory-synced", ());
                        }
                    }
                }

                let mut tick: u64 = 0;
                loop {
                    if tick % 6 == 0 {
                        let upd_handle = handle.clone();
                        tauri::async_runtime::spawn(async move {
                            let _ = perform_update_check(upd_handle).await;
                        });
                    }
                    tick = tick.wrapping_add(1);
                    let mut cfg = load_config();
                    if let Err(e) = Database::open_default().and_then(|db| {
                        db.backup("daily")?;
                        db.backup("weekly")
                    }) {
                        eprintln!("Automatic backup failed: {e}");
                    }
                    if cfg.google_refresh_token.is_some() && cfg.auto_sync {
                        match Database::open_default() {
                            Ok(mut db) => match sync_with_drive(&mut db, &mut cfg) {
                                Ok(_) => {
                                    set_last_sync_error(None);
                                    let _ = handle.emit("memory-synced", ());
                                }
                                Err(err) => {
                                    set_last_sync_error(Some(err.to_string()));
                                    let _ = handle.emit("memory-synced", ());
                                }
                            },
                            Err(err) => {
                                set_last_sync_error(Some(err.to_string()));
                            }
                        }
                    }
                    if should_auto_compact(&cfg) {
                        if let Ok(mut db) = Database::open_default() {
                            if db.compact(&data_dir().join("memory.db"), None).is_ok() {
                                mark_compacted(&mut cfg);
                                let _ = save_config(&mut cfg);
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_secs(300));
                }
            });

            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let _ = window.hide();
                api.prevent_close();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
