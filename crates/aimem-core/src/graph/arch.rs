//! Universal, language-agnostic architectural analysis:
//! import graph, scope-aware symbol disambiguation, entry points,
//! frontend↔backend API/IPC links, config↔code references, traces, and impact.

use super::*;
use crate::db::Database;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

#[derive(Debug, Default, Clone)]
pub(super) struct FileArchFacts {
    pub imports: Vec<(String, String, u32)>,   // (target, symbol, line)
    pub endpoints: Vec<(String, String, String, u32)>, // (symbol, method, route, line)
    pub api_calls: Vec<(String, String, String, u32)>, // (symbol, method, route, line)
    pub config_refs: Vec<(String, u32)>,       // (key, line)
}

#[derive(Serialize, Debug, Clone)]
pub struct ResolvedRef {
    pub name: String,
    pub file: String,
    pub line: u32,
    pub confidence: String,
}

#[derive(Serialize, Debug, Clone)]
pub struct TraceEdge {
    pub direction: String,
    pub depth: usize,
    pub from: String,
    pub to: String,
    pub file: String,
    pub line: u32,
    pub confidence: String,
}

#[derive(Serialize, Debug)]
pub struct TraceReport {
    pub target: String,
    pub definitions: Vec<query::Item>,
    pub upstream: Vec<TraceEdge>,
    pub downstream: Vec<TraceEdge>,
    pub entry_points: Vec<String>,
}

#[derive(Serialize, Debug)]
pub struct ImpactReport {
    pub target: String,
    pub definitions: Vec<query::Item>,
    pub depth: usize,
    pub risk: String,
    pub risk_reason: String,
    pub callers: Vec<TraceEdge>,
    pub affected_files: Vec<String>,
    pub affected_modules: Vec<String>,
    pub affected_tests: Vec<String>,
    pub reached_endpoints: Vec<String>,
}

#[derive(Serialize, Debug, Clone)]
pub struct ModuleSummary {
    pub module: String,
    pub files: usize,
    pub symbols: usize,
    pub incoming_imports: usize,
    pub outgoing_imports: usize,
    pub role: String,
}

#[derive(Serialize, Debug, Clone)]
pub struct ApiLink {
    pub route: String,
    pub method: String,
    pub client_file: String,
    pub client_symbol: String,
    pub server_file: String,
    pub server_symbol: String,
}

#[derive(Serialize, Debug, Clone)]
pub struct ConfigLink {
    pub key: String,
    pub declared_in: Vec<String>,
    pub used_in: Vec<String>,
}

#[derive(Serialize, Debug)]
pub struct ArchitectureReport {
    pub total_files: usize,
    pub total_symbols: usize,
    pub total_imports: usize,
    pub resolved_imports: usize,
    pub modules: Vec<ModuleSummary>,
    pub module_edges: Vec<query::ModuleEdge>,
    pub entry_points: Vec<String>,
    pub api_links: Vec<ApiLink>,
    pub config_links: Vec<ConfigLink>,
    pub hubs: Vec<query::TreeHub>,
    pub unused_candidates: usize,
}

#[derive(Serialize, Debug)]
pub struct FileExplain {
    pub file: String,
    pub role: String,
    pub docs: String,
    pub symbols: Vec<query::TreeSymbol>,
    pub imports_internal: Vec<String>,
    pub imports_external: Vec<String>,
    pub imported_by: Vec<String>,
    pub callers: Vec<ResolvedRef>,
    pub callees: Vec<ResolvedRef>,
    pub endpoints: Vec<String>,
    pub api_calls: Vec<String>,
    pub config_keys: Vec<String>,
    pub tests: Vec<String>,
    pub memories: Vec<brief::BriefMemory>,
}

#[derive(Serialize, Debug)]
pub struct DependenciesReport {
    pub target: String,
    pub is_file: bool,
    pub resolved_file: Option<String>,
    pub incoming: Vec<ResolvedRef>,
    pub outgoing_internal: Vec<String>,
    pub outgoing_external: Vec<String>,
    pub callees: Vec<ResolvedRef>,
    pub api_links: Vec<ApiLink>,
    pub config_keys: Vec<String>,
}

// ─────────────────────────── Route & Token Helpers ───────────────────────────

fn extract_quoted_at(s: &str) -> Option<(String, &str)> {
    let bytes = s.as_bytes();
    let quote = *bytes.first()?;
    if quote != b'"' && quote != b'\'' && quote != b'`' {
        return None;
    }
    let mut escaped = false;
    for (i, ch) in s[1..].char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch as u8 == quote {
            return Some((s[1..=i].to_string(), &s[i + 2..]));
        }
    }
    None
}

fn find_first_quoted(s: &str) -> Option<String> {
    for (idx, ch) in s.char_indices() {
        if matches!(ch, '"' | '\'' | '`') {
            if let Some((val, _)) = extract_quoted_at(&s[idx..]) {
                return Some(val);
            }
        }
    }
    None
}

fn normalize_route(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("tauri://") {
        let name = rest.trim().to_ascii_lowercase();
        return (!name.is_empty()).then(|| format!("tauri://{name}"));
    }
    // Strip scheme+host if present, keeping path only.
    let without_origin = if let Some(after) = trimmed.find("://").map(|i| &trimmed[i + 3..]) {
        after.find('/').map(|i| &after[i..]).unwrap_or("/")
    } else {
        trimmed
    };
    // Strip query string and fragment.
    let path_only = without_origin
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    if !path_only.starts_with('/') {
        return None;
    }
    if path_only.len() > 160 || path_only.contains(' ') {
        return None;
    }
    // Collapse trailing slash (except root).
    let cleaned = if path_only.len() > 1 {
        path_only.trim_end_matches('/')
    } else {
        path_only
    };
    if cleaned.len() < 2 {
        return None;
    }
    // Filter obvious non-route strings (file paths with extensions or regexes).
    if cleaned.starts_with("//") || cleaned.contains("..") {
        return None;
    }
    let mut segs = Vec::new();
    for seg in cleaned.split('/').skip(1) {
        if seg.is_empty() {
            continue;
        }
        let is_param = seg.starts_with("${")
            || (seg.starts_with('{') && seg.ends_with('}'))
            || (seg.starts_with('<') && seg.ends_with('>'))
            || seg.starts_with(':');
        if is_param {
            segs.push("{}".to_string());
        } else {
            // Skip template literal fragments that aren't clean route segments.
            let norm: String = if let Some(idx) = seg.find("${") {
                if idx == 0 {
                    "{}".to_string()
                } else {
                    format!("{}{{}}", &seg[..idx].to_ascii_lowercase())
                }
            } else {
                seg.to_ascii_lowercase()
            };
            segs.push(norm);
        }
    }
    if segs.is_empty() {
        return None;
    }
    Some(format!("/{}", segs.join("/")))
}

fn join_route(prefix: &str, path: &str) -> String {
    let p = prefix.trim().trim_end_matches('/');
    let r = path.trim();
    if p.is_empty() {
        return r.to_string();
    }
    if r.is_empty() || r == "/" {
        return p.to_string();
    }
    if r.starts_with('/') {
        format!("{p}{r}")
    } else {
        format!("{p}/{r}")
    }
}

fn ident_prefix(s: &str) -> &str {
    let end = s
        .char_indices()
        .find(|(_, c)| !c.is_alphanumeric() && *c != '_')
        .map(|(i, _)| i)
        .unwrap_or(s.len());
    &s[..end]
}

fn is_env_key(s: &str) -> bool {
    let len = s.len();
    if !(2..=64).contains(&len) {
        return false;
    }
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() && first != '_' {
        return false;
    }
    let all_valid = s
        .chars()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    all_valid && s.chars().any(|c| c.is_ascii_uppercase())
}

fn symbol_at_or_before(sorted_syms: &[(String, u32)], line: u32) -> String {
    let idx = sorted_syms.partition_point(|(_, l)| *l <= line);
    if idx > 0 {
        sorted_syms[idx - 1].0.clone()
    } else {
        "<module>".to_string()
    }
}

fn symbol_at_or_after(sorted_syms: &[(String, u32)], line: u32) -> String {
    let idx = sorted_syms.partition_point(|(_, l)| *l < line);
    if idx < sorted_syms.len() && sorted_syms[idx].1 <= line + 12 {
        sorted_syms[idx].0.clone()
    } else {
        symbol_at_or_before(sorted_syms, line)
    }
}

fn parse_http_method(s: &str) -> Option<&'static str> {
    match s.to_ascii_lowercase().as_str() {
        "get" => Some("GET"),
        "post" => Some("POST"),
        "put" => Some("PUT"),
        "delete" | "del" => Some("DELETE"),
        "patch" => Some("PATCH"),
        "head" => Some("HEAD"),
        "options" => Some("OPTIONS"),
        "route" | "api_route" | "handle" | "handlefunc" | "any" | "all" => Some("ANY"),
        _ => None,
    }
}

fn extract_call_arg_string(line: &str, needle: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    let mut search_from = 0;
    while let Some(pos) = line[search_from..].find(needle) {
        let abs = search_from + pos;
        let after = &line[abs + needle.len()..];
        let trimmed = after.trim_start();
        if let Some((val, _)) = extract_quoted_at(trimmed) {
            out.push((val, abs));
        }
        search_from = abs + needle.len();
    }
    out
}

fn extract_env_keys_from_line(line: &str, line_no: u32, out: &mut Vec<(String, u32)>, seen: &mut HashSet<String>) {
    // Quoted forms: std::env::var("KEY"), os.getenv("KEY"), os.environ.get("KEY"), os.environ["KEY"], env!("KEY"), option_env!("KEY")
    for pattern in [
        "env::var(",
        "env::var_os(",
        "option_env!(",
        "env!(",
        "getenv(",
        "environ.get(",
        "environ[",
    ] {
        for (val, _) in extract_call_arg_string(line, pattern) {
            if is_env_key(&val) && seen.insert(val.clone()) {
                out.push((val, line_no));
            }
        }
    }
    // Dotted forms: process.env.KEY, import.meta.env.KEY
    for pattern in ["process.env.", "import.meta.env."] {
        let mut from = 0;
        while let Some(pos) = line[from..].find(pattern) {
            let abs = from + pos + pattern.len();
            let key = ident_prefix(&line[abs..]);
            if is_env_key(key) && seen.insert(key.to_string()) {
                out.push((key.to_string(), line_no));
            }
            from = abs;
        }
    }
}

fn extract_ts_invoke_calls(line: &str, sym: &str, line_no: u32, out: &mut Vec<(String, String, String, u32)>) {
    let mut from = 0;
    while let Some(pos) = line[from..].find("invoke") {
        let abs = from + pos;
        let before_ok = abs == 0
            || !line.as_bytes()[abs - 1].is_ascii_alphanumeric()
                && line.as_bytes()[abs - 1] != b'_';
        let after = &line[abs + 6..];
        let rest = if after.trim_start().starts_with('<') {
            // Skip generic type parameter like invoke<MyType>("cmd")
            match after.find('>') {
                Some(gt) => after[gt + 1..].trim_start(),
                None => "",
            }
        } else {
            after.trim_start()
        };
        if before_ok && rest.starts_with('(') {
            if let Some((cmd, _)) = extract_quoted_at(rest[1..].trim_start()) {
                let cmd_clean = cmd.trim();
                if !cmd_clean.is_empty()
                    && cmd_clean
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    out.push((
                        sym.to_string(),
                        "IPC".to_string(),
                        format!("tauri://{}", cmd_clean.to_ascii_lowercase()),
                        line_no,
                    ));
                }
            }
        }
        from = abs + 6;
    }
}

fn extract_http_client_calls(
    line: &str,
    sym: &str,
    line_no: u32,
    out: &mut Vec<(String, String, String, u32)>,
) {
    // Direct fetch("...") / fetch(`...`)
    let mut from = 0;
    while let Some(pos) = line[from..].find("fetch(") {
        let abs = from + pos;
        let before_ok = abs == 0
            || (!line.as_bytes()[abs - 1].is_ascii_alphanumeric()
                && line.as_bytes()[abs - 1] != b'_');
        if before_ok {
            let arg = line[abs + 6..].trim_start();
            if let Some((raw, _)) = extract_quoted_at(arg) {
                if let Some(route) = normalize_route(&raw) {
                    if looks_like_api_route(&route) {
                        out.push((sym.to_string(), "ANY".to_string(), route, line_no));
                    }
                }
            }
        }
        from = abs + 6;
    }
    // Client method calls: axios.get("/..."), api.post("/..."), http.put("/..."), client.delete("/..."), request.get("/...")
    for prefix in [
        "axios.",
        "api.",
        "http.",
        "client.",
        "apiClient.",
        "httpClient.",
        "request.",
    ] {
        let mut sfrom = 0;
        while let Some(pos) = line[sfrom..].find(prefix) {
            let abs = sfrom + pos + prefix.len();
            let rest = &line[abs..];
            let mname = ident_prefix(rest);
            if let Some(method) = parse_http_method(mname) {
                let after_m = rest[mname.len()..].trim_start();
                let after_gen = if after_m.starts_with('<') {
                    after_m.find('>').map(|i| after_m[i + 1..].trim_start()).unwrap_or("")
                } else {
                    after_m
                };
                if after_gen.starts_with('(') {
                    let arg = after_gen[1..].trim_start();
                    if let Some((raw, _)) = extract_quoted_at(arg) {
                        if let Some(route) = normalize_route(&raw) {
                            if looks_like_api_route(&route) {
                                out.push((sym.to_string(), method.to_string(), route, line_no));
                            }
                        }
                    }
                }
            }
            sfrom = abs;
        }
    }
    // Direct request("/api/...") helper
    for fn_name in ["apiRequest(", "apiFetch(", "request("] {
        let mut sfrom = 0;
        while let Some(pos) = line[sfrom..].find(fn_name) {
            let abs = sfrom + pos;
            let before_ok = abs == 0
                || (!line.as_bytes()[abs - 1].is_ascii_alphanumeric()
                    && line.as_bytes()[abs - 1] != b'_');
            if before_ok {
                let arg = line[abs + fn_name.len()..].trim_start();
                if let Some((raw, _)) = extract_quoted_at(arg) {
                    if let Some(route) = normalize_route(&raw) {
                        if looks_like_api_route(&route) {
                            out.push((sym.to_string(), "ANY".to_string(), route, line_no));
                        }
                    }
                }
            }
            sfrom = abs + fn_name.len();
        }
    }
}

fn looks_like_api_route(norm_route: &str) -> bool {
    if norm_route.starts_with("tauri://") {
        return true;
    }
    norm_route.starts_with('/') && norm_route.len() >= 2 && !norm_route.ends_with(".js")
        && !norm_route.ends_with(".ts")
        && !norm_route.ends_with(".css")
        && !norm_route.ends_with(".png")
        && !norm_route.ends_with(".svg")
        && !norm_route.ends_with(".ico")
        && !norm_route.ends_with(".html")
}

/// Extract imports, backend endpoints, frontend API/IPC calls, and env/config refs from any source file.
pub(super) fn extract_file_facts(
    path: &str,
    source: &str,
    symbols: &[(String, u32)],
) -> FileArchFacts {
    let mut facts = FileArchFacts::default();
    let ext = Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_test = query::is_test_path(path);
    let mut sorted_syms = symbols.to_vec();
    sorted_syms.sort_by_key(|(_, l)| *l);

    let mut router_prefix = String::new();
    let mut in_go_import_block = false;
    let mut seen_env = HashSet::new();
    let mut seen_api = HashSet::new();
    let mut seen_ep = HashSet::new();
    let mut seen_imp = HashSet::new();

    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx as u32 + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Skip pure comment lines (keep Rust #[...] and Python/TS @... attributes/decorators).
        if trimmed.starts_with("//") || trimmed.starts_with("/*") || trimmed.starts_with('*') {
            continue;
        }
        if ext == "py" && trimmed.starts_with('#') {
            continue;
        }

        // 1. Config / Env references (all languages)
        extract_env_keys_from_line(trimmed, line_no, &mut facts.config_refs, &mut seen_env);

        // 2. Imports per language family
        match ext.as_str() {
            "rs" => {
                if let Some(rest) = trimmed
                    .strip_prefix("pub ")
                    .or_else(|| trimmed.strip_prefix("pub(crate) "))
                    .or_else(|| trimmed.strip_prefix("pub(super) "))
                    .unwrap_or(trimmed)
                    .strip_prefix("use ")
                {
                    let cleaned = rest.trim_end_matches(';').trim();
                    let base = cleaned
                        .split('{')
                        .next()
                        .unwrap_or(cleaned)
                        .trim_end_matches("::")
                        .trim();
                    if base.starts_with("crate::")
                        || base.starts_with("super::")
                        || base.starts_with("self::")
                    {
                        if let Some((mod_part, sym_part)) = base.rsplit_once("::") {
                            let target = mod_part.to_string();
                            let sym = if sym_part == "*" {
                                String::new()
                            } else {
                                sym_part.split(" as ").next().unwrap_or(sym_part).trim().to_string()
                            };
                            if seen_imp.insert((target.clone(), sym.clone())) {
                                facts.imports.push((target, sym, line_no));
                            }
                            if seen_imp.insert((base.to_string(), String::new())) {
                                facts.imports.push((base.to_string(), String::new(), line_no));
                            }
                        }
                    } else if let Some(first) = base.split("::").next() {
                        let ext_crate = first.trim();
                        if !ext_crate.is_empty()
                            && seen_imp.insert((ext_crate.to_string(), String::new()))
                        {
                            facts.imports.push((ext_crate.to_string(), String::new(), line_no));
                        }
                    }
                } else if let Some(rest) = trimmed
                    .strip_prefix("pub ")
                    .or_else(|| trimmed.strip_prefix("pub(crate) "))
                    .or_else(|| trimmed.strip_prefix("pub(super) "))
                    .unwrap_or(trimmed)
                    .strip_prefix("mod ")
                {
                    let m = ident_prefix(rest.trim());
                    if !m.is_empty()
                        && rest.trim().ends_with(';')
                        && seen_imp.insert((format!("self::{m}"), String::new()))
                    {
                        facts.imports.push((format!("self::{m}"), String::new(), line_no));
                    }
                }
            }
            "py" => {
                if let Some(rest) = trimmed.strip_prefix("from ") {
                    if let Some((mod_name, imported)) = rest.split_once(" import ") {
                        let target = mod_name.trim().to_string();
                        for part in imported
                            .split('#')
                            .next()
                            .unwrap_or("")
                            .trim_matches(['(', ')'])
                            .split(',')
                        {
                            let sym = part
                                .trim()
                                .split(" as ")
                                .next()
                                .unwrap_or("")
                                .trim()
                                .to_string();
                            if !target.is_empty()
                                && sym != "*"
                                && seen_imp.insert((target.clone(), sym.clone()))
                            {
                                facts.imports.push((target.clone(), sym, line_no));
                            }
                        }
                        if !target.is_empty()
                            && seen_imp.insert((target.clone(), String::new()))
                        {
                            facts.imports.push((target, String::new(), line_no));
                        }
                    }
                } else if let Some(rest) = trimmed.strip_prefix("import ") {
                    for part in rest.split('#').next().unwrap_or("").split(',') {
                        let mod_name = part
                            .trim()
                            .split(" as ")
                            .next()
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        if !mod_name.is_empty()
                            && seen_imp.insert((mod_name.clone(), String::new()))
                        {
                            facts.imports.push((mod_name, String::new(), line_no));
                        }
                    }
                }
                if trimmed.contains("APIRouter(") && trimmed.contains("prefix=") {
                    if let Some(pos) = trimmed.find("prefix=") {
                        if let Some((val, _)) =
                            extract_quoted_at(trimmed[pos + 7..].trim_start())
                        {
                            router_prefix = val;
                        }
                    }
                }
            }
            "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "vue" | "svelte" => {
                if trimmed.starts_with("import ") || trimmed.starts_with("export ") {
                    if let Some((_, after_from)) = trimmed.split_once(" from ") {
                        if let Some((target, _)) = extract_quoted_at(after_from.trim_start()) {
                            let syms = if let Some((l, _)) = trimmed.split_once(" from ") {
                                extract_js_imported_symbols(l)
                            } else {
                                Vec::new()
                            };
                            if syms.is_empty() {
                                if seen_imp.insert((target.clone(), String::new())) {
                                    facts.imports.push((target, String::new(), line_no));
                                }
                            } else {
                                for s in syms {
                                    if seen_imp.insert((target.clone(), s.clone())) {
                                        facts.imports.push((target.clone(), s, line_no));
                                    }
                                }
                            }
                        }
                    } else if let Some(rest) = trimmed.strip_prefix("import ") {
                        let r = rest.trim_start();
                        if let Some((target, _)) = extract_quoted_at(r) {
                            if seen_imp.insert((target.clone(), String::new())) {
                                facts.imports.push((target, String::new(), line_no));
                            }
                        }
                    }
                }
                for req in ["require(", "import("] {
                    for (target, _) in extract_call_arg_string(trimmed, req) {
                        if seen_imp.insert((target.clone(), String::new())) {
                            facts.imports.push((target, String::new(), line_no));
                        }
                    }
                }
            }
            "go" => {
                if trimmed.starts_with("import (") {
                    in_go_import_block = true;
                } else if in_go_import_block {
                    if trimmed.starts_with(')') {
                        in_go_import_block = false;
                    } else if let Some(target) = find_first_quoted(trimmed) {
                        if seen_imp.insert((target.clone(), String::new())) {
                            facts.imports.push((target, String::new(), line_no));
                        }
                    }
                } else if let Some(rest) = trimmed.strip_prefix("import ") {
                    if let Some(target) = find_first_quoted(rest) {
                        if seen_imp.insert((target.clone(), String::new())) {
                            facts.imports.push((target, String::new(), line_no));
                        }
                    }
                }
            }
            "c" | "cc" | "cpp" | "h" | "hpp" => {
                if let Some(rest) = trimmed.strip_prefix("#include") {
                    if let Some((target, _)) = extract_quoted_at(rest.trim_start()) {
                        if seen_imp.insert((target.clone(), String::new())) {
                            facts.imports.push((target, String::new(), line_no));
                        }
                    }
                }
            }
            "java" | "kt" => {
                if let Some(rest) = trimmed.strip_prefix("import ") {
                    let target = rest.trim_end_matches(';').trim();
                    if !target.is_empty()
                        && seen_imp.insert((target.to_string(), String::new()))
                    {
                        facts.imports.push((target.to_string(), String::new(), line_no));
                    }
                }
            }
            "cs" => {
                if let Some(rest) = trimmed.strip_prefix("using ") {
                    if !rest.contains('(') {
                        let target = rest.trim_end_matches(';').trim();
                        if !target.is_empty()
                            && seen_imp.insert((target.to_string(), String::new()))
                        {
                            facts.imports.push((target.to_string(), String::new(), line_no));
                        }
                    }
                }
            }
            "rb" => {
                for (target, _) in extract_call_arg_string(trimmed, "require_relative ") {
                    if seen_imp.insert((target.clone(), String::new())) {
                        facts.imports.push((target, String::new(), line_no));
                    }
                }
            }
            "php" => {
                if let Some(rest) = trimmed.strip_prefix("use ") {
                    let target = rest.trim_end_matches(';').trim();
                    if !target.is_empty()
                        && seen_imp.insert((target.to_string(), String::new()))
                    {
                        facts.imports.push((target.to_string(), String::new(), line_no));
                    }
                }
            }
            _ => {}
        }

        if is_test {
            continue;
        }

        // 3. Backend endpoints & Tauri IPC commands
        if ext == "rs" {
            if trimmed.starts_with("#[tauri::command") {
                let sym = symbol_at_or_after(&sorted_syms, line_no);
                let route = format!("tauri://{}", sym.to_ascii_lowercase());
                if sym != "<module>" && seen_ep.insert(("IPC".to_string(), route.clone())) {
                    facts.endpoints.push((sym, "IPC".to_string(), route, line_no));
                }
            }
            for attr in ["#[get(", "#[post(", "#[put(", "#[delete(", "#[patch("] {
                if let Some(pos) = trimmed.find(attr) {
                    if let Some((raw, _)) =
                        extract_quoted_at(trimmed[pos + attr.len()..].trim_start())
                    {
                        if let Some(route) = normalize_route(&raw) {
                            let method = attr[2..attr.len() - 1].to_ascii_uppercase();
                            let sym = symbol_at_or_after(&sorted_syms, line_no);
                            if seen_ep.insert((method.clone(), route.clone())) {
                                facts.endpoints.push((sym, method, route, line_no));
                            }
                        }
                    }
                }
            }
            if let Some(pos) = trimmed.find(".route(") {
                if let Some((raw, _)) = extract_quoted_at(trimmed[pos + 7..].trim_start()) {
                    if let Some(route) = normalize_route(&raw) {
                        let sym = symbol_at_or_before(&sorted_syms, line_no);
                        if seen_ep.insert(("ANY".to_string(), route.clone())) {
                            facts.endpoints.push((sym, "ANY".to_string(), route, line_no));
                        }
                    }
                }
            }
        } else if ext == "py" && trimmed.starts_with('@') {
            if let Some(dot) = trimmed.find('.') {
                let after_dot = &trimmed[dot + 1..];
                let mname = ident_prefix(after_dot);
                if let Some(method) = parse_http_method(mname) {
                    let after_m = after_dot[mname.len()..].trim_start();
                    if after_m.starts_with('(') {
                        if let Some((raw, _)) = extract_quoted_at(after_m[1..].trim_start()) {
                            let full = join_route(&router_prefix, &raw);
                            if let Some(route) = normalize_route(&full) {
                                let sym = symbol_at_or_after(&sorted_syms, line_no);
                                if seen_ep.insert((method.to_string(), route.clone())) {
                                    facts.endpoints.push((
                                        sym,
                                        method.to_string(),
                                        route,
                                        line_no,
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        } else if matches!(ext.as_str(), "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs") {
            // Express / Fastify / Hono / Koa / NestJS server routes
            for obj in ["router.", "app.", "fastify.", "server."] {
                if let Some(pos) = trimmed.find(obj) {
                    let after = &trimmed[pos + obj.len()..];
                    let mname = ident_prefix(after);
                    if let Some(method) = parse_http_method(mname) {
                        let rest = after[mname.len()..].trim_start();
                        if rest.starts_with('(') {
                            if let Some((raw, _)) = extract_quoted_at(rest[1..].trim_start()) {
                                if let Some(route) = normalize_route(&raw) {
                                    let sym = symbol_at_or_before(&sorted_syms, line_no);
                                    if seen_ep.insert((method.to_string(), route.clone())) {
                                        facts.endpoints.push((
                                            sym,
                                            method.to_string(),
                                            route,
                                            line_no,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if trimmed.starts_with('@') {
                let dec = ident_prefix(&trimmed[1..]);
                if let Some(method) = parse_http_method(dec) {
                    let rest = trimmed[1 + dec.len()..].trim_start();
                    if rest.starts_with('(') {
                        if let Some((raw, _)) = extract_quoted_at(rest[1..].trim_start()) {
                            if let Some(route) = normalize_route(&raw) {
                                let sym = symbol_at_or_after(&sorted_syms, line_no);
                                if seen_ep.insert((method.to_string(), route.clone())) {
                                    facts.endpoints.push((
                                        sym,
                                        method.to_string(),
                                        route,
                                        line_no,
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        } else if ext == "go" {
            for pat in ["HandleFunc(", ".GET(", ".POST(", ".PUT(", ".DELETE(", ".PATCH("] {
                if let Some(pos) = trimmed.find(pat) {
                    if let Some((raw, _)) =
                        extract_quoted_at(trimmed[pos + pat.len()..].trim_start())
                    {
                        if let Some(route) = normalize_route(&raw) {
                            let method = if pat == "HandleFunc(" {
                                "ANY"
                            } else {
                                &pat[1..pat.len() - 1]
                            };
                            let sym = symbol_at_or_before(&sorted_syms, line_no);
                            if seen_ep.insert((method.to_string(), route.clone())) {
                                facts.endpoints.push((
                                    sym,
                                    method.to_string(),
                                    route,
                                    line_no,
                                ));
                            }
                        }
                    }
                }
            }
        } else if matches!(ext.as_str(), "java" | "kt" | "cs") {
            for pat in [
                "@GetMapping(",
                "@PostMapping(",
                "@PutMapping(",
                "@DeleteMapping(",
                "@RequestMapping(",
                "[HttpGet(",
                "[HttpPost(",
                "[HttpPut(",
                "[HttpDelete(",
            ] {
                if let Some(pos) = trimmed.find(pat) {
                    if let Some((raw, _)) =
                        extract_quoted_at(trimmed[pos + pat.len()..].trim_start())
                    {
                        if let Some(route) = normalize_route(&raw) {
                            let upper = pat.to_ascii_uppercase();
                            let method = if upper.contains("GET") {
                                "GET"
                            } else if upper.contains("POST") {
                                "POST"
                            } else if upper.contains("PUT") {
                                "PUT"
                            } else if upper.contains("DELETE") {
                                "DELETE"
                            } else {
                                "ANY"
                            };
                            let sym = symbol_at_or_after(&sorted_syms, line_no);
                            if seen_ep.insert((method.to_string(), route.clone())) {
                                facts.endpoints.push((
                                    sym,
                                    method.to_string(),
                                    route,
                                    line_no,
                                ));
                            }
                        }
                    }
                }
            }
        }

        // 4. Frontend / Client API & IPC calls
        if matches!(
            ext.as_str(),
            "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "vue" | "svelte"
        ) {
            let sym = symbol_at_or_before(&sorted_syms, line_no);
            let mut found = Vec::new();
            extract_ts_invoke_calls(trimmed, &sym, line_no, &mut found);
            extract_http_client_calls(trimmed, &sym, line_no, &mut found);
            for (s, m, r, l) in found {
                if seen_api.insert((m.clone(), r.clone(), s.clone())) {
                    facts.api_calls.push((s, m, r, l));
                }
            }
        }
    }

    facts
}

fn extract_js_imported_symbols(before_from: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let (Some(l), Some(r)) = (before_from.find('{'), before_from.find('}')) {
        if r > l {
            for item in before_from[l + 1..r].split(',') {
                let raw = item.trim().trim_start_matches("type ").trim();
                let name = raw.split(" as ").next().unwrap_or(raw).trim();
                if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    out.push(name.to_string());
                }
            }
        }
    }
    out
}

// ─────────────────────────── Import Graph Resolution ───────────────────────────

fn normalize_rel_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let norm = path.replace('\\', "/");
    for seg in norm.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

struct ImportGraph {
    files: HashSet<String>,
    outgoing: HashMap<String, Vec<String>>,
    incoming: HashMap<String, Vec<String>>,
    external: HashMap<String, Vec<String>>,
    imported_symbols: HashMap<(String, String), HashSet<String>>, // (from_file, sym_lower) -> target_files
    resolved_count: usize,
    total_count: usize,
}

fn try_candidate_file(files: &HashSet<String>, base: &str) -> Option<String> {
    if files.contains(base) {
        return Some(base.to_string());
    }
    for ext in [
        ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".vue", ".svelte", ".py", ".rs", ".go",
        ".h", ".hpp", ".c", ".cpp", ".java", ".kt", ".cs", ".rb", ".php",
    ] {
        let cand = format!("{base}{ext}");
        if files.contains(&cand) {
            return Some(cand);
        }
    }
    for idx in [
        "/index.ts",
        "/index.tsx",
        "/index.js",
        "/index.jsx",
        "/__init__.py",
        "/mod.rs",
    ] {
        let cand = format!("{base}{idx}");
        if files.contains(&cand) {
            return Some(cand);
        }
    }
    None
}

fn resolve_import_target(
    files: &HashSet<String>,
    by_suffix: &HashMap<String, Vec<String>>,
    from_file: &str,
    target: &str,
    symbol: &str,
) -> Option<String> {
    let from_dir = Path::new(from_file)
        .parent()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    let fam = query::lang_family(from_file);

    // Relative JS/TS/C/Ruby paths: ./foo, ../bar
    if target.starts_with("./") || target.starts_with("../") {
        let joined = normalize_rel_path(&format!("{from_dir}/{target}"));
        if let Some(hit) = try_candidate_file(files, &joined) {
            return Some(hit);
        }
        return None;
    }

    // Alias paths: @/foo, ~/foo
    if let Some(stripped) = target.strip_prefix("@/").or_else(|| target.strip_prefix("~/")) {
        let clean = normalize_rel_path(stripped);
        for cand in [
            clean.clone(),
            format!("src/{clean}"),
            format!("frontend/src/{clean}"),
            format!("app/src/{clean}"),
        ] {
            if let Some(hit) = try_candidate_file(files, &cand) {
                return Some(hit);
            }
        }
        if let Some(cands) = by_suffix.get(&clean.to_ascii_lowercase()) {
            if let Some(found) = cands
                .iter()
                .find(|p| query::lang_family(p) == fam && *p != from_file)
            {
                return Some(found.clone());
            }
        }
        return None;
    }

    // Rust paths: crate::a::b, super::a, self::a
    if from_file.ends_with(".rs") {
        if let Some(rest) = target.strip_prefix("self::") {
            let rel = rest.replace("::", "/");
            let joined = normalize_rel_path(&format!("{from_dir}/{rel}"));
            return try_candidate_file(files, &joined);
        }
        if let Some(rest) = target.strip_prefix("super::") {
            let parent_dir = Path::new(&from_dir)
                .parent()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let rel = rest.replace("::", "/");
            let joined = normalize_rel_path(&format!("{parent_dir}/{rel}"));
            return try_candidate_file(files, &joined);
        }
        if let Some(rest) = target.strip_prefix("crate::") {
            let crate_src = from_file
                .split_once("/src/")
                .map(|(prefix, _)| format!("{prefix}/src"))
                .unwrap_or_else(|| "src".to_string());
            let rel = rest.replace("::", "/");
            let joined = normalize_rel_path(&format!("{crate_src}/{rel}"));
            if let Some(hit) = try_candidate_file(files, &joined) {
                return Some(hit);
            }
            if let Some((parent, _)) = rel.rsplit_once('/') {
                let p_joined = normalize_rel_path(&format!("{crate_src}/{parent}"));
                return try_candidate_file(files, &p_joined);
            }
            return None;
        }
        return None;
    }

    // Python imports: .foo, ..pkg.mod, pkg.sub.mod
    if from_file.ends_with(".py") {
        let leading_dots = target.chars().take_while(|c| *c == '.').count();
        let rest = &target[leading_dots..];
        let base_dir = if leading_dots > 0 {
            let mut dir = from_dir.clone();
            for _ in 1..leading_dots {
                dir = Path::new(&dir)
                    .parent()
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
            }
            dir
        } else {
            String::new()
        };
        let rel = rest.replace('.', "/");
        if leading_dots > 0 {
            let full = normalize_rel_path(&format!("{base_dir}/{rel}"));
            if let Some(hit) = try_candidate_file(files, &full) {
                return Some(hit);
            }
            if !symbol.is_empty() {
                let with_sym = normalize_rel_path(&format!("{full}/{symbol}"));
                if let Some(hit) = try_candidate_file(files, &with_sym) {
                    return Some(hit);
                }
            }
        } else if !rel.is_empty() {
            if let Some(hit) = try_candidate_file(files, &rel) {
                return Some(hit);
            }
            if !symbol.is_empty() {
                if let Some(hit) = try_candidate_file(files, &format!("{rel}/{symbol}")) {
                    return Some(hit);
                }
            }
            if let Some(cands) = by_suffix.get(&rel.to_ascii_lowercase()) {
                if let Some(found) = cands
                    .iter()
                    .find(|p| p.ends_with(".py") && *p != from_file)
                {
                    return Some(found.clone());
                }
            }
            if !symbol.is_empty() {
                let sym_key = format!("{rel}/{symbol}").to_ascii_lowercase();
                if let Some(cands) = by_suffix.get(&sym_key) {
                    if let Some(found) = cands
                        .iter()
                        .find(|p| p.ends_with(".py") && *p != from_file)
                    {
                        return Some(found.clone());
                    }
                }
            }
        }
        return None;
    }

    // Fallback for C/C++ local headers, Go/Java/TS bare module suffixes
    let slash_key = target.replace("::", "/").replace('.', "/").to_ascii_lowercase();
    if let Some(hit) = try_candidate_file(files, target) {
        return Some(hit);
    }
    if !from_dir.is_empty() {
        let rel = normalize_rel_path(&format!("{from_dir}/{target}"));
        if let Some(hit) = try_candidate_file(files, &rel) {
            return Some(hit);
        }
    }
    if slash_key.contains('/') {
        if let Some(cands) = by_suffix.get(&slash_key) {
            if let Some(found) = cands
                .iter()
                .find(|p| query::lang_family(p) == fam && *p != from_file)
            {
                return Some(found.clone());
            }
        }
    }
    None
}

fn build_import_graph(c: &Connection) -> Result<ImportGraph> {
    let mut files = HashSet::new();
    let mut by_suffix: HashMap<String, Vec<String>> = HashMap::new();
    {
        let mut stmt = c.prepare("SELECT path FROM files")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in rows {
            let p = row?;
            let no_ext = Path::new(&p)
                .with_extension("")
                .to_string_lossy()
                .replace('\\', "/")
                .to_ascii_lowercase();
            let stripped = no_ext
                .strip_suffix("/__init__")
                .or_else(|| no_ext.strip_suffix("/mod"))
                .or_else(|| no_ext.strip_suffix("/index"))
                .unwrap_or(&no_ext)
                .to_string();
            let parts: Vec<&str> = stripped.split('/').collect();
            for start in 0..parts.len() {
                let suffix = parts[start..].join("/");
                if !suffix.is_empty() && (parts.len() - start <= 5) {
                    by_suffix.entry(suffix).or_default().push(p.clone());
                }
            }
            files.insert(p);
        }
    }

    let mut outgoing_set: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut incoming_set: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut external_set: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut imported_symbols: HashMap<(String, String), HashSet<String>> = HashMap::new();
    let mut total_count = 0usize;
    let mut resolved_count = 0usize;

    let has_imports = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='imports')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false);
    if has_imports {
        let mut stmt = c.prepare(
            "SELECT f.path, i.target, i.symbol FROM imports i JOIN files f ON f.id = i.file",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (from_file, target, symbol) = row?;
            total_count += 1;
            if let Some(resolved) =
                resolve_import_target(&files, &by_suffix, &from_file, &target, &symbol)
            {
                if resolved != from_file {
                    resolved_count += 1;
                    outgoing_set
                        .entry(from_file.clone())
                        .or_default()
                        .insert(resolved.clone());
                    incoming_set
                        .entry(resolved.clone())
                        .or_default()
                        .insert(from_file.clone());
                    if !symbol.is_empty() {
                        imported_symbols
                            .entry((from_file, symbol.to_ascii_lowercase()))
                            .or_default()
                            .insert(resolved);
                    }
                }
            } else {
                let pkg = target.split('/').next().unwrap_or(&target);
                let pkg = pkg.split("::").next().unwrap_or(pkg);
                let pkg = pkg.split('.').next().unwrap_or(pkg).trim();
                if !pkg.is_empty() {
                    external_set
                        .entry(from_file)
                        .or_default()
                        .insert(pkg.to_string());
                }
            }
        }
    }

    Ok(ImportGraph {
        files,
        outgoing: outgoing_set
            .into_iter()
            .map(|(k, v)| (k, v.into_iter().collect()))
            .collect(),
        incoming: incoming_set
            .into_iter()
            .map(|(k, v)| (k, v.into_iter().collect()))
            .collect(),
        external: external_set
            .into_iter()
            .map(|(k, v)| (k, v.into_iter().collect()))
            .collect(),
        imported_symbols,
        resolved_count,
        total_count,
    })
}

// ─────────────────────────── Scope-Aware Disambiguation ───────────────────────────

fn parent_module(path: &str) -> &str {
    path.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

fn classify_caller_confidence(
    graph: &ImportGraph,
    caller_file: &str,
    target_file: &str,
    target_name: &str,
    same_lang_def_count: usize,
) -> &'static str {
    if caller_file == target_file {
        return "same_file";
    }
    if graph
        .imported_symbols
        .get(&(caller_file.to_string(), target_name.to_ascii_lowercase()))
        .is_some_and(|s| s.contains(target_file))
    {
        return "imported";
    }
    if graph
        .outgoing
        .get(caller_file)
        .is_some_and(|list| list.iter().any(|p| p == target_file))
    {
        return "imported";
    }
    if query::lang_family(caller_file) == query::lang_family(target_file)
        && parent_module(caller_file) == parent_module(target_file)
    {
        return "same_module";
    }
    if same_lang_def_count <= 1 {
        return "unique";
    }
    "ambiguous"
}

fn scope_aware_callers(
    c: &Connection,
    graph: &ImportGraph,
    target_file: &str,
    target_name: &str,
    limit: usize,
) -> Result<Vec<(String, String, String, u32, &'static str)>> {
    let target_fam = query::lang_family(target_file);
    let same_lang_def_count: usize = {
        let mut stmt = c.prepare_cached("SELECT path FROM nodes JOIN files ON files.id=nodes.file WHERE name=?1")?;
        let count = stmt
            .query_map([target_name], |r| r.get::<_, String>(0))?
            .flatten()
            .filter(|p| query::lang_family(p) == target_fam)
            .count();
        count
    };
    let mut stmt = c.prepare_cached(
        "SELECT src, label, path, line FROM calls JOIN files ON files.id=calls.file
         WHERE dst=?1 ORDER BY path, line LIMIT 300",
    )?;
    let mut high = Vec::new();
    let mut fallback = Vec::new();
    for row in stmt.query_map([target_name], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, u32>(3)?,
        ))
    })? {
        let (src, label, caller_file, line) = row?;
        if query::lang_family(&caller_file) != target_fam {
            continue;
        }
        let conf = classify_caller_confidence(
            graph,
            &caller_file,
            target_file,
            target_name,
            same_lang_def_count,
        );
        if conf == "ambiguous" {
            fallback.push((src, label, caller_file, line, conf));
        } else {
            high.push((src, label, caller_file, line, conf));
        }
    }
    let mut out = high;
    if out.is_empty() {
        out = fallback;
    }
    out.truncate(limit);
    Ok(out)
}

fn scope_aware_callees(
    c: &Connection,
    graph: &ImportGraph,
    caller_file: &str,
    caller_name: &str,
    limit: usize,
) -> Result<Vec<(String, String, u32, &'static str)>> {
    let caller_fam = query::lang_family(caller_file);
    let mut stmt = c.prepare_cached(
        "SELECT DISTINCT dst, line FROM calls JOIN files ON files.id=calls.file
         WHERE path=?1 AND src=?2 ORDER BY line LIMIT 120",
    )?;
    let mut def_stmt = c.prepare_cached(
        "SELECT path, line FROM nodes JOIN files ON files.id=nodes.file WHERE name=?1 LIMIT 40",
    )?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for row in stmt.query_map(params![caller_file, caller_name], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?))
    })? {
        let (dst, _call_line) = row?;
        if !seen.insert(dst.to_ascii_lowercase()) {
            continue;
        }
        let defs: Vec<(String, u32)> = def_stmt
            .query_map([&dst], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?)))?
            .flatten()
            .filter(|(p, _)| query::lang_family(p) == caller_fam)
            .collect();
        if defs.is_empty() {
            continue;
        }
        let mut best: Option<(u8, String, u32, &'static str)> = None;
        for (def_file, def_line) in &defs {
            let conf =
                classify_caller_confidence(graph, caller_file, def_file, &dst, defs.len());
            let rank = match conf {
                "same_file" => 0,
                "imported" => 1,
                "same_module" => 2,
                "unique" => 3,
                _ => 4,
            };
            if best.as_ref().is_none_or(|b| rank < b.0) {
                best = Some((rank, def_file.clone(), *def_line, conf));
            }
        }
        if let Some((_, file, line, conf)) = best {
            out.push((dst, file, line, conf));
            if out.len() >= limit {
                break;
            }
        }
    }
    Ok(out)
}

fn infer_role(path: &str, endpoint_count: usize, incoming: usize, outgoing: usize) -> &'static str {
    let lower = path.to_ascii_lowercase();
    if query::is_test_path(&lower) {
        return "test";
    }
    if query::is_migration_path(&lower) {
        return "migration";
    }
    if endpoint_count > 0 || lower.contains("/routes/") || lower.contains("/routers/") || lower.contains("/api/") {
        return "api/handler";
    }
    let name = Path::new(&lower)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if matches!(name, "main.rs" | "main.py" | "main.ts" | "main.tsx" | "index.ts" | "index.tsx" | "app.py" | "app.tsx" | "server.ts" | "server.js" | "cli.py" | "cli.ts") {
        return "entrypoint";
    }
    if lower.contains("/components/") || lower.contains("/pages/") || lower.contains("/views/") || lower.ends_with(".tsx") || lower.ends_with(".vue") || lower.ends_with(".svelte") {
        return "ui";
    }
    if incoming >= 3 && outgoing == 0 {
        return "core-utility";
    }
    if incoming >= 3 {
        return "hub";
    }
    if outgoing >= 3 && incoming == 0 {
        return "orchestrator";
    }
    "module"
}

fn match_api_links(c: &Connection) -> Result<Vec<ApiLink>> {
    let has_ep = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='endpoints')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false);
    let has_api = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='api_calls')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false);
    if !has_ep || !has_api {
        return Ok(Vec::new());
    }
    let mut servers: HashMap<String, Vec<(String, String, String)>> = HashMap::new();
    {
        let mut stmt = c.prepare(
            "SELECT f.path, e.symbol, e.method, e.route FROM endpoints e JOIN files f ON f.id=e.file",
        )?;
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })? {
            let (file, sym, method, route) = row?;
            servers.entry(route).or_default().push((file, sym, method));
        }
    }
    let mut links = Vec::new();
    let mut seen = HashSet::new();
    {
        let mut stmt = c.prepare(
            "SELECT f.path, a.symbol, a.method, a.route FROM api_calls a JOIN files f ON f.id=a.file",
        )?;
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })? {
            let (cfile, csym, cmethod, route) = row?;
            if let Some(matches) = servers.get(&route) {
                for (sfile, ssym, smethod) in matches {
                    if cmethod == "ANY" || smethod == "ANY" || cmethod == *smethod {
                        let key = (route.clone(), cfile.clone(), sfile.clone(), ssym.clone());
                        if seen.insert(key) {
                            links.push(ApiLink {
                                route: route.clone(),
                                method: if smethod != "ANY" {
                                    smethod.clone()
                                } else {
                                    cmethod.clone()
                                },
                                client_file: cfile.clone(),
                                client_symbol: csym.clone(),
                                server_file: sfile.clone(),
                                server_symbol: ssym.clone(),
                            });
                        }
                    }
                }
            }
        }
    }
    links.sort_by(|a, b| a.route.cmp(&b.route).then(a.client_file.cmp(&b.client_file)));
    Ok(links)
}

fn scan_config_declarations(root: &Path, keys: &HashSet<String>) -> HashMap<String, Vec<String>> {
    let mut declared: HashMap<String, Vec<String>> = HashMap::new();
    if keys.is_empty() {
        return declared;
    }
    // Strictly skip secret files (.env, .env.local, secrets/) and only scan public manifests/examples.
    let candidates = [
        ".env.example",
        ".env.sample",
        ".env.template",
        "backend/.env.example",
        "frontend/.env.example",
        "docker-compose.yml",
        "docker-compose.yaml",
        "compose.yml",
        "compose.yaml",
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "tauri.conf.json",
        "app/tauri.conf.json",
        "src-tauri/tauri.conf.json",
    ];
    for rel in candidates {
        let full = root.join(rel);
        if !full.is_file() {
            continue;
        }
        let Ok(content) = fs::read_to_string(&full) else {
            continue;
        };
        for key in keys {
            if content.contains(key.as_str()) {
                declared.entry(key.clone()).or_default().push(rel.to_string());
            }
        }
    }
    declared
}

fn resolve_target_defs(c: &Connection, target: &str) -> Result<Vec<query::Item>> {
    if let Some((path_part, sym_part)) = target.trim().rsplit_once("::") {
        let p = path_part.trim().replace('\\', "/");
        let s = sym_part.trim().trim_end_matches("()");
        if !s.is_empty() && (p.contains('/') || p.contains('.')) {
            let mut stmt = c.prepare(
                "SELECT name, label, kind, path, line FROM nodes JOIN files ON files.id=nodes.file
                 WHERE lower(name)=lower(?1) AND (lower(path)=lower(?2) OR lower(path) LIKE ('%/' || lower(?2)))
                 ORDER BY length(path) ASC, line ASC LIMIT 12",
            )?;
            let rows: Vec<query::Item> = stmt
                .query_map(params![s, p], |r| {
                    Ok(query::Item {
                        name: r.get(0)?,
                        label: r.get(1)?,
                        kind: r.get(2)?,
                        file: r.get(3)?,
                        line: r.get(4)?,
                        lines: Vec::new(),
                    })
                })?
                .flatten()
                .collect();
            if !rows.is_empty() {
                return Ok(rows);
            }
        }
    }
    let view = query::query_db(c, target, 12, 0)?;
    Ok(view.definitions)
}

// ─────────────────────────── 5 Public Analyses ───────────────────────────

/// Scope-aware call chain trace upward (callers) and/or downward (callees).
pub fn trace(
    id: &str,
    target: &str,
    direction: &str,
    depth: usize,
    limit: usize,
) -> Result<TraceReport> {
    let c = read(&storage::path(id))?;
    let graph = build_import_graph(&c)?;
    let defs = resolve_target_defs(&c, target)?;
    let max_depth = depth.clamp(1, 8);
    let max_edges = limit.clamp(1, 100);
    let dir = direction.to_ascii_lowercase();
    let do_up = dir == "both" || dir == "up" || dir == "callers";
    let do_down = dir == "both" || dir == "down" || dir == "callees";

    let mut upstream = Vec::new();
    let mut downstream = Vec::new();
    let mut entry_points = BTreeSet::new();

    let ep_syms: HashSet<(String, String)> = c
        .prepare("SELECT f.path, e.symbol FROM endpoints e JOIN files f ON f.id=e.file")
        .ok()
        .map(|mut s| {
            s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .collect()
        })
        .unwrap_or_default();

    if do_up {
        let mut queue: VecDeque<(String, String, usize)> = defs
            .iter()
            .take(3)
            .map(|d| (d.file.clone(), d.name.clone(), 0))
            .collect();
        let mut seen = HashSet::new();
        while let Some((file, name, d)) = queue.pop_front() {
            if d >= max_depth || !seen.insert((file.clone(), name.to_ascii_lowercase())) {
                continue;
            }
            let callers = scope_aware_callers(&c, &graph, &file, &name, 16)?;
            if callers.is_empty() && (d > 0 || ep_syms.contains(&(file.clone(), name.clone()))) {
                entry_points.insert(format!("{file} {name}"));
            }
            for (src, label, cfile, line, conf) in callers {
                upstream.push(TraceEdge {
                    direction: "up".into(),
                    depth: d + 1,
                    from: label,
                    to: name.clone(),
                    file: cfile.clone(),
                    line,
                    confidence: conf.into(),
                });
                if ep_syms.contains(&(cfile.clone(), src.clone())) {
                    entry_points.insert(format!("{cfile} {src}"));
                }
                if upstream.len() >= max_edges {
                    break;
                }
                if src != "<module>" {
                    queue.push_back((cfile, src, d + 1));
                }
            }
            if upstream.len() >= max_edges {
                break;
            }
        }
    }

    if do_down {
        let mut queue: VecDeque<(String, String, usize)> = defs
            .iter()
            .take(3)
            .map(|d| (d.file.clone(), d.name.clone(), 0))
            .collect();
        let mut seen = HashSet::new();
        while let Some((file, name, d)) = queue.pop_front() {
            if d >= max_depth || !seen.insert((file.clone(), name.to_ascii_lowercase())) {
                continue;
            }
            let callees = scope_aware_callees(&c, &graph, &file, &name, 16)?;
            for (dst, dfile, dline, conf) in callees {
                downstream.push(TraceEdge {
                    direction: "down".into(),
                    depth: d + 1,
                    from: name.clone(),
                    to: dst.clone(),
                    file: dfile.clone(),
                    line: dline,
                    confidence: conf.into(),
                });
                if downstream.len() >= max_edges {
                    break;
                }
                queue.push_back((dfile, dst, d + 1));
            }
            if downstream.len() >= max_edges {
                break;
            }
        }
    }

    Ok(TraceReport {
        target: target.to_string(),
        definitions: defs,
        upstream,
        downstream,
        entry_points: entry_points.into_iter().collect(),
    })
}

/// Scope-aware impact analysis: affected callers, files, modules, tests, endpoints, and risk level.
pub fn impact_analysis(
    id: &str,
    target: &str,
    depth: usize,
    limit: usize,
) -> Result<ImpactReport> {
    let c = read(&storage::path(id))?;
    let graph = build_import_graph(&c)?;
    let defs = resolve_target_defs(&c, target)?;
    let max_depth = depth.clamp(1, 6);
    let max_callers = limit.clamp(1, 200);

    let ep_map: HashMap<(String, String), String> = c
        .prepare("SELECT f.path, e.symbol, e.method || ' ' || e.route FROM endpoints e JOIN files f ON f.id=e.file")
        .ok()
        .map(|mut s| {
            s.query_map([], |r| {
                Ok(((r.get::<_, String>(0)?, r.get::<_, String>(1)?), r.get::<_, String>(2)?))
            })
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .collect()
        })
        .unwrap_or_default();

    let mut queue: VecDeque<(String, String, usize)> = defs
        .iter()
        .take(5)
        .map(|d| (d.file.clone(), d.name.clone(), 0))
        .collect();
    let mut seen = HashSet::new();
    let mut callers = Vec::new();
    let mut affected_files = BTreeSet::new();
    let mut affected_modules = BTreeSet::new();
    let mut affected_tests = BTreeSet::new();
    let mut reached_endpoints = BTreeSet::new();

    for d in &defs {
        if let Some(ep) = ep_map.get(&(d.file.clone(), d.name.clone())) {
            reached_endpoints.insert(format!("{ep} ({})", d.file));
        }
    }

    while let Some((file, name, d)) = queue.pop_front() {
        if d >= max_depth || !seen.insert((file.clone(), name.to_ascii_lowercase())) {
            continue;
        }
        let hits = scope_aware_callers(&c, &graph, &file, &name, 40)?;
        for (src, label, cfile, line, conf) in hits {
            if query::is_test_path(&cfile) {
                affected_tests.insert(cfile.clone());
            } else {
                affected_files.insert(cfile.clone());
                affected_modules.insert(query::module_key(&cfile));
            }
            if let Some(ep) = ep_map.get(&(cfile.clone(), src.clone())) {
                reached_endpoints.insert(format!("{ep} ({cfile})"));
            }
            if callers.len() < max_callers {
                callers.push(TraceEdge {
                    direction: "up".into(),
                    depth: d + 1,
                    from: label,
                    to: name.clone(),
                    file: cfile.clone(),
                    line,
                    confidence: conf.into(),
                });
            }
            if src != "<module>" && seen.len() < 300 {
                queue.push_back((cfile, src, d + 1));
            }
        }
    }

    let n_files = affected_files.len();
    let n_mods = affected_modules.len();
    let n_eps = reached_endpoints.len();
    let n_tests = affected_tests.len();
    let (risk, risk_reason) = if n_eps > 0 && n_mods >= 2 {
        ("high", format!("reaches {n_eps} endpoint(s) across {n_mods} modules"))
    } else if n_files >= 6 || n_mods >= 3 {
        ("high", format!("affects {n_files} files across {n_mods} modules"))
    } else if n_files >= 2 && n_tests == 0 {
        ("medium", format!("affects {n_files} files with no detected tests"))
    } else if n_files >= 3 || n_eps > 0 {
        ("medium", format!("affects {n_files} files ({n_eps} endpoint(s))"))
    } else {
        ("low", format!("localized ({n_files} caller file(s), {n_tests} test file(s))"))
    };

    Ok(ImpactReport {
        target: target.to_string(),
        definitions: defs,
        depth: max_depth,
        risk: risk.into(),
        risk_reason,
        callers,
        affected_files: affected_files.into_iter().collect(),
        affected_modules: affected_modules.into_iter().collect(),
        affected_tests: affected_tests.into_iter().collect(),
        reached_endpoints: reached_endpoints.into_iter().collect(),
    })
}

/// High-level project architecture: modules, import edges, entry points, API/IPC links, config links, hubs.
pub fn architecture(root: &Path, id: &str, limit: usize) -> Result<ArchitectureReport> {
    let root = validate(root, id)?;
    let c = read(&storage::path(id))?;
    let graph = build_import_graph(&c)?;
    let t = query::build_tree(&c)?;
    let n = limit.clamp(1, 50);

    let mut mod_files: HashMap<String, usize> = HashMap::new();
    let mut mod_syms: HashMap<String, usize> = HashMap::new();
    {
        let mut stmt = c.prepare("SELECT path, (SELECT count(*) FROM nodes WHERE file=files.id) FROM files")?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?)))? {
            let (p, syms) = row?;
            if query::is_test_path(&p) || query::is_migration_path(&p) {
                continue;
            }
            let m = query::module_key(&p);
            *mod_files.entry(m.clone()).or_default() += 1;
            *mod_syms.entry(m).or_default() += syms;
        }
    }

    let mut mod_in: HashMap<String, usize> = HashMap::new();
    let mut mod_out: HashMap<String, usize> = HashMap::new();
    let mut edge_counts: HashMap<(String, String), usize> = HashMap::new();
    for (from, targets) in &graph.outgoing {
        if query::is_test_path(from) {
            continue;
        }
        let fm = query::module_key(from);
        for to in targets {
            if query::is_test_path(to) {
                continue;
            }
            let tm = query::module_key(to);
            if fm != tm {
                *mod_out.entry(fm.clone()).or_default() += 1;
                *mod_in.entry(tm.clone()).or_default() += 1;
                *edge_counts.entry((fm.clone(), tm)).or_default() += 1;
            }
        }
    }

    let mut ep_count_by_mod: HashMap<String, usize> = HashMap::new();
    let mut entry_points = BTreeSet::new();
    if let Ok(mut stmt) = c.prepare("SELECT DISTINCT f.path, e.method, e.route FROM endpoints e JOIN files f ON f.id=e.file") {
        if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))) {
            for (p, m, r) in rows.flatten() {
                *ep_count_by_mod.entry(query::module_key(&p)).or_default() += 1;
                if entry_points.len() < n * 2 {
                    entry_points.insert(format!("{p} [{m} {r}]"));
                }
            }
        }
    }
    for p in &graph.files {
        let lower = p.to_ascii_lowercase();
        if query::is_test_path(&lower) {
            continue;
        }
        let name = Path::new(&lower).file_name().and_then(|s| s.to_str()).unwrap_or("");
        if matches!(name, "main.rs" | "main.py" | "main.ts" | "main.tsx" | "app.py" | "server.ts" | "server.js" | "cli.py" | "cli.ts") {
            entry_points.insert(p.clone());
        }
    }

    let mut modules: Vec<ModuleSummary> = mod_files
        .into_iter()
        .map(|(m, files)| {
            let incoming = mod_in.get(&m).copied().unwrap_or(0);
            let outgoing = mod_out.get(&m).copied().unwrap_or(0);
            let eps = ep_count_by_mod.get(&m).copied().unwrap_or(0);
            let role = if eps > 0 {
                "api/service"
            } else if incoming >= 5 && outgoing <= 1 {
                "foundation"
            } else if outgoing >= 3 && incoming == 0 {
                "entrypoint/orchestrator"
            } else {
                "domain"
            };
            ModuleSummary {
                symbols: mod_syms.get(&m).copied().unwrap_or(0),
                module: m,
                files,
                incoming_imports: incoming,
                outgoing_imports: outgoing,
                role: role.into(),
            }
        })
        .collect();
    modules.sort_by(|a, b| (b.files + b.incoming_imports).cmp(&(a.files + a.incoming_imports)));
    modules.truncate(n);

    let mut module_edges: Vec<query::ModuleEdge> = edge_counts
        .into_iter()
        .map(|((from, to), count)| query::ModuleEdge { from, to, count })
        .collect();
    module_edges.sort_by(|a, b| b.count.cmp(&a.count));
    module_edges.truncate(n);

    let mut api_links = match_api_links(&c)?;
    api_links.truncate(n * 2);

    let mut used_by_key: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    if let Ok(mut stmt) = c.prepare("SELECT c.key, f.path FROM config_refs c JOIN files f ON f.id=c.file") {
        if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
            for (key, p) in rows.flatten() {
                used_by_key.entry(key).or_default().insert(p);
            }
        }
    }
    let all_keys: HashSet<String> = used_by_key.keys().cloned().collect();
    let declared = scan_config_declarations(&root, &all_keys);
    let mut config_links: Vec<ConfigLink> = used_by_key
        .into_iter()
        .map(|(key, used)| ConfigLink {
            declared_in: declared.get(&key).cloned().unwrap_or_default(),
            key,
            used_in: used.into_iter().take(6).collect(),
        })
        .collect();
    config_links.sort_by(|a, b| b.used_in.len().cmp(&a.used_in.len()).then(a.key.cmp(&b.key)));
    config_links.truncate(n * 2);

    let unused_candidates = review::review(&root, id, "unused", None, 200)
        .map(|v| v.len())
        .unwrap_or(0);

    Ok(ArchitectureReport {
        total_files: t.total_files,
        total_symbols: t.total_symbols,
        total_imports: graph.total_count,
        resolved_imports: graph.resolved_count,
        modules,
        module_edges,
        entry_points: entry_points.into_iter().take(n).collect(),
        api_links,
        config_links,
        hubs: t.hubs.into_iter().take(n).collect(),
        unused_candidates,
    })
}

/// Explain a single file's role, docs, symbols, imports, reverse importers, endpoints, config keys, tests, and memories.
pub fn explain_file(
    _root: &Path,
    id: &str,
    target: &str,
    db: Option<&Database>,
) -> Result<FileExplain> {
    let c = read(&storage::path(id))?;
    let graph = build_import_graph(&c)?;
    let norm = target.trim().replace('\\', "/");
    let resolved: String = c
        .query_row(
            "SELECT path FROM files
             WHERE lower(path)=lower(?1) OR lower(path) LIKE ('%/' || lower(?1))
             ORDER BY length(path) ASC LIMIT 1",
            [&norm],
            |r| r.get(0),
        )
        .map_err(|_| fail(format!("File not found in code index: {target}")))?;

    let docs: String = c
        .query_row(
            "SELECT COALESCE(d.docs, '') FROM files f LEFT JOIN file_docs d ON d.file=f.id WHERE f.path=?1",
            [&resolved],
            |r| r.get(0),
        )
        .unwrap_or_default();
    let docs_summary: String = docs
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(280)
        .collect();

    let symbols = query::build_file_symbols(&c, &resolved)?;
    let imports_internal = graph.outgoing.get(&resolved).cloned().unwrap_or_default();
    let imports_external = graph.external.get(&resolved).cloned().unwrap_or_default();
    let imported_by = graph.incoming.get(&resolved).cloned().unwrap_or_default();

    let endpoints: Vec<String> = c
        .prepare("SELECT e.method, e.route, e.symbol FROM endpoints e JOIN files f ON f.id=e.file WHERE f.path=?1 ORDER BY e.line")
        .ok()
        .map(|mut s| {
            s.query_map([&resolved], |r| {
                Ok(format!(
                    "{} {} ({})",
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?
                ))
            })
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .collect()
        })
        .unwrap_or_default();

    let api_calls: Vec<String> = c
        .prepare("SELECT a.method, a.route, a.symbol FROM api_calls a JOIN files f ON f.id=a.file WHERE f.path=?1 ORDER BY a.line")
        .ok()
        .map(|mut s| {
            s.query_map([&resolved], |r| {
                Ok(format!(
                    "{} {} ({})",
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?
                ))
            })
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .collect()
        })
        .unwrap_or_default();

    let config_keys: Vec<String> = c
        .prepare("SELECT DISTINCT c.key FROM config_refs c JOIN files f ON f.id=c.file WHERE f.path=?1 ORDER BY c.key")
        .ok()
        .map(|mut s| {
            s.query_map([&resolved], |r| r.get::<_, String>(0))
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .collect()
        })
        .unwrap_or_default();

    let mut callers = Vec::new();
    let mut seen_callers = HashSet::new();
    let mut tests = BTreeSet::new();
    for sym in symbols.iter().filter(|s| s.name != "<module>").take(8) {
        for (src, _label, cfile, line, conf) in scope_aware_callers(&c, &graph, &resolved, &sym.name, 6)? {
            if cfile == resolved {
                continue;
            }
            if query::is_test_path(&cfile) {
                tests.insert(cfile);
                continue;
            }
            if seen_callers.insert((cfile.clone(), src.clone())) && callers.len() < 12 {
                callers.push(ResolvedRef {
                    name: src,
                    file: cfile,
                    line,
                    confidence: conf.into(),
                });
            }
        }
    }

    let mut callees = Vec::new();
    let mut seen_callees = HashSet::new();
    for sym in symbols.iter().filter(|s| s.name != "<module>").take(8) {
        for (dst, dfile, dline, conf) in scope_aware_callees(&c, &graph, &resolved, &sym.name, 6)? {
            if dfile == resolved {
                continue;
            }
            if seen_callees.insert((dfile.clone(), dst.clone())) && callees.len() < 12 {
                callees.push(ResolvedRef {
                    name: dst,
                    file: dfile,
                    line: dline,
                    confidence: conf.into(),
                });
            }
        }
    }

    let memories = db
        .and_then(|store| store.memories_for_code(id, "", &[resolved.clone()], 5).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|(m, via)| brief::BriefMemory {
            id: m.id.get(..8).unwrap_or(&m.id).to_string(),
            kind: m.kind,
            via,
            content: m.content.chars().take(160).collect(),
        })
        .collect();

    let role = infer_role(
        &resolved,
        endpoints.len(),
        imported_by.len(),
        imports_internal.len(),
    )
    .into();

    Ok(FileExplain {
        file: resolved,
        role,
        docs: docs_summary,
        symbols: symbols.into_iter().take(20).collect(),
        imports_internal,
        imports_external,
        imported_by,
        callers,
        callees,
        endpoints,
        api_calls,
        config_keys,
        tests: tests.into_iter().take(8).collect(),
        memories,
    })
}

/// Incoming and outgoing dependencies (imports, scope-aware calls, API/IPC links, config keys) for a file or symbol.
pub fn dependencies(id: &str, target: &str, _depth: usize, limit: usize) -> Result<DependenciesReport> {
    let c = read(&storage::path(id))?;
    let graph = build_import_graph(&c)?;
    let n = limit.clamp(1, 100);
    let norm = target.trim().replace('\\', "/");

    let resolved_file: Option<String> = c
        .query_row(
            "SELECT path FROM files
             WHERE lower(path)=lower(?1) OR lower(path) LIKE ('%/' || lower(?1))
             ORDER BY length(path) ASC LIMIT 1",
            [&norm],
            |r| r.get(0),
        )
        .ok();

    let all_api = match_api_links(&c).unwrap_or_default();

    if let Some(file) = resolved_file {
        let incoming: Vec<ResolvedRef> = graph
            .incoming
            .get(&file)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .take(n)
            .map(|p| ResolvedRef {
                name: "import".into(),
                file: p,
                line: 1,
                confidence: "imported".into(),
            })
            .collect();
        let outgoing_internal: Vec<String> = graph
            .outgoing
            .get(&file)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .take(n)
            .collect();
        let outgoing_external: Vec<String> = graph
            .external
            .get(&file)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .take(n)
            .collect();
        let api_links: Vec<ApiLink> = all_api
            .into_iter()
            .filter(|l| l.client_file == file || l.server_file == file)
            .take(n)
            .collect();
        let config_keys: Vec<String> = c
            .prepare("SELECT DISTINCT c.key FROM config_refs c JOIN files f ON f.id=c.file WHERE f.path=?1 ORDER BY c.key")
            .ok()
            .map(|mut s| {
                s.query_map([&file], |r| r.get::<_, String>(0))
                    .ok()
                    .into_iter()
                    .flatten()
                    .flatten()
                    .collect()
            })
            .unwrap_or_default();
        return Ok(DependenciesReport {
            target: target.to_string(),
            is_file: true,
            resolved_file: Some(file),
            incoming,
            outgoing_internal,
            outgoing_external,
            callees: Vec::new(),
            api_links,
            config_keys,
        });
    }

    let defs = resolve_target_defs(&c, target)?;
    let mut incoming = Vec::new();
    let mut callees = Vec::new();
    let mut out_files = BTreeSet::new();
    let mut ext_deps = BTreeSet::new();
    let mut cfg_keys = BTreeSet::new();
    let mut api_links = Vec::new();

    for def in defs.iter().take(3) {
        for (src, _label, cfile, line, conf) in scope_aware_callers(&c, &graph, &def.file, &def.name, n)? {
            incoming.push(ResolvedRef {
                name: src,
                file: cfile,
                line,
                confidence: conf.into(),
            });
        }
        for (dst, dfile, dline, conf) in scope_aware_callees(&c, &graph, &def.file, &def.name, n)? {
            callees.push(ResolvedRef {
                name: dst,
                file: dfile,
                line: dline,
                confidence: conf.into(),
            });
        }
        for p in graph.outgoing.get(&def.file).into_iter().flatten() {
            out_files.insert(p.clone());
        }
        for e in graph.external.get(&def.file).into_iter().flatten() {
            ext_deps.insert(e.clone());
        }
        if let Ok(mut stmt) = c.prepare_cached("SELECT DISTINCT c.key FROM config_refs c JOIN files f ON f.id=c.file WHERE f.path=?1") {
            if let Ok(rows) = stmt.query_map([&def.file], |r| r.get::<_, String>(0)) {
                for k in rows.flatten() {
                    cfg_keys.insert(k);
                }
            }
        }
        for l in &all_api {
            if (l.client_file == def.file && l.client_symbol == def.name)
                || (l.server_file == def.file && l.server_symbol == def.name)
            {
                api_links.push(l.clone());
            }
        }
    }
    incoming.truncate(n);
    callees.truncate(n);

    Ok(DependenciesReport {
        target: target.to_string(),
        is_file: false,
        resolved_file: defs.first().map(|d| d.file.clone()),
        incoming,
        outgoing_internal: out_files.into_iter().take(n).collect(),
        outgoing_external: ext_deps.into_iter().take(n).collect(),
        callees,
        api_links,
        config_keys: cfg_keys.into_iter().take(n).collect(),
    })
}

// ─────────────────────────── Human Formatters ───────────────────────────

pub fn format_trace(r: &TraceReport) -> String {
    let mut out = format!("Trace: {}\n", r.target);
    if !r.definitions.is_empty() {
        out.push_str("Definitions:\n");
        for d in r.definitions.iter().take(5) {
            out.push_str(&format!("  {} {}  {}:{}\n", d.kind, d.label, d.file, d.line));
        }
    }
    if !r.upstream.is_empty() {
        out.push_str("\nUpstream (callers):\n");
        for e in &r.upstream {
            out.push_str(&format!(
                "  [d{}] {} -> {}  {}:{} [{}]\n",
                e.depth, e.from, e.to, e.file, e.line, e.confidence
            ));
        }
    }
    if !r.downstream.is_empty() {
        out.push_str("\nDownstream (callees):\n");
        for e in &r.downstream {
            out.push_str(&format!(
                "  [d{}] {} -> {}  {}:{} [{}]\n",
                e.depth, e.from, e.to, e.file, e.line, e.confidence
            ));
        }
    }
    if !r.entry_points.is_empty() {
        out.push_str("\nEntry points:\n");
        for ep in &r.entry_points {
            out.push_str(&format!("  {ep}\n"));
        }
    }
    out
}

pub fn format_impact(r: &ImpactReport) -> String {
    let mut out = format!(
        "Impact: {} | risk={} ({})\n",
        r.target,
        r.risk.to_ascii_uppercase(),
        r.risk_reason
    );
    if !r.definitions.is_empty() {
        out.push_str("Definitions:\n");
        for d in r.definitions.iter().take(5) {
            out.push_str(&format!("  {} {}  {}:{}\n", d.kind, d.label, d.file, d.line));
        }
    }
    if !r.callers.is_empty() {
        out.push_str(&format!("\nCallers (depth <= {}):\n", r.depth));
        for e in &r.callers {
            out.push_str(&format!(
                "  [d{}] {} -> {}  {}:{} [{}]\n",
                e.depth, e.from, e.to, e.file, e.line, e.confidence
            ));
        }
    }
    if !r.affected_modules.is_empty() {
        out.push_str(&format!(
            "\nAffected modules ({}): {}\n",
            r.affected_modules.len(),
            r.affected_modules.join(", ")
        ));
    }
    if !r.reached_endpoints.is_empty() {
        out.push_str("\nReached endpoints:\n");
        for ep in &r.reached_endpoints {
            out.push_str(&format!("  {ep}\n"));
        }
    }
    if !r.affected_tests.is_empty() {
        out.push_str("\nAffected tests:\n");
        for t in &r.affected_tests {
            out.push_str(&format!("  {t}\n"));
        }
    }
    out
}

pub fn format_architecture(r: &ArchitectureReport) -> String {
    let mut out = format!(
        "Architecture: {} files, {} symbols, {} imports ({} internal resolved)\n",
        r.total_files, r.total_symbols, r.total_imports, r.resolved_imports
    );
    if !r.modules.is_empty() {
        out.push_str("\nModules:\n");
        for m in &r.modules {
            out.push_str(&format!(
                "  {} ({} files, {} syms, in={}, out={}) [{}]\n",
                m.module, m.files, m.symbols, m.incoming_imports, m.outgoing_imports, m.role
            ));
        }
    }
    if !r.module_edges.is_empty() {
        out.push_str("\nImport dependencies:\n");
        for e in &r.module_edges {
            out.push_str(&format!("  {} -> {} ({})\n", e.from, e.to, e.count));
        }
    }
    if !r.entry_points.is_empty() {
        out.push_str("\nEntry points:\n");
        for ep in &r.entry_points {
            out.push_str(&format!("  {ep}\n"));
        }
    }
    if !r.api_links.is_empty() {
        out.push_str("\nFrontend <-> Backend links:\n");
        for l in &r.api_links {
            out.push_str(&format!(
                "  {} {} : {} -> {} ({})\n",
                l.method, l.route, l.client_file, l.server_file, l.server_symbol
            ));
        }
    }
    if !r.config_links.is_empty() {
        out.push_str("\nConfig <-> Code links:\n");
        for c in &r.config_links {
            let decl = if c.declared_in.is_empty() {
                "undeclared".to_string()
            } else {
                c.declared_in.join(", ")
            };
            out.push_str(&format!("  {} [{decl}] -> {}\n", c.key, c.used_in.join(", ")));
        }
    }
    out.push_str(&format!("\nUnused candidates: {}\n", r.unused_candidates));
    out
}

pub fn format_explain(r: &FileExplain) -> String {
    let mut out = format!("File: {} [{}]\n", r.file, r.role);
    if !r.docs.is_empty() {
        out.push_str(&format!("Summary: {}\n", r.docs));
    }
    if !r.symbols.is_empty() {
        let names: Vec<String> = r
            .symbols
            .iter()
            .take(12)
            .map(|s| format!("{}({})", s.name, s.line))
            .collect();
        out.push_str(&format!("Symbols: {}\n", names.join(", ")));
    }
    if !r.imports_internal.is_empty() {
        out.push_str(&format!("Imports (internal): {}\n", r.imports_internal.join(", ")));
    }
    if !r.imports_external.is_empty() {
        out.push_str(&format!("Imports (external): {}\n", r.imports_external.join(", ")));
    }
    if !r.imported_by.is_empty() {
        out.push_str(&format!("Imported by: {}\n", r.imported_by.join(", ")));
    }
    if !r.endpoints.is_empty() {
        out.push_str(&format!("Endpoints: {}\n", r.endpoints.join(", ")));
    }
    if !r.api_calls.is_empty() {
        out.push_str(&format!("API/IPC calls: {}\n", r.api_calls.join(", ")));
    }
    if !r.config_keys.is_empty() {
        out.push_str(&format!("Config keys: {}\n", r.config_keys.join(", ")));
    }
    if !r.callers.is_empty() {
        out.push_str("Callers:\n");
        for c in &r.callers {
            out.push_str(&format!("  {}  {}:{} [{}]\n", c.name, c.file, c.line, c.confidence));
        }
    }
    if !r.callees.is_empty() {
        out.push_str("Callees:\n");
        for c in &r.callees {
            out.push_str(&format!("  {}  {}:{} [{}]\n", c.name, c.file, c.line, c.confidence));
        }
    }
    if !r.tests.is_empty() {
        out.push_str(&format!("Tests: {}\n", r.tests.join(", ")));
    }
    if !r.memories.is_empty() {
        out.push_str("Memories:\n");
        for m in &r.memories {
            out.push_str(&format!("  [{}#{}] ({}) {}\n", m.kind, m.id, m.via, m.content));
        }
    }
    out
}

pub fn format_dependencies(r: &DependenciesReport) -> String {
    let mut out = format!("Dependencies: {}\n", r.target);
    if !r.incoming.is_empty() {
        out.push_str("Incoming:\n");
        for i in &r.incoming {
            out.push_str(&format!("  {}  {}:{} [{}]\n", i.name, i.file, i.line, i.confidence));
        }
    }
    if !r.outgoing_internal.is_empty() {
        out.push_str(&format!("Outgoing files: {}\n", r.outgoing_internal.join(", ")));
    }
    if !r.outgoing_external.is_empty() {
        out.push_str(&format!("External deps: {}\n", r.outgoing_external.join(", ")));
    }
    if !r.callees.is_empty() {
        out.push_str("Callees:\n");
        for c in &r.callees {
            out.push_str(&format!("  {}  {}:{} [{}]\n", c.name, c.file, c.line, c.confidence));
        }
    }
    if !r.api_links.is_empty() {
        out.push_str("API/IPC links:\n");
        for l in &r.api_links {
            out.push_str(&format!("  {} {} : {} <-> {}\n", l.method, l.route, l.client_file, l.server_file));
        }
    }
    if !r.config_keys.is_empty() {
        out.push_str(&format!("Config keys: {}\n", r.config_keys.join(", ")));
    }
    out
}
