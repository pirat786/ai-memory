use super::*;
use std::process::Command;

#[test]
fn ignores_bundles_and_rejects_traversal() {
    for name in [
        "frontend/public/viewer.min.js",
        "vendor/x.rs",
        "../evil.ts",
        "secrets/key.js",
        "foo.d.ts",
        "node_modules/app.js",
    ] {
        assert!(!engine::eligible(name));
    }
    assert!(engine::eligible("frontend/features/Thing.tsx"));
    assert!(engine::checkout(Path::new("."), "../repo").is_none());
    assert!(validate(Path::new("../some/repo"), "x").is_err());
    assert_ne!(
        storage::path("local/foo"),
        storage::path("github.com/team/foo")
    );
}

#[test]
fn index_pagination_and_cascades() {
    let c = Connection::open_in_memory().unwrap();
    schema(&c).unwrap();
    let p = engine::Parsed {
        file: "lib.rs".into(),
        nodes: vec![("Stock".into(), "Stock".into(), "class".into(), 1)],
        edges: (1..=12)
            .map(|i| ("load".into(), "Repo::load".into(), "Stock".into(), i))
            .collect(),
    };
    insert(&c, p, "1").unwrap();
    let v = query::query_db(&c, "остатки", 6, 0).unwrap();
    assert_eq!((v.matches, v.incoming, v.callers.len()), (1, 12, 6));
    let grouped = query::build_diagram(&c, "Stock", 0).unwrap();
    assert_eq!((grouped.view.incoming, grouped.caller_groups), (12, 1));
    assert_eq!(grouped.view.callers[0].lines, (1..=12).collect::<Vec<_>>());
    assert_eq!(
        query::build_diagram(&c, "load", 0).unwrap().callee_groups,
        1
    );
    let next = query::query_db(&c, "stock", 6, 6).unwrap();
    assert_eq!(next.callers[0].line, 7);
    assert_eq!(query::query_db(&c, "load", 6, 0).unwrap().outgoing, 12);
    c.execute("DELETE FROM files", []).unwrap();
    let v = query::query_db(&c, "stock", 10, 0).unwrap();
    assert_eq!((v.incoming, v.matches), (0, 0));
}

#[test]
fn large_git_line_and_incremental_update() {
    let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    fs::create_dir(&path).unwrap();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(&path)
        .status()
        .unwrap()
        .success());
    let root = path.canonicalize().unwrap();
    fs::write(root.join("bundle.min.js"), "Component".repeat(90000)).unwrap();
    let demo = root.join("main.py");
    fs::write(&demo, "def Component():\n    return stock()\n").unwrap();
    fs::write(
        root.join("notes.js"),
        format!("//{}Component", "x".repeat(530000)),
    )
    .unwrap();
    let hits = engine::matching(&root, "Component");
    assert_eq!(hits.len(), 2);
    assert!(hits.contains(&"main.py".to_string()));
    if engine::extractor().is_some() {
        let mut c = Connection::open_in_memory().unwrap();
        schema(&c).unwrap();
        assert_eq!(refresh(&mut c, &root, "demo", false).unwrap(), (2, 0));
        assert_eq!(refresh(&mut c, &root, "demo", false).unwrap(), (0, 0));
        assert_eq!(query::query_db(&c, "stock", 10, 0).unwrap().incoming, 1);
        fs::write(&demo, "def Component():\n    return new_call()\n").unwrap();
        assert_eq!(refresh(&mut c, &root, "demo", false).unwrap(), (1, 0));
        assert_eq!(query::query_db(&c, "stock", 10, 0).unwrap().incoming, 0);
        assert_eq!(query::query_db(&c, "new_call", 10, 0).unwrap().incoming, 1);
        fs::remove_file(demo).unwrap();
        assert_eq!(refresh(&mut c, &root, "demo", false).unwrap(), (0, 1));
        assert_eq!(query::query_db(&c, "new_call", 10, 0).unwrap().incoming, 0);
    }
    fs::remove_dir_all(path).unwrap();
}
