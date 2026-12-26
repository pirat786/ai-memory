use super::*;
use std::fs;
use uuid::Uuid;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("aimem-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn open(&self) -> Database {
        let db = Database::open(&self.0.join("demo.db")).unwrap();
        db.ensure_project("local/demo", "demo", None).unwrap();
        db
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn punctuation_scope_and_fallback() {
    let f = Fixture::new();
    let db = f.open();
    db.add_memory(
        "local/demo",
        "note",
        "AGENTS.md README.md ai-memory config.json drive.appdata C++",
        "",
        "test",
    )
    .unwrap();
    for q in [
        "AGENTS.md",
        "README.md",
        "ai-memory",
        "config.json",
        "drive.appdata",
        "++",
        "onfig",
        "\"AGENTS.md\"",
    ] {
        assert_eq!(
            db.search_memories(q, Some("local/demo"), 10).unwrap().len(),
            1,
            "{q}"
        );
        assert!(db
            .search_memories(q, Some("elsewhere"), 10)
            .unwrap()
            .is_empty());
    }
}

#[test]
fn ranking_considers_older_rows_and_respects_budget() {
    let f = Fixture::new();
    let db = f.open();
    db.add_memory("local/demo", "note", "Решение про БД", "", "test")
        .unwrap();
    for i in 0..35 {
        db.add_memory("local/demo", "note", &format!("other {i}"), "", "test")
            .unwrap();
    }
    db.add_memory(
        "local/demo",
        "note",
        "Решение про БД legacy",
        "status:resolved",
        "test",
    )
    .unwrap();
    db.add_memory("local/demo", "note", "always", "pinned", "test")
        .unwrap();
    let p = db
        .context_for_query("local/demo", 12000, "решение")
        .unwrap();
    assert_eq!(p.entries[0].snippet, "always");
    assert_eq!(
        p.entries
            .iter()
            .find(|e| !e.omitted && e.snippet != "always")
            .unwrap()
            .snippet,
        "Решение про БД"
    );
    assert_eq!(p.omitted_count, 8);
    assert!(!p.rendered.contains("legacy"));
    for limit in [1, 10, 110, 350, 12000] {
        let p = db.build_context_preview("local/demo", limit).unwrap();
        assert_eq!(p.used_chars, p.rendered.chars().count());
        assert!(p.used_chars <= limit);
    }
}

#[test]
fn stale_config_cannot_overwrite_changes_or_corruption() {
    let f = Fixture::new();
    let path = f.0.join("config.json");
    let mut a = AppConfig::default();
    save_at(&mut a, &path).unwrap();
    let mut b = a.clone();
    a.auto_sync = false;
    save_at(&mut a, &path).unwrap();
    assert!(save_at(&mut b, &path).is_err());
    fs::write(&path, "{").unwrap();
    assert!(save_at(&mut AppConfig::default(), &path).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), "{");
}

#[test]
fn backup_preserves_wal_and_stale_snapshot_cannot_revive_deletion() {
    let f = Fixture::new();
    let mut db = f.open();
    let m = db
        .add_memory("local/demo", "note", "before", "", "test")
        .unwrap();
    let before = db.export_snapshot("first").unwrap();
    let path = db.backup("daily").unwrap();
    assert_eq!(path, db.backup("daily").unwrap());
    db.soft_delete_memory(&m.id).unwrap();
    assert!(db
        .update_memory(&m.id, None, Some("from stale editor"), None)
        .unwrap()
        .is_none());
    assert_eq!(db.gc_deleted(0).unwrap(), 1);
    assert_eq!(db.gc_deleted(0).unwrap(), 0);
    db.merge_snapshot(&before).unwrap();
    assert_eq!(db.count_memories().unwrap(), 0);
    let restored = Database::open_read_only(&path).unwrap();
    assert_eq!(
        restored.get_memory(&m.id).unwrap().unwrap().content,
        "before"
    );
}

#[test]
fn upload_hash_excludes_later_writes_and_device_metadata() {
    use crate::sync::snapshot_hash;
    let f = Fixture::new();
    let db = f.open();
    let snap = db.export_snapshot("first").unwrap();
    let hash = snapshot_hash(&snap).unwrap();
    assert_eq!(
        hash,
        snapshot_hash(&db.export_snapshot("second").unwrap()).unwrap()
    );
    f.open()
        .add_memory("local/demo", "note", "during upload", "", "test")
        .unwrap();
    assert_eq!(hash, snapshot_hash(&snap).unwrap());
    assert_ne!(
        hash,
        snapshot_hash(&db.export_snapshot("first").unwrap()).unwrap()
    );
}

#[test]
fn concurrent_add_is_idempotent() {
    let f = Fixture::new();
    let db = f.open();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let writer = f.open();
            let start = barrier.clone();
            std::thread::spawn(move || {
                let entry = InboxEntry::new(
                    "local/demo".into(),
                    "note".into(),
                    "duplicate".into(),
                    "".into(),
                    "test".into(),
                );
                start.wait();
                writer.add_entry_dedup(&entry).unwrap().1
            })
        })
        .collect();
    assert_eq!(
        handles
            .into_iter()
            .map(|t| t.join().unwrap())
            .filter(|v| *v)
            .count(),
        1
    );
    assert_eq!(db.count_memories().unwrap(), 1);
}

#[test]
fn status_and_expiry_change_selection_without_erasing_history() {
    let f = Fixture::new();
    let db = f.open();
    for tag in [
        "status:resolved",
        "status:archived",
        "status:obsolete",
        "superseded_by:a12",
        "expires:2000-01-01",
    ] {
        db.add_memory("local/demo", "note", &format!("legacy {tag}"), tag, "test")
            .unwrap();
    }
    db.add_memory("local/demo", "note", "future", "expires:2999-12-31", "test")
        .unwrap();
    assert_eq!(db.search_memories("legacy", None, 20).unwrap().len(), 0);
    assert_eq!(
        db.search_memories_with_options(
            "legacy",
            None,
            20,
            &crate::db::SearchOptions {
                include_inactive: true,
                ..Default::default()
            }
        )
        .unwrap()
        .memories
        .len(),
        5
    );
    let p = db.build_context_preview("local/demo", 12000).unwrap();
    assert_eq!(p.omitted_count, 5);
    assert!(p.rendered.contains("future"));
    assert!(!p.rendered.contains("legacy"));
}

#[test]
fn russian_search_does_not_infer_domain_translations() {
    let f = Fixture::new();
    let db = f.open();
    for text in ["Stock control", "Остатки за год", "Welcome"] {
        db.add_memory("local/demo", "note", text, "", "test")
            .unwrap();
    }
    let found = db
        .search_memories("остатки", Some("local/demo"), 10)
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].content, "Остатки за год");
    let ctx = db.context_for_query("local/demo", 2000, "остатки").unwrap();
    assert_eq!(ctx.entries.first().unwrap().snippet, "Остатки за год");
}

#[test]
fn compact_context_drops_only_attribution_and_exact_repeats() {
    let f = Fixture::new();
    let db = f.open();
    let project = db.get_project("local/demo").unwrap().unwrap();
    let m = db
        .add_memory("local/demo", "note", "Keep 2 + 2 = 4", "math", "tester")
        .unwrap();
    let mut second = m.clone();
    second.source_agent = "another".into();
    second.id = "another-id".into();
    let mut changed = m.clone();
    changed.content = "Keep 2 + 2 != 5".into();
    let items = vec![m, second, changed];
    let render =
        |full| crate::context::render(&project, Vec::new(), items.clone(), "", 30, 12000, full);
    let compact = render(false);
    let full = render(true);
    assert_eq!(compact.rendered.matches("Keep 2 + 2 = 4").count(), 1);
    assert!(compact.rendered.contains("Keep 2 + 2 != 5 [tags: math]"));
    assert_eq!(compact.entries[1].reason, "duplicate");
    assert!(!compact.rendered.contains("by tester"));
    assert_eq!(full.rendered.matches("Keep 2 + 2 = 4").count(), 2);
    assert!(full.rendered.contains("by tester"));
    assert_eq!(full.saved_chars, 0);
    assert_eq!(compact.used_chars, compact.rendered.chars().count());
    assert!(compact.saved_chars > 0);
}
