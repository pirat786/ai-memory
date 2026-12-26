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
        node_ends: vec![],
                fn_bodies: vec![],
        edge_args: vec![],
        contracts: vec![],
        type_refs: vec![],
        source: None,
    };
    insert(&c, p, "1").unwrap();
    let v = query::query_db(&c, "Stock", 6, 0).unwrap();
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
            node_ends: vec![],
                fn_bodies: vec![],
        edge_args: vec![],
        contracts: vec![],
        type_refs: vec![],
            source: None,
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
            node_ends: vec![],
                fn_bodies: vec![],
        edge_args: vec![],
        contracts: vec![],
        type_refs: vec![],
            source: None,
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

#[test]
fn tree_filters_generic_noise_and_respects_language_boundaries() {
    let c = Connection::open_in_memory().unwrap();
    schema(&c).unwrap();
    insert(
        &c,
        engine::Parsed {
            file: "backend/service.py".into(),
            nodes: vec![
                ("WildberriesParser".into(), "WildberriesParser".into(), "class".into(), 1),
                ("sync_stock".into(), "WildberriesParser.sync_stock".into(), "method".into(), 5),
            ],
            edges: vec![
                ("sync_stock".into(), "WildberriesParser.sync_stock".into(), "get".into(), 6),
                ("sync_stock".into(), "WildberriesParser.sync_stock".into(), "str".into(), 7),
            ],
            node_ends: vec![],
                fn_bodies: vec![],
        edge_args: vec![],
        contracts: vec![],
        type_refs: vec![],
            source: None,
        },
        "1",
    )
    .unwrap();
    insert(
        &c,
        engine::Parsed {
            file: "frontend/api.ts".into(),
            nodes: vec![
                ("get".into(), "get".into(), "function".into(), 1),
                ("str".into(), "str".into(), "function".into(), 2),
                ("push".into(), "push".into(), "function".into(), 3),
                ("SyncDashboard".into(), "SyncDashboard".into(), "function".into(), 4),
            ],
            edges: vec![("SyncDashboard".into(), "SyncDashboard".into(), "get".into(), 5)],
            node_ends: vec![],
                fn_bodies: vec![],
        edge_args: vec![],
        contracts: vec![],
        type_refs: vec![],
            source: None,
        },
        "2",
    )
    .unwrap();
    insert(
        &c,
        engine::Parsed {
            file: "backend/worker.py".into(),
            nodes: vec![("run_worker".into(), "run_worker".into(), "function".into(), 1)],
            edges: vec![("run_worker".into(), "run_worker".into(), "sync_stock".into(), 2)],
            node_ends: vec![],
                fn_bodies: vec![],
        edge_args: vec![],
        contracts: vec![],
        type_refs: vec![],
            source: None,
        },
        "3",
    )
    .unwrap();

    let tree = query::build_tree(&c).unwrap();
    assert!(tree.module_edges.is_empty(), "cross-language generic calls must not create backend->frontend edges: {:?}", tree.module_edges);
    assert!(
        tree.hubs.iter().all(|h| !matches!(h.name.as_str(), "get" | "str" | "push")),
        "generic names must be excluded from hubs: {:?}",
        tree.hubs
    );
    assert!(tree.hubs.iter().any(|h| h.name == "sync_stock"));
}

#[test]
fn native_parser_extracts_exported_consts_objects_and_routers() {
    let ts = parser::parse_source(
        "frontend/src/api/assistant.ts",
        "export const queryClient = new QueryClient({});\nexport const assistant = {\n  overview: async () => fetch('/x'),\n};\n",
    )
    .unwrap();
    assert!(ts.nodes.iter().any(|(n, _, k, _)| n == "queryClient" && k == "const"));
    assert!(ts.nodes.iter().any(|(n, _, k, _)| n == "assistant" && k == "object"));
    assert!(ts.nodes.iter().any(|(n, l, k, _)| n == "overview" && l == "assistant.overview" && k == "method"));

    let py = parser::parse_source(
        "backend/router.py",
        "router = APIRouter(prefix='/api')\nMAX_RETRIES = 3\n",
    )
    .unwrap();
    assert!(py.nodes.iter().any(|(n, _, k, _)| n == "router" && k == "const"));
    assert!(!py.nodes.iter().any(|(n, _, _, _)| n == "MAX_RETRIES"));
}

#[test]
fn brief_and_compact_map_and_prompt_hints_work() {
    let tmp = std::env::temp_dir().join(format!("aimem_brief_{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&tmp).unwrap();
    let id = "local/brief-demo";
    let db_path = storage::path(id);
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let _ = fs::remove_file(&db_path);
    {
        let c = Connection::open(&db_path).unwrap();
        schema(&c).unwrap();
        insert(
            &c,
            engine::Parsed {
                file: "src/core/engine.rs".into(),
                nodes: vec![("build_plan".into(), "build_plan".into(), "function".into(), 10)],
                edges: vec![("build_plan".into(), "build_plan".into(), "validate_plan".into(), 12)],
                node_ends: vec![],
                fn_bodies: vec![],
        edge_args: vec![],
        contracts: vec![],
        type_refs: vec![],
                source: None,
            },
            "1",
        )
        .unwrap();
        insert(
            &c,
            engine::Parsed {
                file: "src/cli/run.rs".into(),
                nodes: vec![("execute_cli".into(), "execute_cli".into(), "function".into(), 5)],
                edges: vec![("execute_cli".into(), "execute_cli".into(), "build_plan".into(), 8)],
                node_ends: vec![],
                fn_bodies: vec![],
        edge_args: vec![],
        contracts: vec![],
        type_refs: vec![],
                source: None,
            },
            "2",
        )
        .unwrap();
        insert(
            &c,
            engine::Parsed {
                file: "tests/plan_test.rs".into(),
                nodes: vec![("test_plan".into(), "test_plan".into(), "function".into(), 1)],
                edges: vec![("test_plan".into(), "test_plan".into(), "build_plan".into(), 3)],
                node_ends: vec![],
                fn_bodies: vec![],
        edge_args: vec![],
        contracts: vec![],
        type_refs: vec![],
                source: None,
            },
            "3",
        )
        .unwrap();
        c.execute(
            "INSERT INTO meta VALUES(?1,?2,?3,0)",
            params![id, tmp.to_string_lossy(), "2026-01-01T00:00:00Z"],
        )
        .unwrap();
    }

    let fb = brief::brief(id, "src/core/engine.rs", None, 8).unwrap();
    assert!(fb.is_file);
    assert_eq!(fb.file_symbols.len(), 1);
    assert!(!fb.callers.is_empty());
    assert!(!fb.tests.is_empty());

    let sb = brief::brief(id, "build_plan", None, 8).unwrap();
    assert!(!sb.is_file);
    assert_eq!(sb.incoming, 2);
    assert_eq!(sb.outgoing, 1);
    assert!(brief::format_brief(&sb).contains("build_plan"));

    let map = query::compact_map(id, 600).unwrap();
    assert!(map.contains("Code Map"));

    let hints = query::prompt_hints(id, &[("symbol".into(), "build_plan".into())], 500).unwrap();
    assert!(hints.0.contains("build_plan"));
    assert_eq!(hints.1, vec!["src/core/engine.rs"]);

    let _ = fs::remove_file(&db_path);
    let _ = fs::remove_dir_all(&tmp);
}

static GRAPH_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn ensure_fresh_updates_modified_file_automatically() {
    let _guard = GRAPH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = std::env::temp_dir().join(format!("aimem_fresh_{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&path).unwrap();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(&path)
        .status()
        .unwrap()
        .success());
    let root = path.canonicalize().unwrap();
    let f = root.join("app.py");
    fs::write(&f, "def alpha_func():\n    return 1\n").unwrap();
    let id = crate::project::detect_project(Some(&root)).id;
    let _ = storage::clear(&id);
    index(&root, &id, true).unwrap();
    assert_eq!(query::view(&id, "beta_func", 5, 0).unwrap().matches, 0);

    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(&f, "def alpha_func():\n    return beta_func()\n\ndef beta_func():\n    return 2\n").unwrap();
    assert!(ensure_fresh(&root, &id));
    assert_eq!(query::view(&id, "beta_func", 5, 0).unwrap().matches, 1);

    let _ = storage::clear(&id);
    let _ = fs::remove_dir_all(&path);
}

#[test]
fn ensure_indexed_auto_builds_and_populates_tree_cache() {
    let _guard = GRAPH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = std::env::temp_dir().join(format!("aimem_auto_{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&path).unwrap();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(&path)
        .status()
        .unwrap()
        .success());
    let root = path.canonicalize().unwrap();
    fs::write(root.join("svc.py"), "def handle_order():\n    return save_order()\n").unwrap();
    let id = crate::project::detect_project(Some(&root)).id;
    let _ = storage::clear(&id);

    assert!(ensure_indexed(&root, &id).unwrap());
    let c = read(&storage::path(&id)).unwrap();
    let cached_rows: i64 = c
        .query_row("SELECT count(*) FROM tree_cache", [], |r| r.get(0))
        .unwrap();
    assert_eq!(cached_rows, 1);
    drop(c);

    let t = query::tree(&id).unwrap();
    assert_eq!(t.total_files, 1);
    assert!(!ensure_indexed(&root, &id).unwrap());

    let _ = storage::clear(&id);
    let _ = fs::remove_dir_all(&path);
}

#[test]
fn non_git_folder_indexes_and_queries_via_walk_fallback() {
    let _guard = GRAPH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = std::env::temp_dir().join(format!("aimem_nongit_{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(path.join("node_modules")).unwrap();
    let root = path.canonicalize().unwrap();
    fs::write(root.join("app.py"), "def entry_fn():\n    return worker_fn()\n").unwrap();
    fs::write(root.join("helper.ts"), "export function worker_fn() { return 1; }\n").unwrap();
    fs::write(root.join("node_modules/ignored.js"), "function ignored_fn() {}\n").unwrap();
    let id = crate::project::detect_project(Some(&root)).id;
    let _ = storage::clear(&id);

    assert!(ensure_indexed(&root, &id).unwrap());
    assert_eq!(query::view(&id, "entry_fn", 5, 0).unwrap().matches, 1);
    assert_eq!(query::view(&id, "ignored_fn", 5, 0).unwrap().matches, 0);

    let _ = storage::clear(&id);
    let _ = fs::remove_dir_all(&path);
}

#[test]
fn native_parser_extracts_exported_primitive_consts() {
    let ts = parser::parse_source(
        "config.ts",
        "export const APP_CURRENT_VERSION = \"1.0.0\";\nexport const WEB_PERSIST_ROOTS = ['a'];\nconst localVal = 42;\n",
    )
    .unwrap();
    assert!(ts.nodes.iter().any(|(n, _, k, _)| n == "APP_CURRENT_VERSION" && k == "const"));
    assert!(ts.nodes.iter().any(|(n, _, k, _)| n == "WEB_PERSIST_ROOTS" && k == "const"));
    assert!(!ts.nodes.iter().any(|(n, _, _, _)| n == "localVal"));
}

#[test]
fn ambiguity_depends_on_project_definitions() {
    let c = Connection::open_in_memory().unwrap();
    schema(&c).unwrap();
    for file in ["left.rs", "right.rs"] {
        insert(
            &c,
            engine::Parsed {
                file: file.into(),
                nodes: vec![("id".into(), "id".into(), "function".into(), 1)],
                edges: vec![],
                node_ends: vec![],
                fn_bodies: vec![],
        edge_args: vec![],
        contracts: vec![],
        type_refs: vec![],
                source: None,
            },
            "1",
        )
        .unwrap();
        assert_eq!(
            query::ambiguous_names(&c).unwrap().contains("id"),
            file == "right.rs"
        );
    }
}

#[test]
fn index_files_updates_single_file_incrementally() {
    let _guard = GRAPH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("aimem-inc-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("alpha.py"), "def initial_fn():\n    return 1\n").unwrap();
    let project = crate::project::detect_project(Some(&dir));
    index(&dir, &project.id, false).unwrap();

    fs::write(
        dir.join("alpha.py"),
        "def initial_fn():\n    return 1\n\ndef added_incremental_fn():\n    return 2\n",
    )
    .unwrap();
    let updated = index_files(&dir, &project.id, &["alpha.py".into()]).unwrap();
    assert_eq!(updated, 1);
    let view = query::view(&project.id, "added_incremental_fn", 5, 0).unwrap();
    assert!(!view.definitions.is_empty(), "expected new symbol after index_files");
    let _ = storage::clear(&project.id);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn files_fts_bm25_weights_match_columns_and_rank_body_terms() {
    let _guard = GRAPH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("aimem-fts-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("worker.py"),
        "def process_items():\n    marker = \"cobalt_reconcile_token\"\n    return marker\n",
    )
    .unwrap();
    fs::write(dir.join("other.py"), "def noop():\n    return 0\n").unwrap();
    let project = crate::project::detect_project(Some(&dir));
    index(&dir, &project.id, false).unwrap();

    let conn = read(&storage::path(&project.id)).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT file_id, bm25(files_fts, 0.0, 3.5, 2.5, 1.5, 0.9)
             FROM files_fts
             WHERE files_fts MATCH '\"cobalt_reconcile_token\"*'
             ORDER BY bm25(files_fts, 0.0, 3.5, 2.5, 1.5, 0.9)
             LIMIT 10",
        )
        .expect("bm25 arity must match files_fts column count");
    let rows: Vec<i64> = stmt
        .query_map([], |r| r.get::<_, i64>(0))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(rows.len(), 1, "expected exactly one FTS5 body hit");

    let rel = related_code(&dir, &project.id, "cobalt_reconcile_token").unwrap();
    assert!(
        rel.paths.iter().any(|p| p == "worker.py"),
        "expected worker.py in related paths: {:?}",
        rel.paths
    );

    let _ = storage::clear(&project.id);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn arch_resolves_imports_disambiguates_symbols_and_links_api_and_config() {
    let _guard = GRAPH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("aimem-arch-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(dir.join("backend")).unwrap();
    fs::create_dir_all(dir.join("frontend")).unwrap();
    fs::create_dir_all(dir.join("src")).unwrap();

    fs::write(dir.join(".env.example"), "API_BASE_URL=http://localhost:8000\n").unwrap();
    fs::write(dir.join(".env"), "SECRET_PRIVATE_KEY=do_not_scan\n").unwrap();
    fs::write(
        dir.join("backend/mod_a.py"),
        "def process():\n    return 1\n",
    )
    .unwrap();
    fs::write(
        dir.join("backend/mod_b.py"),
        "def process():\n    return 2\n",
    )
    .unwrap();
    fs::write(
        dir.join("backend/routes.py"),
        "\"\"\"HTTP API handlers for items.\"\"\"\nimport os\nfrom fastapi import APIRouter\nfrom backend.mod_a import process\nrouter = APIRouter(prefix='/api')\n@router.get('/items/{item_id}')\ndef get_item(item_id):\n    _ = os.getenv('API_BASE_URL')\n    return process()\n",
    )
    .unwrap();
    fs::write(
        dir.join("frontend/client.ts"),
        "export async function loadItem(id: string) {\n  return fetch(`/api/items/${id}`);\n}\nexport async function triggerSync() {\n  return invoke('sync_now');\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("src/commands.rs"),
        "#[tauri::command]\npub fn sync_now() {\n    let _ = std::env::var(\"SECRET_PRIVATE_KEY\");\n}\n",
    )
    .unwrap();

    let project = crate::project::detect_project(Some(&dir));
    index(&dir, &project.id, false).unwrap();

    // 1. Scope-aware disambiguation: mod_a::process is called by routes.py; mod_b::process is not.
    let imp_a = impact_analysis(&project.id, "backend/mod_a.py::process", 3, 20).unwrap();
    assert!(
        imp_a.callers.iter().any(|c| c.file == "backend/routes.py" && c.confidence == "imported"),
        "expected imported caller from routes.py: {:?}",
        imp_a.callers
    );
    assert!(
        !imp_a.reached_endpoints.is_empty(),
        "expected reached endpoint for mod_a::process"
    );

    // 2. Architecture: REST + Tauri IPC links + public config link (no .env secret leak).
    let arch_rep = architecture(&dir, &project.id, 20).unwrap();
    assert!(arch_rep.resolved_imports >= 1, "expected resolved imports: {arch_rep:?}");
    assert!(
        arch_rep.api_links.iter().any(|l| l.route == "/api/items/{}" && l.server_symbol == "get_item"),
        "expected REST link: {:?}",
        arch_rep.api_links
    );
    assert!(
        arch_rep.api_links.iter().any(|l| l.route == "tauri://sync_now" && l.server_symbol == "sync_now"),
        "expected Tauri IPC link: {:?}",
        arch_rep.api_links
    );
    let api_cfg = arch_rep.config_links.iter().find(|c| c.key == "API_BASE_URL").unwrap();
    assert!(api_cfg.declared_in.contains(&".env.example".to_string()));
    let secret_cfg = arch_rep.config_links.iter().find(|c| c.key == "SECRET_PRIVATE_KEY").unwrap();
    assert!(secret_cfg.declared_in.is_empty(), "must never scan .env: {secret_cfg:?}");

    // 3. Unused excludes route handlers and Tauri commands.
    let unused = review(&dir, &project.id, "unused", None, 50).unwrap();
    assert!(!unused.iter().any(|u| u.contains("get_item")), "route handler flagged unused: {unused:?}");
    assert!(!unused.iter().any(|u| u.contains("sync_now")), "tauri command flagged unused: {unused:?}");

    // 4. Explain & dependencies work for files and symbols.
    let exp = explain_file(&dir, &project.id, "backend/routes.py", None).unwrap();
    assert_eq!(exp.role, "api/handler");
    assert!(exp.imports_internal.contains(&"backend/mod_a.py".to_string()));
    assert!(exp.config_keys.contains(&"API_BASE_URL".to_string()));
    let deps = dependencies(&project.id, "frontend/client.ts", 2, 20).unwrap();
    assert!(deps.api_links.len() >= 2, "{deps:?}");

    let _ = storage::clear(&project.id);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unused_excludes_language_runtime_callbacks() {
    let _guard = GRAPH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("aimem-unused-cb-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("resource.py"),
        "class Resource:\n    def __del__(self):\n        pass\n    def __enter__(self):\n        return self\n\ndef dead_orphan_helper():\n    return 0\n",
    )
    .unwrap();
    let project = crate::project::detect_project(Some(&dir));
    index(&dir, &project.id, false).unwrap();

    let unused = review(&dir, &project.id, "unused", None, 50).unwrap();
    assert!(!unused.iter().any(|u| u.contains("__del__")), "dunder flagged: {unused:?}");
    assert!(!unused.iter().any(|u| u.contains("__enter__")), "dunder flagged: {unused:?}");
    assert!(unused.iter().any(|u| u.contains("dead_orphan_helper")), "dead fn missing: {unused:?}");

    let _ = storage::clear(&project.id);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn outline_reports_end_lines_and_min_lines_filter() {
    let _guard = GRAPH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("aimem-outline-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("mod.py"),
        "def short():\n    return 1\n\ndef longer(x):\n    a = x + 1\n    b = a * 2\n    c = b - 3\n    d = c + 4\n    return short()\n",
    )
    .unwrap();
    fs::write(
        dir.join("other.py"),
        "def longer(x):\n    short()\n    short()\n    short()\n    short()\n    return x\n",
    )
    .unwrap();
    let project = crate::project::detect_project(Some(&dir));
    index(&dir, &project.id, false).unwrap();

    let single = outline(&dir, &project.id, &["mod.py".into()], 0, 20).unwrap();
    assert_eq!(single.len(), 1);
    let syms = &single[0].symbols;
    let longer = syms.iter().find(|s| s.name == "longer").unwrap();
    assert_eq!(longer.line, 4);
    assert!(longer.end_line >= 9, "expected end_line >= 9, got {}", longer.end_line);
    assert!(longer.lines >= 6);
    assert_eq!(
        longer.outgoing, 1,
        "outgoing must be file-scoped, not summed across other.py: {longer:?}"
    );

    let repo_wide = outline(&dir, &project.id, &[], 5, 20).unwrap();
    let all_names: Vec<&str> = repo_wide
        .iter()
        .flat_map(|o| o.symbols.iter().map(|s| s.name.as_str()))
        .collect();
    assert!(all_names.contains(&"longer"), "{all_names:?}");
    assert!(!all_names.contains(&"short"), "{all_names:?}");

    let _ = storage::clear(&project.id);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ast_duplicates_detect_type2_type3_and_helper_drift() {
    let _guard = GRAPH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("aimem-ast-dup-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    // Type-2 clone: identical AST structure, renamed variables and literals
    fs::write(
        dir.join("a.py"),
        "def compute_alpha(items):\n    total = 0\n    for item in items:\n        if item > 10:\n            total += item * 2\n        else:\n            total += item + 1\n    return total\n\ndef normalize_path_custom(raw):\n    return raw.strip().lower()\n",
    )
    .unwrap();
    fs::write(
        dir.join("b.py"),
        "def compute_beta(values):\n    acc = 1\n    for val in values:\n        if val > 99:\n            acc += val * 3\n        else:\n            acc += val + 5\n    return acc\n\ndef normalize_path_custom(raw):\n    return raw.strip().replace('\\\\', '/')\n",
    )
    .unwrap();
    // Type-3 near-clone: one extra statement inside otherwise identical realistic function body
    fs::write(
        dir.join("c.py"),
        "def process_rows(rows):\n    out = []\n    total = 0\n    for r in rows:\n        if r > 0:\n            val = r * 2\n            out.append(val)\n            total += val\n        else:\n            out.append(0)\n    return out\n",
    )
    .unwrap();
    fs::write(
        dir.join("d.py"),
        "def transform_rows(entries):\n    res = []\n    acc = 0\n    for e in entries:\n        if e > 0:\n            item = e * 2\n            res.append(item)\n            acc += item\n        else:\n            res.append(0)\n    count = len(res)\n    return res\n",
    )
    .unwrap();
    // Degenerate repeating struct-literal bodies must not trigger false-positive near-clones.
    fs::write(
        dir.join("s1.rs"),
        "fn default() -> Cfg {\n    Cfg {\n        f1: 1,\n        f2: 2,\n        f3: 3,\n        f4: 4,\n        f5: 5,\n        f6: 6,\n        f7: 7,\n        f8: 8,\n        f9: 9,\n        f10: 10,\n        f11: 11,\n        f12: 12,\n    }\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("s2.rs"),
        "fn limits() -> Lim {\n    Lim {\n        a1: 1,\n        a2: 2,\n        a3: 3,\n        a4: 4,\n        a5: 5,\n        a6: 6,\n    }\n}\n",
    )
    .unwrap();
    let project = crate::project::detect_project(Some(&dir));
    index(&dir, &project.id, false).unwrap();

    let dups = review(&dir, &project.id, "duplicates", None, 40).unwrap();
    assert!(
        dups.iter().any(|l| l.contains("[ast-clone]") && l.contains("a.py") && l.contains("b.py")),
        "missing Type-2 [ast-clone]: {dups:?}"
    );
    assert!(
        dups.iter().any(|l| l.contains("[near-clone") && l.contains("c.py") && l.contains("d.py")),
        "missing Type-3 [near-clone]: {dups:?}"
    );
    assert!(
        dups.iter().any(|l| l.contains("[helper-drift]") && l.contains("normalize_path_custom")),
        "missing [helper-drift]: {dups:?}"
    );
    let drift_only = review(&dir, &project.id, "helper-drift", None, 20).unwrap();
    assert!(
        drift_only.iter().any(|l| l.contains("normalize_path_custom")),
        "standalone helper-drift missing: {drift_only:?}"
    );

    // Verify fn_bodies SQLite cache is populated and filtered tiers work directly from it.
    let db = read(&storage::path(&project.id)).unwrap();
    let cached_count: i64 = db
        .query_row("SELECT count(*) FROM fn_bodies", [], |r| r.get(0))
        .unwrap();
    assert!(cached_count >= 4, "expected cached fn_bodies, got {cached_count}");
    let ast_only = duplicates_filtered(
        &dir,
        &project.id,
        &DuplicateOptions {
            tier: DuplicateTier::Ast,
            threshold: 0.72,
            limit: 20,
        },
    )
    .unwrap();
    assert!(ast_only.iter().all(|l| l.contains("[ast-clone]")), "{ast_only:?}");
    let near_only = duplicates_filtered(
        &dir,
        &project.id,
        &DuplicateOptions {
            tier: DuplicateTier::Near,
            threshold: 0.70,
            limit: 20,
        },
    )
    .unwrap();
    assert!(near_only.iter().all(|l| l.contains("[near-clone")), "{near_only:?}");
    assert!(
        !near_only.iter().any(|l| l.contains("s1.rs") && l.contains("s2.rs")),
        "degenerate struct literals falsely flagged as near-clone: {near_only:?}"
    );
    assert!(!near_only.is_empty(), "{near_only:?}");
    let drift_tier = duplicates_filtered(
        &dir,
        &project.id,
        &DuplicateOptions {
            tier: DuplicateTier::Drift,
            threshold: 0.72,
            limit: 20,
        },
    )
    .unwrap();
    assert!(drift_tier.iter().any(|l| l.contains("normalize_path_custom")), "{drift_tier:?}");

    let _ = storage::clear(&project.id);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn batch_search_and_read_slices_respect_filters_and_traversal() {
    let dir = std::env::temp_dir().join(format!("aimem-inspect-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::create_dir_all(dir.join("ui")).unwrap();
    fs::create_dir_all(dir.join("secrets")).unwrap();
    fs::write(
        dir.join("src/one.rs"),
        "fn alpha() {}\nfn beta() {}\nfn alpha_two() {}\nfn gamma() {}\n",
    )
    .unwrap();
    fs::write(dir.join("src/two.py"), "def alpha():\n    return 1\n").unwrap();
    fs::write(dir.join("Cargo.toml"), "[package]\nname = \"alpha-pkg\"\n").unwrap();
    fs::write(dir.join("README.md"), "# alpha guide\n").unwrap();
    fs::write(dir.join("ui/style.css"), ".alpha { color: red; }\n").unwrap();
    fs::write(dir.join("secrets/key.txt"), "alpha secret\n").unwrap();
    fs::create_dir_all(dir.join("ignored_dir")).unwrap();
    fs::write(dir.join("ignored_dir/skip.rs"), "fn alpha() {}\n").unwrap();
    fs::write(dir.join("skip_me.txt"), "alpha ignored\n").unwrap();
    fs::write(dir.join(".gitignore"), "ignored_dir/\nskip_me.txt\n").unwrap();

    let queries = vec![
        CodeSearchQuery {
            pattern: "alpha".into(),
            regex: false,
            ignore_case: false,
            path: Some("src".into()),
            ext: Some("rs".into()),
            glob: None,
            exclude: None,
            mode: SearchMode::Count,
            context: 0,
            max_results: 20,
        },
        CodeSearchQuery {
            pattern: r"fn (beta|gamma)".into(),
            regex: true,
            ignore_case: false,
            path: None,
            ext: None,
            glob: None,
            exclude: None,
            mode: SearchMode::Content,
            context: 0,
            max_results: 20,
        },
        CodeSearchQuery {
            pattern: "alpha".into(),
            regex: false,
            ignore_case: false,
            path: None,
            ext: Some("toml".into()),
            glob: None,
            exclude: None,
            mode: SearchMode::Files,
            context: 0,
            max_results: 20,
        },
        CodeSearchQuery {
            pattern: "alpha".into(),
            regex: false,
            ignore_case: false,
            path: None,
            ext: None,
            glob: None,
            exclude: None,
            mode: SearchMode::Files,
            context: 0,
            max_results: 20,
        },
        CodeSearchQuery {
            pattern: "alpha".into(),
            regex: false,
            ignore_case: false,
            path: None,
            ext: None,
            glob: Some("*.rs,*.css".into()),
            exclude: Some("*one.rs".into()),
            mode: SearchMode::Files,
            context: 0,
            max_results: 20,
        },
    ];
    let rep = batch_search(&dir, &queries).unwrap();
    assert_eq!(rep.results.len(), 5);
    assert_eq!(rep.results[0].total_matches, 2);
    assert_eq!(rep.results[0].files_matched, 1);
    assert_eq!(rep.results[0].file_counts, vec![("src/one.rs".into(), 2)]);
    assert_eq!(rep.results[1].total_matches, 2);
    assert_eq!(rep.results[2].file_counts, vec![("Cargo.toml".into(), 1)]);
    let matched_all: Vec<&str> = rep.results[3]
        .file_counts
        .iter()
        .map(|(p, _)| p.as_str())
        .collect();
    assert!(matched_all.contains(&"Cargo.toml"), "{matched_all:?}");
    assert!(matched_all.contains(&"README.md"), "{matched_all:?}");
    assert!(matched_all.contains(&"ui/style.css"), "{matched_all:?}");
    assert!(!matched_all.contains(&"secrets/key.txt"), "{matched_all:?}");
    assert!(!matched_all.contains(&"ignored_dir/skip.rs"), "{matched_all:?}");
    assert!(!matched_all.contains(&"skip_me.txt"), "{matched_all:?}");
    let matched_glob: Vec<&str> = rep.results[4]
        .file_counts
        .iter()
        .map(|(p, _)| p.as_str())
        .collect();
    assert_eq!(matched_glob, vec!["ui/style.css"]);

    // Windows drive-letter preservation in slice spec parsing
    let win_spec = parse_slice_spec(r"C:\repo\file.rs:10-20,30").unwrap();
    assert_eq!(win_spec.path, r"C:\repo\file.rs");
    assert_eq!(win_spec.ranges, vec![(10, 20), (30, 30)]);

    // Valid slice merging
    let spec = parse_slice_spec("src/one.rs:1-2,2-3").unwrap();
    let slices = read_slices(&dir, &[spec], 2000).unwrap();
    assert_eq!(slices[0].chunks.len(), 1);
    assert_eq!(slices[0].chunks[0].start, 1);
    assert_eq!(slices[0].chunks[0].end, 3);

    // Traversal and secrets guards
    assert!(read_slices(&dir, &[parse_slice_spec("secrets/key.txt:1-1").unwrap()], 1000).is_err());
    assert!(read_slices(&dir, &[parse_slice_spec("../escape.txt:1-1").unwrap()], 1000).is_err());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rust_macro_arguments_preserve_nested_calls_and_locations() {
    let parsed = parser::parse_source("src/lib.rs", r#"fn sample() {
    compare!(
        io::fetch(prepare()),
        wrap![client.decode("fake()")],
        "hidden()"
    );
}"#).unwrap();
    let calls: Vec<_> = parsed.edges.iter()
        .map(|(from, _, to, line)| (from.as_str(), to.as_str(), *line))
        .collect();
    assert_eq!(calls, [("sample", "fetch", 3), ("sample", "prepare", 3), ("sample", "decode", 4)]);
}

#[test]
fn wave1_contracts_pack_hunk_diff_arity_clone_drift_and_self_healing_links() {
    let _guard = GRAPH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("aimem-w1-graph-{}", uuid::Uuid::new_v4()));
    let repo = dir.join(format!("w1-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(repo.join("src")).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&repo)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    let lib_v1 = r#"/// Holds calibration parameters.
pub struct CalibCfg {
    pub offset: i32,
    pub scale: f64,
}

/// Apply calibration to a reading.
pub fn compute_metric(val: i32, cfg: &CalibCfg) -> i32 {
    let base = val + cfg.offset;
    let mut acc = base * 2;
    if acc > 100 {
        acc = acc - 10;
    } else {
        acc = acc + 5;
    }
    acc * 3
}

pub fn untouched_sibling(x: i32) -> i32 {
    x + 1
}

pub fn clone_metric(num: i32, conf: &CalibCfg) -> i32 {
    let start = num + conf.offset;
    let mut total = start * 2;
    if total > 100 {
        total = total - 10;
    } else {
        total = total + 5;
    }
    total * 3
}
"#;
    let caller_v1 = r#"use crate::lib::{CalibCfg, compute_metric, untouched_sibling};

pub fn run_all(cfg: &CalibCfg) -> i32 {
    let a = compute_metric(10, cfg);
    let b = untouched_sibling(a);
    b
}
"#;
    fs::write(repo.join("src/lib.rs"), lib_v1).unwrap();
    fs::write(repo.join("src/caller.rs"), caller_v1).unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "init"]);

    let pid = crate::project::detect_project(Some(&repo)).id;
    index(&repo, &pid, true).unwrap();

    // 1. Verify contracts, type_refs, and pack() Multi-LOD capsule.
    let cap = pack(&repo, &pid, None, "compute_metric", 1200, None, false).unwrap();
    let rendered = format_pack(&cap);
    assert!(rendered.contains("Target (LOD 0)"), "{rendered}");
    assert!(rendered.contains("compute_metric"), "{rendered}");
    assert!(rendered.contains("CalibCfg"), "{rendered}");
    assert!(rendered.contains("caller"), "{rendered}");

    // 2. Edit only `compute_metric`: change arity 2 -> 3 and body (leaving `clone_metric` & `untouched_sibling` untouched).
    let lib_v2 = lib_v1.replace(
        "pub fn compute_metric(val: i32, cfg: &CalibCfg) -> i32 {\n    let base = val + cfg.offset;\n    let mut acc = base * 2;\n    if acc > 100 {\n        acc = acc - 10;\n    } else {\n        acc = acc + 5;\n    }\n    acc * 3\n}",
        "pub fn compute_metric(val: i32, cfg: &CalibCfg, extra: i32) -> i32 {\n    let base = val + cfg.offset + extra;\n    let mut acc = base * 4;\n    if acc > 200 {\n        acc = acc - 20;\n    } else {\n        acc = acc + 7;\n    }\n    acc * 5\n}",
    );
    fs::write(repo.join("src/lib.rs"), &lib_v2).unwrap();
    index(&repo, &pid, false).unwrap();

    // Hunk-to-symbol diff_from keeps compute_metric and omits untouched_sibling!
    let diff = diff_from(&repo, &pid, None, 20, None).unwrap();
    let sym_names: Vec<&str> = diff.symbols.iter().map(|s| s.name.as_str()).collect();
    assert!(sym_names.contains(&"compute_metric"), "{sym_names:?}");
    assert!(!sym_names.contains(&"untouched_sibling"), "{sym_names:?}");

    // check_diff catches BOTH arity mismatch AND unpropagated clone drift!
    let chk = check_diff(&repo, &pid, None, 20).unwrap();
    assert!(
        chk.arity_mismatches.iter().any(|s| s.contains("compute_metric") && s.contains("2 args")),
        "{chk:?}"
    );
    assert!(
        chk.clone_drifts.iter().any(|s| s.contains("clone_metric")),
        "{chk:?}"
    );

    // 3. Test AST-anchored self-healing relocation when a function is renamed with same body.
    let db = crate::db::Database::open(&dir.join("memory.db")).unwrap();
    let mem = db
        .add_memory(&pid, "arch", "Helper `clone_metric` computes scaled offset.", "", "test")
        .unwrap();
    let linked = db.sync_memory_links(&mem).unwrap();
    assert!(linked >= 1);

    let lib_v3 = lib_v2.replace("pub fn clone_metric(", "pub fn clone_metric_renamed(");
    fs::write(repo.join("src/lib.rs"), &lib_v3).unwrap();
    index(&repo, &pid, false).unwrap();

    let report = db.verify_project_links(&pid).unwrap();
    assert!(report.links_relocated >= 1, "{report:?}");

    // Rewrite the relocated function's body substantially to verify drift detection.
    let lib_v4 = lib_v3.replace(
        "pub fn clone_metric_renamed(num: i32, conf: &CalibCfg) -> i32 {\n    let start = num + conf.offset;\n    let mut total = start * 2;\n    if total > 100 {\n        total = total - 10;\n    } else {\n        total = total + 5;\n    }\n    total * 3\n}",
        "pub fn clone_metric_renamed(num: i32, conf: &CalibCfg) -> i32 {\n    match num {\n        0 => conf.scale as i32,\n        1..=9 => num.wrapping_mul(7).saturating_add(conf.offset),\n        _ => { for k in 0..4 { let _ = k + conf.offset; } 42 }\n    }\n}",
    );
    fs::write(repo.join("src/lib.rs"), &lib_v4).unwrap();
    index(&repo, &pid, false).unwrap();

    let drift_report = db.verify_project_links(&pid).unwrap();
    assert!(drift_report.links_drifted >= 1, "{drift_report:?}");
    assert!(db.drifted_memory_ids(&pid).unwrap().contains(&mem.id));

    let _ = fs::remove_file(storage::path(&pid));
    let _ = fs::remove_dir_all(&dir);
}
