use crate::db::{save_config, AppConfig, Database, MergeStats, SyncSnapshot};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Duration, Utc};
use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::sync::Mutex;
use std::time::Duration as StdDuration;
use thiserror::Error;
use tiny_http::{Response, Server};
use url::Url;
use uuid::Uuid;

const SYNC_FILENAME: &str = "ai-memory-sync.json.gz";
const DRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive.appdata";
static SYNC_LOCK: Mutex<()> = Mutex::new(());

fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(StdDuration::from_secs(10))
        .timeout(StdDuration::from_secs(30))
        .build()
}

#[derive(Error, Debug)]
pub enum SyncError {
    #[error("Google OAuth client is not configured in this build. Use a GitHub Release binary (preconfigured for `aimem auth`), or pass `aimem auth --credentials <client_secret.json>` / `--client-id`.")]
    MissingClientId,
    #[error("Not authenticated with Google Drive. Run `aimem auth` to sign in via browser.")]
    NotAuthenticated,
    #[error("OAuth error: {0}")]
    OAuth(String),
    #[error("HTTP error: {0}")]
    Http(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("DB error: {0}")]
    Db(#[from] crate::db::DbError),
}

pub type Result<T> = std::result::Result<T, SyncError>;

#[derive(Debug, Clone, Serialize)]
pub struct SyncReport {
    pub merged: MergeStats,
    pub uploaded_memories: usize,
    pub uploaded_projects: usize,
    pub synced_at: String,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: Option<i64>,
    refresh_token: Option<String>,
}

#[derive(Deserialize)]
struct DriveFileList {
    files: Vec<DriveFile>,
}

#[derive(Deserialize)]
struct DriveFile {
    id: String,
    #[serde(rename = "md5Checksum")]
    md5_checksum: Option<String>,
}

pub fn parse_oauth_credentials_json(raw: &str) -> Result<(String, Option<String>)> {
    let val: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| SyncError::OAuth(format!("Invalid OAuth JSON: {e}")))?;
    let node = val
        .get("installed")
        .or_else(|| val.get("web"))
        .unwrap_or(&val);
    let client_id = node
        .get("client_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| SyncError::OAuth("OAuth JSON is missing a non-empty `client_id`".into()))?;
    let client_secret = node
        .get("client_secret")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok((client_id, client_secret))
}

pub fn disconnect_google(cfg: &mut AppConfig) -> Result<()> {
    cfg.google_refresh_token = None;
    cfg.google_access_token = None;
    cfg.google_token_expires_at = None;
    cfg.drive_file_id = None;
    cfg.last_sync_at = None;
    cfg.last_remote_md5 = None;
    cfg.last_snapshot_hash = None;
    cfg.last_synced_local_ts = None;
    save_config(cfg)?;
    Ok(())
}

pub fn resolve_client_creds(cfg: &AppConfig) -> Result<(String, Option<String>)> {
    let client_id = std::env::var("AIMEM_GOOGLE_CLIENT_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| cfg.google_client_id.clone())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| option_env!("AIMEM_GOOGLE_CLIENT_ID").map(str::to_string))
        .filter(|s| !s.trim().is_empty())
        .ok_or(SyncError::MissingClientId)?;

    let client_secret = std::env::var("AIMEM_GOOGLE_CLIENT_SECRET")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| cfg.google_client_secret.clone())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| option_env!("AIMEM_GOOGLE_CLIENT_SECRET").map(str::to_string))
        .filter(|s| !s.trim().is_empty());

    Ok((client_id, client_secret))
}

pub fn authenticate_google(cfg: &mut AppConfig) -> Result<()> {
    let (client_id, client_secret) = resolve_client_creds(cfg)?;

    let server = Server::http("127.0.0.1:0").map_err(|e| SyncError::OAuth(e.to_string()))?;
    let port = server
        .server_addr()
        .to_ip()
        .map(|a| a.port())
        .ok_or_else(|| SyncError::OAuth("Failed to bind callback port".into()))?;
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");

    let verifier_raw = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier_raw.as_bytes()));
    let state = Uuid::new_v4().simple().to_string();

    let mut auth_url = Url::parse("https://accounts.google.com/o/oauth2/v2/auth")
        .map_err(|e| SyncError::OAuth(e.to_string()))?;
    auth_url
        .query_pairs_mut()
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", DRIVE_SCOPE)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state)
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent");

    println!("Opening browser for Google Drive authorization...");
    if let Err(e) = open_browser(auth_url.as_str()) {
        eprintln!(
            "Could not open browser automatically ({e}). Open this URL manually:\n{auth_url}"
        );
    }

    let deadline = std::time::Instant::now() + StdDuration::from_secs(180);
    let (request, parsed) = loop {
        let now = std::time::Instant::now();
        if now >= deadline {
            return Err(SyncError::OAuth("Authorization timed out (3 minutes)".into()));
        }
        let remaining = deadline.saturating_duration_since(now);
        let req = server
            .recv_timeout(remaining)
            .map_err(|e| SyncError::OAuth(format!("Callback receive failed: {e}")))?
            .ok_or_else(|| SyncError::OAuth("Authorization timed out (3 minutes)".into()))?;
        let req_url = format!("http://127.0.0.1:{port}{}", req.url());
        let Ok(parsed_url) = Url::parse(&req_url) else {
            let _ = req.respond(Response::from_string("").with_status_code(400));
            continue;
        };
        if parsed_url.path() != "/callback" {
            let _ = req.respond(Response::from_string("").with_status_code(204));
            continue;
        }
        break (req, parsed_url);
    };

    let mut code = None;
    let mut got_state = None;
    let mut oauth_err = None;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.to_string()),
            "state" => got_state = Some(v.to_string()),
            "error" => oauth_err = Some(v.to_string()),
            _ => {}
        }
    }

    if let Some(err) = oauth_err {
        let _ = request.respond(Response::from_string(format!(
            "Authorization failed: {err}"
        )));
        return Err(SyncError::OAuth(err));
    }

    if got_state.as_deref() != Some(&state) {
        let _ = request.respond(Response::from_string("State mismatch."));
        return Err(SyncError::OAuth("OAuth state mismatch".into()));
    }

    let code = code.ok_or_else(|| SyncError::OAuth("Missing authorization code".into()))?;
    let html = "<html><body style='font-family:sans-serif;background:#111;color:#eee;padding:40px'><h2>ai-memory connected to Google Drive</h2><p>You can close this tab and return to your terminal.</p></body></html>";
    let resp = Response::from_string(html).with_header(
        tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..])
            .unwrap(),
    );
    let _ = request.respond(resp);

    let mut form = vec![
        ("code", code.as_str()),
        ("client_id", client_id.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
        ("grant_type", "authorization_code"),
        ("code_verifier", verifier_raw.as_str()),
    ];
    if let Some(ref secret) = client_secret {
        form.push(("client_secret", secret.as_str()));
    }

    let agent = http_agent();
    let token: TokenResponse = agent
        .post("https://oauth2.googleapis.com/token")
        .send_form(&form)
        .map_err(|e| SyncError::Http(e.to_string()))?
        .into_json()
        .map_err(|e| SyncError::OAuth(e.to_string()))?;

    apply_token_response(cfg, &token);
    save_config(cfg)?;
    Ok(())
}

fn apply_token_response(cfg: &mut AppConfig, token: &TokenResponse) {
    let expires_in = token.expires_in.unwrap_or(3500);
    cfg.google_access_token = Some(token.access_token.clone());
    cfg.google_token_expires_at =
        Some((Utc::now() + Duration::seconds(expires_in - 60)).to_rfc3339());
    if let Some(ref rt) = token.refresh_token {
        cfg.google_refresh_token = Some(rt.clone());
    }
}

fn with_auth_retry<T>(
    agent: &ureq::Agent,
    cfg: &mut AppConfig,
    auth_header: &mut String,
    mut call: impl FnMut(&str) -> Result<T>,
) -> Result<T> {
    match call(auth_header) {
        Err(SyncError::Http(msg)) if msg.contains("401") => {
            cfg.google_access_token = None;
            let token = ensure_access_token_with_agent(agent, cfg)?;
            *auth_header = format!("Bearer {token}");
            call(auth_header)
        }
        other => other,
    }
}

fn ensure_access_token_with_agent(agent: &ureq::Agent, cfg: &mut AppConfig) -> Result<String> {
    if let (Some(tok), Some(exp_str)) = (&cfg.google_access_token, &cfg.google_token_expires_at) {
        if let Ok(exp) = DateTime::parse_from_rfc3339(exp_str) {
            if Utc::now() < exp.with_timezone(&Utc) {
                return Ok(tok.clone());
            }
        }
    }

    let refresh_token = cfg
        .google_refresh_token
        .clone()
        .ok_or(SyncError::NotAuthenticated)?;
    let (client_id, client_secret) = resolve_client_creds(cfg)?;

    let mut form = vec![
        ("client_id", client_id.as_str()),
        ("refresh_token", refresh_token.as_str()),
        ("grant_type", "refresh_token"),
    ];
    if let Some(ref secret) = client_secret {
        form.push(("client_secret", secret.as_str()));
    }

    let token: TokenResponse = agent
        .post("https://oauth2.googleapis.com/token")
        .send_form(&form)
        .map_err(|e| SyncError::Http(e.to_string()))?
        .into_json()
        .map_err(|e| SyncError::OAuth(e.to_string()))?;

    apply_token_response(cfg, &token);
    save_config(cfg)?;
    Ok(token.access_token)
}

pub fn sync_with_drive(db: &mut Database, cfg: &mut AppConfig) -> Result<SyncReport> {
    let _guard = SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let agent = http_agent();
    let token = ensure_access_token_with_agent(&agent, cfg)?;
    let mut auth_header = format!("Bearer {token}");

    let (mut file_id, remote_md5) = match cfg.drive_file_id.clone() {
        Some(id) => with_auth_retry(&agent, cfg, &mut auth_header, |hdr| {
            get_drive_file_meta(&agent, hdr, &id)
        })?,
        None => with_auth_retry(&agent, cfg, &mut auth_header, |hdr| {
            find_drive_file(&agent, hdr)
        })?,
    }
    .map_or((None, None), |f| (Some(f.id), f.md5_checksum));

    let device = cfg.device_name.clone().unwrap_or_else(default_device_name);
    let initial = db.export_snapshot(&device)?;
    let local_unchanged = cfg.last_snapshot_hash.as_ref() == Some(&snapshot_hash(&initial)?);
    let remote_unchanged =
        file_id.is_some() && remote_md5.is_some() && remote_md5 == cfg.last_remote_md5;

    if local_unchanged && remote_unchanged {
        let now = Utc::now().to_rfc3339();
        cfg.last_sync_at = Some(now.clone());
        save_config(cfg)?;
        return Ok(SyncReport {
            merged: MergeStats::default(),
            uploaded_memories: 0,
            uploaded_projects: 0,
            synced_at: now,
        });
    }

    let mut merged = MergeStats::default();
    let mut downloaded_hash = None;
    if let Some(ref fid) = file_id {
        if !remote_unchanged {
            if let Some(remote_snap) = download_snapshot(&agent, &auth_header, fid)? {
                downloaded_hash = Some(snapshot_hash(&remote_snap)?);
                merged = db.merge_snapshot(&remote_snap)?;
            } else {
                file_id = None;
                cfg.drive_file_id = None;
            }
        }
    }

    // Re-check remote md5 right before upload to avoid overwriting concurrent changes from another PC
    if let Some(ref fid) = file_id {
        if let Some(latest_meta) = get_drive_file_meta(&agent, &auth_header, fid)? {
            if latest_meta.md5_checksum != remote_md5 {
                if let Some(remote_snap) = download_snapshot(&agent, &auth_header, fid)? {
                    downloaded_hash = None;
                    let extra = db.merge_snapshot(&remote_snap)?;
                    merged.projects_merged += extra.projects_merged;
                    merged.memories_added += extra.memories_added;
                    merged.memories_updated += extra.memories_updated;
                }
            }
        }
    }

    let local_snap = db.export_snapshot(&device)?;
    let local_hash = snapshot_hash(&local_snap)?;
    if downloaded_hash.as_ref() == Some(&local_hash) && file_id.is_some() {
        let now = Utc::now().to_rfc3339();
        cfg.drive_file_id = file_id;
        cfg.last_remote_md5 = remote_md5;
        cfg.last_snapshot_hash = Some(local_hash);
        cfg.last_sync_at = Some(now.clone());
        save_config(cfg)?;
        return Ok(SyncReport {
            merged,
            uploaded_memories: 0,
            uploaded_projects: 0,
            synced_at: now,
        });
    }
    let uploaded_memories = local_snap.memories.len();
    let uploaded_projects = local_snap.projects.len();

    let gz_bytes = gzip_json(&local_snap)?;
    let uploaded_file = upload_snapshot(&agent, &auth_header, file_id.as_deref(), &gz_bytes)?;

    let now = Utc::now().to_rfc3339();
    cfg.drive_file_id = Some(uploaded_file.id);
    cfg.last_remote_md5 = uploaded_file.md5_checksum;
    cfg.last_snapshot_hash = Some(local_hash);
    cfg.last_synced_local_ts = local_snap
        .projects
        .iter()
        .map(|p| &p.updated_at)
        .chain(local_snap.memories.iter().map(|m| &m.updated_at))
        .max()
        .cloned();
    cfg.last_sync_at = Some(now.clone());
    save_config(cfg)?;

    Ok(SyncReport {
        merged,
        uploaded_memories,
        uploaded_projects,
        synced_at: now,
    })
}

fn find_drive_file(agent: &ureq::Agent, auth_header: &str) -> Result<Option<DriveFile>> {
    let mut url = Url::parse("https://www.googleapis.com/drive/v3/files")
        .map_err(|e| SyncError::Http(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("spaces", "appDataFolder")
        .append_pair("q", &format!("name='{SYNC_FILENAME}' and trashed=false"))
        .append_pair("fields", "files(id,md5Checksum)");

    let list: DriveFileList = agent
        .get(url.as_str())
        .set("Authorization", auth_header)
        .call()
        .map_err(|e| SyncError::Http(e.to_string()))?
        .into_json()
        .map_err(|e| SyncError::Http(e.to_string()))?;

    Ok(list.files.into_iter().next())
}

fn get_drive_file_meta(
    agent: &ureq::Agent,
    auth_header: &str,
    file_id: &str,
) -> Result<Option<DriveFile>> {
    let url = format!(
        "https://www.googleapis.com/drive/v3/files/{file_id}?fields=id,md5Checksum,trashed"
    );
    match agent.get(&url).set("Authorization", auth_header).call() {
        Ok(r) => {
            let file: DriveFile = r.into_json().map_err(|e| SyncError::Http(e.to_string()))?;
            Ok(Some(file))
        }
        Err(ureq::Error::Status(404, _)) => Ok(None),
        Err(e) => Err(SyncError::Http(e.to_string())),
    }
}

fn download_snapshot(
    agent: &ureq::Agent,
    auth_header: &str,
    file_id: &str,
) -> Result<Option<SyncSnapshot>> {
    let url = format!("https://www.googleapis.com/drive/v3/files/{file_id}?alt=media");
    let resp = match agent.get(&url).set("Authorization", auth_header).call() {
        Ok(r) => r,
        Err(ureq::Error::Status(404, _)) => return Ok(None),
        Err(e) => return Err(SyncError::Http(e.to_string())),
    };

    let mut bytes = Vec::new();
    resp.into_reader().read_to_end(&mut bytes)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    let mut decoder = GzDecoder::new(&bytes[..]);
    let mut json_str = String::new();
    decoder.read_to_string(&mut json_str)?;
    let snap: SyncSnapshot = serde_json::from_str(&json_str)?;
    Ok(Some(snap))
}

fn upload_snapshot(
    agent: &ureq::Agent,
    auth_header: &str,
    existing_id: Option<&str>,
    gz_bytes: &[u8],
) -> Result<DriveFile> {
    let boundary = format!("aimem_boundary_{}", Uuid::new_v4().simple());
    let metadata = if existing_id.is_some() {
        serde_json::json!({ "name": SYNC_FILENAME }).to_string()
    } else {
        serde_json::json!({ "name": SYNC_FILENAME, "parents": ["appDataFolder"] }).to_string()
    };

    let mut body = Vec::new();
    write!(
        body,
        "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{metadata}\r\n--{boundary}\r\nContent-Type: application/gzip\r\n\r\n"
    )?;
    body.extend_from_slice(gz_bytes);
    write!(body, "\r\n--{boundary}--\r\n")?;

    let content_type = format!("multipart/related; boundary={boundary}");

    let resp = if let Some(fid) = existing_id {
        let url = format!("https://www.googleapis.com/upload/drive/v3/files/{fid}?uploadType=multipart&fields=id,md5Checksum");
        agent
            .patch(&url)
            .set("Authorization", auth_header)
            .set("Content-Type", &content_type)
            .send_bytes(&body)
            .map_err(|e| SyncError::Http(e.to_string()))?
    } else {
        let url = "https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart&fields=id,md5Checksum";
        agent
            .post(url)
            .set("Authorization", auth_header)
            .set("Content-Type", &content_type)
            .send_bytes(&body)
            .map_err(|e| SyncError::Http(e.to_string()))?
    };

    let file: DriveFile = resp
        .into_json()
        .map_err(|e| SyncError::Http(e.to_string()))?;
    Ok(file)
}

pub(crate) fn snapshot_hash(snapshot: &SyncSnapshot) -> Result<String> {
    let bytes = serde_json::to_vec(&(&snapshot.projects, &snapshot.memories))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn gzip_json(snap: &SyncSnapshot) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(snap)?;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&json)?;
    Ok(encoder.finish()?)
}

pub fn default_device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "my-pc".to_string())
}

pub fn open_browser(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn()?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn()?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(url).spawn()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_oauth_credentials_supports_installed_and_flat_json() {
        let installed = r#"{"installed":{"client_id":"123.apps.googleusercontent.com","client_secret":"sec-a"}}"#;
        assert_eq!(
            parse_oauth_credentials_json(installed).unwrap(),
            ("123.apps.googleusercontent.com".into(), Some("sec-a".into()))
        );

        let web = r#"{"web":{"client_id":"456.apps.googleusercontent.com"}}"#;
        assert_eq!(
            parse_oauth_credentials_json(web).unwrap(),
            ("456.apps.googleusercontent.com".into(), None)
        );

        let flat = r#"{"client_id":"789.apps.googleusercontent.com","client_secret":"sec-b"}"#;
        assert_eq!(
            parse_oauth_credentials_json(flat).unwrap(),
            ("789.apps.googleusercontent.com".into(), Some("sec-b".into()))
        );

        assert!(parse_oauth_credentials_json(r#"{"installed":{}}"#).is_err());
        assert!(parse_oauth_credentials_json("not json").is_err());
    }

    #[test]
    fn disconnect_google_clears_all_sync_tokens() {
        let dir = std::env::temp_dir().join(format!("aimem_sync_disc_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let prev = std::env::var_os("AIMEM_DATA_DIR");
        std::env::set_var("AIMEM_DATA_DIR", &dir);

        let mut cfg = AppConfig {
            google_refresh_token: Some("rt".into()),
            google_access_token: Some("at".into()),
            google_token_expires_at: Some("exp".into()),
            drive_file_id: Some("fid".into()),
            last_sync_at: Some("now".into()),
            last_remote_md5: Some("md5".into()),
            last_snapshot_hash: Some("hash".into()),
            last_synced_local_ts: Some("ts".into()),
            ..Default::default()
        };
        disconnect_google(&mut cfg).unwrap();
        assert!(cfg.google_refresh_token.is_none());
        assert!(cfg.google_access_token.is_none());
        assert!(cfg.google_token_expires_at.is_none());
        assert!(cfg.drive_file_id.is_none());
        assert!(cfg.last_sync_at.is_none());
        assert!(cfg.last_remote_md5.is_none());
        assert!(cfg.last_snapshot_hash.is_none());
        assert!(cfg.last_synced_local_ts.is_none());

        if let Some(p) = prev {
            std::env::set_var("AIMEM_DATA_DIR", p);
        } else {
            std::env::remove_var("AIMEM_DATA_DIR");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
