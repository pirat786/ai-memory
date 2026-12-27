use aimem_core::db::{data_dir, Database};
use aimem_core::inbox::{
    export_mirror, import_configured, ImportReport, InboxSettings, MIRROR_FILENAME,
};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};

fn file_stamp(path: &Path) -> (u64, u128) {
    std::fs::metadata(path)
        .ok()
        .map(|m| {
            let ns = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            (m.len(), ns)
        })
        .unwrap_or((0, 0))
}

#[tauri::command]
pub fn get_inbox_settings() -> Result<InboxSettings, String> {
    InboxSettings::load().map_err(|err| err.to_string())
}

#[tauri::command]
pub fn save_inbox_settings(directory: String, projects: Vec<String>) -> Result<(), String> {
    let path = (!directory.trim().is_empty()).then(|| PathBuf::from(directory.trim()));
    InboxSettings::save(path, projects).map_err(|err| err.to_string())
}

#[tauri::command]
pub async fn import_inbox_now() -> Result<ImportReport, String> {
    crate::run_blocking(import_configured).await
}

type DbStamp = ((u64, u128), (u64, u128));

fn poll_inbox_once(
    handle: &AppHandle,
    last_db_stamp: &mut Option<DbStamp>,
    last_mirror_ts: &mut Option<String>,
) {
    let Ok(settings) = InboxSettings::load() else {
        return;
    };
    let Some(ref dir) = settings.directory else {
        return;
    };
    if let Ok(report) = import_configured() {
        if report.imported > 0 {
            let _ = handle.emit("memory-synced", ());
        }
    }
    let db_stamp = (
        file_stamp(&crate::db_path()),
        file_stamp(&data_dir().join("memory.db-wal")),
    );
    let missing = !dir.join(MIRROR_FILENAME).is_file();
    if missing || Some(db_stamp) != *last_db_stamp {
        if let Ok(db) = Database::open_read_only_default() {
            let current_ts = db.max_updated_at().ok().flatten();
            if (missing || current_ts != *last_mirror_ts) && export_mirror(&db, dir).is_ok() {
                *last_mirror_ts = current_ts;
            }
            *last_db_stamp = Some(db_stamp);
        }
    }
}

pub fn start(handle: AppHandle) {
    std::thread::spawn(move || {
        let mut last_db_stamp: Option<DbStamp> = None;
        let mut last_mirror_ts: Option<String> = None;
        loop {
            poll_inbox_once(&handle, &mut last_db_stamp, &mut last_mirror_ts);
            std::thread::sleep(Duration::from_secs(5));
        }
    });
}
