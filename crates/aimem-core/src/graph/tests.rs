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
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn native_parser_extracts_multilang_symbols_and_calls() {
    let rs = parser::parse_source(
        "src/lib.rs",
        "pub struct Repo;\nimpl Repo {\n    pub fn load(&self) { helper(); }\n}\nfn helper() {}\n",
    )
    .unwrap();
    assert!(rs.nodes.iter().any(|(n, _, k, _)| n == "Repo" && k == "struct"));
    assert!(rs.nodes.iter().any(|(n, l, k, _)| n == "load" && l == "Repo::load" && k == "method"));
    assert!(rs.edges.iter().any(|(s, _, d, _)| s == "load" && d == "helper"));

    let py = parser::parse_source(
        "app/main.py",
        "class Service:\n    def run(self):\n        fetch()\nHOST = detect_host()\n",
    )
    .unwrap();
    assert!(py.nodes.iter().any(|(n, _, k, _)| n == "Service" && k == "class"));
    assert!(py.nodes.iter().any(|(n, l, k, _)| n == "run" && l == "Service.run" && k == "method"));
    assert!(py.edges.iter().any(|(s, _, d, _)| s == "run" && d == "fetch"));
    assert!(py.edges.iter().any(|(s, l, d, _)| s == "<module>" && l == "app/main.py" && d == "detect_host"));

    let tsx = parser::parse_source(
        "ui/App.tsx",
        "export interface Props { id: number }\nexport const App = () => <Header />;\nfunction loadData() { return new Client(); }\n",
    )
    .unwrap();
    assert!(tsx.nodes.iter().any(|(n, _, k, _)| n == "Props" && k == "interface"));
    assert!(tsx.nodes.iter().any(|(n, _, k, _)| n == "App" && k == "function"));
    assert!(tsx.edges.iter().any(|(s, _, d, _)| s == "App" && d == "Header"));
    assert!(tsx.edges.iter().any(|(s, _, d, _)| s == "loadData" && d == "Client"));

    let js = parser::parse_source("web/util.js", "function run() { return foo.bar(); }\n").unwrap();
    assert!(js.nodes.iter().any(|(n, _, k, _)| n == "run" && k == "function"));
    assert!(js.edges.iter().any(|(s, _, d, _)| s == "run" && d == "bar"));

    let vue = parser::parse_source(
        "web/Card.vue",
        "<template>\n  <div/>\n</template>\n<script lang=\"ts\">\nexport function setupCard() {\n  ping();\n}\n</script>\n",
    )
    .unwrap();
    assert!(vue.nodes.iter().any(|(n, _, _, line)| n == "setupCard" && *line == 5));
    assert!(vue.edges.iter().any(|(s, _, d, line)| s == "setupCard" && d == "ping" && *line == 6));

    let go = parser::parse_source(
        "svc/server.go",
        "package svc\ntype Server struct{}\nfunc (s *Server) Start() { initDB() }\n",
    )
    .unwrap();
    assert!(go.nodes.iter().any(|(n, _, k, _)| n == "Server" && k == "struct"));
    assert!(go.nodes.iter().any(|(n, l, k, _)| n == "Start" && l == "Server.Start" && k == "method"));
    assert!(go.edges.iter().any(|(s, _, d, _)| s == "Start" && d == "initDB"));

    let java = parser::parse_source(
        "Main.java",
        "class Main { void run() { new Worker().go(); } }\n",
    )
    .unwrap();
    assert!(java.nodes.iter().any(|(n, _, k, _)| n == "Main" && k == "class"));
    assert!(java.edges.iter().any(|(s, _, d, _)| s == "run" && d == "Worker"));
    assert!(java.edges.iter().any(|(s, _, d, _)| s == "run" && d == "go"));

    let cpp = parser::parse_source(
        "core.cpp",
        "class Engine { public: void tick() { step(); } };\n",
    )
    .unwrap();
    assert!(cpp.nodes.iter().any(|(n, _, k, _)| n == "Engine" && k == "class"));
    assert!(cpp.edges.iter().any(|(s, _, d, _)| s == "tick" && d == "step"));

    let cs = parser::parse_source(
        "App.cs",
        "namespace Demo;\nclass Runner { void Run() { Work(); } }\n",
    )
    .unwrap();
    assert!(cs.nodes.iter().any(|(n, _, k, _)| n == "Runner" && k == "class"));
    assert!(cs.edges.iter().any(|(s, _, d, _)| s == "Run" && d == "Work"));

    let rb = parser::parse_source(
        "job.rb",
        "class Job\n  def perform\n    execute()\n  end\nend\n",
    )
    .unwrap();
    assert!(rb.nodes.iter().any(|(n, _, k, _)| n == "Job" && k == "class"));
    assert!(rb.edges.iter().any(|(s, _, d, _)| s == "perform" && d == "execute"));

    let php = parser::parse_source(
        "app.php",
        "<?php\nclass Controller { public function index() { $this->render(); } }\n",
    )
    .unwrap();
    assert!(php.nodes.iter().any(|(n, _, k, _)| n == "Controller" && k == "class"));
    assert!(php.edges.iter().any(|(s, _, d, _)| s == "index" && d == "render"));
}

#[test]
fn project_tree_and_file_symbols_work() {
    let c = Connection::open_in_memory().unwrap();
    schema(&c).unwrap();
    insert(
        &c,
        engine::Parsed {
            file: "crates/core/db.rs".into(),
            nodes: vec![
                ("open_db".into(), "open_db".into(), "function".into(), 10),
                ("query_all".into(), "query_all".into(), "function".into(), 20),
            ],
            edges: vec![("query_all".into(), "query_all".into(), "open_db".into(), 22)],
        },
        "1",
    )
    .unwrap();
    insert(
        &c,
        engine::Parsed {
            file: "crates/cli/main.rs".into(),
            nodes: vec![("run_cli".into(), "run_cli".into(), "function".into(), 5)],
            edges: vec![
                ("run_cli".into(), "run_cli".into(), "open_db".into(), 7),
                ("run_cli".into(), "run_cli".into(), "query_all".into(), 8),
            ],
        },
        "2",
    )
    .unwrap();

    let tree = query::build_tree(&c).unwrap();
    assert_eq!((tree.total_files, tree.total_symbols, tree.total_calls), (2, 3, 3));
    assert_eq!(tree.files.len(), 2);
    assert_eq!(tree.hubs[0].name, "open_db");
    assert_eq!(tree.hubs[0].incoming, 2);
    assert_eq!(tree.module_edges.len(), 1);
    assert_eq!(tree.module_edges[0].from, "crates/cli");
    assert_eq!(tree.module_edges[0].to, "crates/core");
    assert_eq!(tree.module_edges[0].count, 2);

    let syms = query::build_file_symbols(&c, "crates/core/db.rs").unwrap();
    assert_eq!(syms.len(), 2);
    assert_eq!(syms[0].name, "open_db");
    assert_eq!((syms[0].incoming, syms[0].outgoing), (2, 0));
    assert_eq!(syms[1].name, "query_all");
    assert_eq!((syms[1].incoming, syms[1].outgoing), (1, 1));
}
