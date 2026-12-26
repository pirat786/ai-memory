use super::*;
use uuid::Uuid;

#[test]
fn crud_search_and_merge() {
    let dir = std::env::temp_dir().join(format!("aimem_test_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let db1 = Database::open(&dir.join("db1.db")).unwrap();
    let proj = db1
        .ensure_project(
            "github.com/user/demo",
            "demo",
            Some("https://github.com/user/demo.git"),
        )
        .unwrap();
    let m1 = db1
        .add_memory(
            &proj.id,
            "decision",
            "Use SQLite FTS5 for instant search",
            "sqlite,search",
            "antigravity",
        )
        .unwrap();
    db1.add_memory(
        "global",
        "pref",
        "Always write concise Rust tests",
        "rust",
        "claude",
    )
    .unwrap();

    let found = db1.search_memories("FTS5", Some(&proj.id), 10).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, m1.id);

    let snap = db1.export_snapshot("pc-1").unwrap();

    let mut db2 = Database::open(&dir.join("db2.db")).unwrap();
    let stats = db2.merge_snapshot(&snap).unwrap();
    assert_eq!(stats.memories_added, 2);

    db1.soft_delete_memory(&m1.id).unwrap();
    let snap2 = db1.export_snapshot("pc-1").unwrap();
    let stats2 = db2.merge_snapshot(&snap2).unwrap();
    assert_eq!(stats2.memories_updated, 1);
    assert_eq!(db2.list_memories(Some(&proj.id), 10).unwrap().len(), 0);

    // Test count_memories, list_projects_with_counts, prefix delete, and LIKE fallback filter
    let m2 = db1
        .add_memory(&proj.id, "note", "C++ & Rust % special", "", "user")
        .unwrap();
    let other = db1.ensure_project("local/other", "other", None).unwrap();
    db1.add_memory(&other.id, "note", "C++ % other project", "", "user")
        .unwrap();

    assert_eq!(db1.count_memories().unwrap(), 3);
    let with_counts = db1.list_projects_with_counts().unwrap();
    assert_eq!(
        with_counts.iter().find(|(p, _)| p.id == proj.id).unwrap().1,
        1
    );

    let special_hits = db1.search_memories("%", Some(&proj.id), 10).unwrap();
    assert_eq!(special_hits.len(), 1);
    assert_eq!(special_hits[0].id, m2.id);

    let prefix = &m2.id[..8];
    assert_eq!(
        db1.soft_delete_memory_by_prefix(prefix).unwrap(),
        Some(m2.id)
    );
    assert_eq!(db1.count_memories().unwrap(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn read_only_dedup_and_compact() {
    let dir = std::env::temp_dir().join(format!("aimem_compact_test_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("memory.db");

    let mut db = Database::open(&db_path).unwrap();
    let proj = db.ensure_project("local/demo", "demo", None).unwrap();

    let e1 = InboxEntry::new(
        proj.id.clone(),
        "decision".into(),
        "Use WAL mode".into(),
        "sqlite".into(),
        "claude".into(),
    );
    let (m1, created1) = db.add_entry_dedup(&e1).unwrap();
    assert!(created1);

    let e2 = InboxEntry::new(
        proj.id.clone(),
        "decision".into(),
        "  Use WAL mode  ".into(),
        "sqlite".into(),
        "codex".into(),
    );
    let (m2, created2) = db.add_entry_dedup(&e2).unwrap();
    assert!(!created2);
    assert_eq!(m1.id, m2.id);

    let to_del = db
        .add_memory(&proj.id, "note", "Temporary large payload", "tmp", "user")
        .unwrap();
    db.soft_delete_memory(&to_del.id).unwrap();

    let ro = Database::open_read_only(&db_path).unwrap();
    assert_eq!(ro.count_memories().unwrap(), 1);
    assert_eq!(
        ro.search_memories("WAL", Some(&proj.id), 10).unwrap().len(),
        1
    );
    drop(ro);

    let report = db.compact(&db_path, None).unwrap();
    assert_eq!(report.tombstones_scrubbed, 1);
    assert_eq!(report.tombstones_purged, 0);
    assert!(report.size_after > 0);

    // Tombstone remains with deleted_at preserved and payload scrubbed
    let tombstone = db.get_memory(&to_del.id).unwrap().unwrap();
    assert!(tombstone.deleted_at.is_some());
    assert_eq!(tombstone.content, "");
    assert_eq!(tombstone.tags, "");

    // Active memory still searchable via FTS5 after rebuild
    assert_eq!(
        db.search_memories("WAL", Some(&proj.id), 10).unwrap().len(),
        1
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn analytics_computes_counts_and_context_budget() {
    let dir = std::env::temp_dir().join(format!("aimem_analytics_test_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("memory.db");

    let mut db = Database::open(&db_path).unwrap();
    db.ensure_project("global", "global", None).unwrap();
    db.ensure_project("local/app", "app", None).unwrap();
    db.add_memory("global", "pref", "Use Russian in chat", "", "user")
        .unwrap();
    db.add_memory("local/app", "decision", "Use SQLite WAL", "db", "claude")
        .unwrap();
    db.add_memory("local/app", "arch", "Modular crates", "rust", "antigravity")
        .unwrap();

    let all = db.get_analytics(None, &db_path, 12_000).unwrap();
    assert_eq!(all.active_count, 3);
    assert_eq!(all.deleted_count, 0);
    assert!(all.db_size_bytes > 0);
    assert_eq!(all.by_kind.len(), 3);
    assert_eq!(all.top_projects.len(), 2);

    let proj = db
        .get_analytics(Some("local/app"), &db_path, 12_000)
        .unwrap();
    assert_eq!(proj.active_count, 2);
    assert!(proj.global_context_chars > 0);
    assert!(proj.project_context_chars > 0);
    assert_eq!(proj.context_omitted, 0);

    let preview = db.build_context_preview("local/app", 12_000).unwrap();
    assert!(preview.rendered.contains("Use SQLite WAL"));
    assert_eq!(preview.omitted_count, 0);

    let _ = db
        .add_memory(
            "local/app",
            "decision",
            "Use SQLite WAL mode for fast concurrent reads",
            "db",
            "codex",
        )
        .unwrap();
    let _ = db
        .add_memory(
            "local/app",
            "decision",
            "Use SQLite WAL mode for fast concurrent writes",
            "db",
            "claude",
        )
        .unwrap();
    let dups = db.find_duplicates(Some("local/app")).unwrap();
    assert_eq!(dups.len(), 1);
    assert_eq!(dups[0].reason, "similar");

    let dup_id = dups[0].memories[1].id.clone();
    assert_eq!(
        db.bulk_update(std::slice::from_ref(&dup_id), Some("note"), None)
            .unwrap(),
        1
    );
    assert_eq!(db.bulk_soft_delete(&[dup_id]).unwrap(), 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn query_relaxation_supersedes_merge_and_index_mode() {
    let dir = std::env::temp_dir().join(format!("aimem_new_test_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = Database::open(&dir.join("test.db")).unwrap();
    db.ensure_project("local/q", "q", None).unwrap();

    // 1. Tokenization & camelCase / snake_case / RU multi-word alias
    let custom =
        std::collections::HashMap::from([("часовой пояс".to_owned(), "timezone".to_owned())]);
    let toks = crate::context::tokenize_with_aliases(
        "how does searchMemories handle часовой пояс?",
        &custom,
    );
    assert!(toks.contains(&"search".to_string()));
    assert!(toks.contains(&"memories".to_string()));
    assert!(toks
        .iter()
        .any(|term| crate::context::expand_aliases(term, &custom) == ["timezone"]));

    // 2. AND -> OR relaxation
    let m1 = db
        .add_memory("local/q", "arch", "Google Drive sync uses SHA-256 snapshot hash", "sync", "claude")
        .unwrap();
    let m2 = db
        .add_memory("local/q", "bug", "Old sync bug before snapshot hash", "sync", "claude")
        .unwrap();
    let res = db
        .search_memories_with_options(
            "sync nonexistent_term_xyz",
            Some("local/q"),
            10,
            &SearchOptions::default(),
        )
        .unwrap();
    assert!(res.relaxed);
    assert!(!res.memories.is_empty());

    // 3. Supersede & merge
    let entry = InboxEntry::new(
        "local/q".into(),
        "decision".into(),
        "Use unified Drive snapshot hash v2".into(),
        "sync".into(),
        "claude".into(),
    );
    let (m3, created, sup) = db
        .add_entry_with_supersedes(&entry, &[m2.id[..8].to_string()])
        .unwrap();
    assert!(created);
    assert_eq!(sup.len(), 1);
    let m2_after = db.get_memory(&m2.id).unwrap().unwrap();
    assert!(crate::context::inactive(&m2_after));

    let merged = db
        .merge_memories(&m3.id[..8], &[m1.id[..8].to_string()], None, None, Some("importance:5"), false)
        .unwrap();
    assert!(merged.tags.contains("importance:5"));
    assert!(crate::context::inactive(&db.get_memory(&m1.id).unwrap().unwrap()));

    // 4. Compact #id8 & Index mode & Consolidation packet
    let proj = db.get_project("local/q").unwrap().unwrap();
    let preview = crate::context::render_with_options(
        &proj,
        vec![],
        db.list_memories(Some("local/q"), 100).unwrap(),
        "snapshot",
        20,
        12000,
        &crate::context::RenderOptions {
            mode: crate::context::RenderMode::Compact,
            strict_query: true,
            ..Default::default()
        },
    );
    assert!(preview.rendered.contains(&format!("#{}", &m3.id[..8])));

    let packet = db.consolidation_packet("local/q", 12000).unwrap();
    assert_eq!(packet.active_count, 1);
    assert_eq!(packet.inactive_items.len(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}
