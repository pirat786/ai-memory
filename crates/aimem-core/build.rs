use std::path::Path;

fn extract_json_string(raw: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut rest = raw;
    while let Some(idx) = rest.find(&needle) {
        rest = &rest[idx + needle.len()..];
        let after_ws = rest.trim_start();
        let Some(after_colon) = after_ws.strip_prefix(':') else {
            continue;
        };
        let after_val_ws = after_colon.trim_start();
        let Some(after_quote) = after_val_ws.strip_prefix('"') else {
            continue;
        };
        let mut value = String::new();
        let mut escaped = false;
        for ch in after_quote.chars() {
            if escaped {
                value.push(ch);
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                let trimmed = value.trim();
                return (!trimmed.is_empty()).then(|| trimmed.to_string());
            } else {
                value.push(ch);
            }
        }
        return None;
    }
    None
}

fn read_json_creds(path: &Path) -> Option<(String, Option<String>)> {
    let raw = std::fs::read_to_string(path).ok()?;
    let id = extract_json_string(&raw, "client_id")?;
    let secret = extract_json_string(&raw, "client_secret");
    Some((id, secret))
}

fn read_dotenv_creds(path: &Path) -> Option<(String, Option<String>)> {
    let raw = std::fs::read_to_string(path).ok()?;
    let mut id = None;
    let mut secret = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let val = v.trim().trim_matches('"').trim_matches('\'').trim();
        if val.is_empty() {
            continue;
        }
        match k.trim() {
            "AIMEM_GOOGLE_CLIENT_ID" => id = Some(val.to_string()),
            "AIMEM_GOOGLE_CLIENT_SECRET" => secret = Some(val.to_string()),
            _ => {}
        }
    }
    Some((id?, secret))
}

fn main() {
    println!("cargo:rerun-if-env-changed=AIMEM_GOOGLE_CLIENT_ID");
    println!("cargo:rerun-if-env-changed=AIMEM_GOOGLE_CLIENT_SECRET");
    println!("cargo:rerun-if-changed=../../secrets/google_oauth.json");
    println!("cargo:rerun-if-changed=../../secrets/.env");

    if std::env::var("AIMEM_GOOGLE_CLIENT_ID")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return;
    }

    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let root = Path::new(&manifest_dir).join("..").join("..");
    let creds = read_json_creds(&root.join("secrets").join("google_oauth.json"))
        .or_else(|| read_dotenv_creds(&root.join("secrets").join(".env")));

    if let Some((id, secret)) = creds {
        println!("cargo:rustc-env=AIMEM_GOOGLE_CLIENT_ID={id}");
        if let Some(sec) = secret.filter(|s| !s.is_empty()) {
            println!("cargo:rustc-env=AIMEM_GOOGLE_CLIENT_SECRET={sec}");
        }
    }
}
