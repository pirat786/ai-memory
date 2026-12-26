use super::*;
use sha2::{Digest, Sha256};

const MB: u64 = 1024 * 1024;
fn dir() -> PathBuf {
    data_dir().join("graphs")
}
pub(super) fn path(id: &str) -> PathBuf {
    dir().join(format!("{:x}.sqlite", Sha256::digest(id.as_bytes())))
}
pub(super) fn lock() -> Result<fs::File> {
    fs::create_dir_all(dir())?;
    let f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir().join("cache.lock"))?;
    f.try_lock()
        .map_err(|_| fail("Another graph update is in progress"))?;
    Ok(f)
}
pub(super) fn budget() -> u64 {
    crate::db::load_config().graph_limit_mib.clamp(16, 8192) * MB
}

#[derive(Serialize)]
pub struct Storage {
    memory: u64,
    wal: u64,
    backups: u64,
    graphs: u64,
    limit: u64,
    total: u64,
    indexes: Vec<Stats>,
}
fn listed() -> Result<Vec<(PathBuf, Stats)>> {
    if !dir().is_dir() {
        return Ok(vec![]);
    }
    let mut result = Vec::new();
    for entry in fs::read_dir(dir())? {
        let entry = entry?;
        let p = entry.path();
        if !entry.file_type()?.is_file()
            || p.extension().is_none_or(|x| x != "sqlite")
            || !p
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            continue;
        }
        let info = stats(&p)?;
        if path(&info.project) == p {
            result.push((p, info));
        }
    }
    result.sort_by(|a, b| a.1.updated.cmp(&b.1.updated));
    Ok(result)
}
pub fn storage() -> Result<Storage> {
    let bytes = |name: &str| {
        fs::metadata(data_dir().join(name))
            .map(|m| m.len())
            .unwrap_or_default()
    };
    let memory = bytes("memory.db");
    let wal = bytes("memory.db-wal") + bytes("memory.db-shm");
    let backups = fs::read_dir(data_dir().join("backups"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum::<u64>();
    let indexes: Vec<_> = listed()?.into_iter().map(|(_, i)| i).collect();
    let graphs = indexes.iter().map(|i| i.bytes).sum::<u64>();
    Ok(Storage {
        memory,
        wal,
        backups,
        graphs,
        limit: budget(),
        total: memory + wal + backups + graphs,
        indexes,
    })
}
pub fn clear(id: &str) -> Result<()> {
    let _lock = lock()?;
    let p = path(id);
    if p.exists() && stats(&p)?.project == id {
        fs::remove_file(p)?;
        super::memcache::invalidate(id);
    }
    Ok(())
}
pub(super) fn trim(limit: u64, keep: Option<&Path>) -> Result<Vec<String>> {
    prune(listed()?, limit, keep)
}
fn prune(entries: Vec<(PathBuf, Stats)>, limit: u64, keep: Option<&Path>) -> Result<Vec<String>> {
    let mut total = entries.iter().map(|(_, s)| s.bytes).sum::<u64>();
    let mut removed = vec![];
    for (p, s) in entries {
        if total <= limit {
            break;
        }
        if Some(p.as_path()) == keep {
            continue;
        }
        fs::remove_file(p)?;
        total -= s.bytes;
        removed.push(s.project);
    }
    Ok(removed)
}
pub fn set_limit(mib: u64) -> Result<Vec<String>> {
    if !(16..=8192).contains(&mib) {
        return Err(fail("Graph limit must be 16–8192 MiB"));
    }
    let _lock = lock()?;
    let mut cfg = crate::db::load_config();
    cfg.graph_limit_mib = mib;
    crate::db::save_config(&mut cfg)?;
    trim(mib * MB, None)
}

#[cfg(test)]
#[test]
fn prune_removes_only_oldest_graphs_until_under_cap() {
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    fs::create_dir(&dir).unwrap();
    let mut entries = vec![];
    for id in ["one", "two", "three"] {
        let p = dir.join(id);
        fs::write(&p, "test").unwrap();
        entries.push((
            p,
            Stats {
                project: id.into(),
                root: "".into(),
                updated: "".into(),
                files: 1,
                symbols: 2,
                calls: 1,
                skipped: 0,
                bytes: 4,
            },
        ));
    }
    fs::write(dir.join("memory.db"), "keep").unwrap();
    let removed = prune(entries, 8, Some(&dir.join("three"))).unwrap();
    assert_eq!(removed, vec!["one"]);
    assert!(!dir.join("one").exists());
    for name in ["two", "three", "memory.db"] {
        assert!(dir.join(name).exists());
    }
    fs::remove_dir_all(dir).unwrap();
}
