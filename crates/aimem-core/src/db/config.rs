use super::*;

fn default_true() -> bool {
    true
}

fn default_context_max_chars() -> usize {
    12_000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub google_client_id: Option<String>,
    pub google_client_secret: Option<String>,
    pub google_refresh_token: Option<String>,
    pub google_access_token: Option<String>,
    pub google_token_expires_at: Option<String>,
    pub drive_file_id: Option<String>,
    pub last_sync_at: Option<String>,
    pub last_remote_md5: Option<String>,
    pub last_synced_local_ts: Option<String>,
    pub last_compact_at: Option<String>,
    pub device_name: Option<String>,
    #[serde(default = "default_true")]
    pub auto_sync: bool,
    pub auto_import_done: bool,
    pub autostart_configured: bool,
    pub scan_dirs: Vec<String>,
    #[serde(default = "default_context_max_chars")]
    pub context_max_chars: usize,
    pub graph_limit_mib: u64,
    pub context_links: HashMap<String, String>,
    pub last_snapshot_hash: Option<String>,
    #[serde(default)]
    pub aliases: HashMap<String, String>,
    #[serde(default)]
    pub last_consolidated_at: Option<String>,
    #[serde(default)]
    pub model_dir: Option<String>,
    #[serde(skip)]
    pub loaded_hash: Option<Vec<u8>>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            google_client_id: None,
            google_client_secret: None,
            google_refresh_token: None,
            google_access_token: None,
            google_token_expires_at: None,
            drive_file_id: None,
            last_sync_at: None,
            last_remote_md5: None,
            last_synced_local_ts: None,
            last_compact_at: None,
            device_name: None,
            auto_sync: true,
            auto_import_done: false,
            autostart_configured: false,
            scan_dirs: Vec::new(),
            context_max_chars: default_context_max_chars(),
            last_snapshot_hash: None,
            graph_limit_mib: 256,
            context_links: HashMap::new(),
            aliases: HashMap::new(),
            last_consolidated_at: None,
            model_dir: None,
            loaded_hash: None,
        }
    }
}

pub fn should_auto_compact(cfg: &AppConfig) -> bool {
    let Some(ref ts) = cfg.last_compact_at else {
        return true;
    };
    let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(ts) else {
        return true;
    };
    Utc::now() - parsed.with_timezone(&Utc) >= ChronoDuration::hours(24)
}

pub fn mark_compacted(cfg: &mut AppConfig) {
    cfg.last_compact_at = Some(Utc::now().to_rfc3339());
}

pub fn data_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("AIMEM_DATA_DIR") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("ai-memory");
        }
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        return PathBuf::from(xdg).join("ai-memory");
    }
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".ai-memory")
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

fn config_hash(bytes: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).to_vec()
}

pub fn load_config() -> AppConfig {
    match std::fs::read(config_path()) {
        Ok(bytes) => match serde_json::from_slice::<AppConfig>(&bytes) {
            Ok(mut cfg) => {
                cfg.loaded_hash = Some(config_hash(&bytes));
                cfg
            }
            Err(e) => {
                eprintln!("Invalid config.json: {e}");
                AppConfig::default()
            }
        },
        Err(_) => AppConfig::default(),
    }
}

pub fn save_config(cfg: &mut AppConfig) -> Result<()> {
    save_at(cfg, &config_path())
}

pub(super) fn save_at(cfg: &mut AppConfig, target: &Path) -> Result<()> {
    std::fs::create_dir_all(target.parent().unwrap())?;
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(target.with_extension("lock"))?;
    lock.lock()?;
    let current = match std::fs::read(target) {
        Ok(bytes) => Some(config_hash(&bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    if current != cfg.loaded_hash {
        return Err(DbError::InvalidInput(
            "Config changed or is invalid. Reload before saving.".into(),
        ));
    }
    let json = serde_json::to_vec_pretty(cfg)?;
    let tmp = target.with_extension(format!("tmp.{}", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, &json)?;
    if let Err(e) = std::fs::rename(&tmp, target) {
        let _ = std::fs::remove_file(tmp);
        return Err(e.into());
    }
    cfg.loaded_hash = Some(config_hash(&json));
    Ok(())
}

impl AppConfig {
    pub fn sources_for(&self, project: &str) -> Vec<String> {
        self.context_links
            .iter()
            .filter(|(_, target)| target.as_str() == project)
            .map(|(source, _)| source.clone())
            .collect()
    }
}
