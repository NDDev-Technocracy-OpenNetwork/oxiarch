use std::path::Path;

use oxiarch::{Config, GraphFormat, RuleId, analyze, dependency_graph};
use tempfile::TempDir;

fn write(root: &Path, path: &str, contents: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn package(root: &Path, directory: &str, name: &str, extras: &str) {
    write(
        root,
        &format!("{directory}/Cargo.toml"),
        &format!("[package]\nname = {name:?}\nversion = \"0.1.0\"\n{extras}"),
    );
}

#[test]
fn workspace_resolves_inheritance_globs_and_target_scopes() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    write(
        root,
        "Cargo.toml",
        r#"
        [workspace]
        members = ["crates/**/room-?", "api/[a-z]"]
        exclude = ["crates/unused"]
        [workspace.dependencies]
        hidden = { package = "storage-driver", version = "1" }
        local-api = { package = "entry-api", path = "api/a" }
    "#,
    );
    package(
        root,
        "crates/room-a",
        "entry",
        r#"
        [dependencies]
        local-api.workspace = true
        [target.'cfg(unix)'.build-dependencies]
        hidden.workspace = true
        [dev-dependencies]
        fake = { package = "storage-driver", version = "1" }
    "#,
    );
    write(
        root,
        "crates/unused/room-b/Cargo.toml",
        "this excluded manifest need not parse",
    );
    package(root, "api/a", "entry-api", "");

    let config = Config::parse(
        r#"
        [workspace]
        [[layer]]
        name = "room"
        matches = ["crates/**"]
        may_depend_on = ["api"]
        forbid_dependencies = ["storage-*"]
        forbid_scopes = ["normal", "build"]
        [[layer]]
        name = "api"
        matches = ["api/*"]
    "#,
    )
    .unwrap();
    let report = analyze(root, &config).unwrap();
    let [diagnostic] = report.diagnostics() else {
        panic!("{:#?}", report.diagnostics());
    };
    assert_eq!(diagnostic.rule, RuleId::ForbiddenDependency);
    assert_eq!(diagnostic.path, Path::new("crates/room-a/Cargo.toml"));
    assert!(diagnostic.span.line > 1);
    assert!(diagnostic.message.contains("storage-driver"));
    assert!(diagnostic.message.contains("hidden"));
    let graph = dependency_graph(root, &config).unwrap();
    assert_eq!(graph.nodes().len(), 2);
    assert_eq!(graph.edges().len(), 1);
    assert!(
        graph
            .render(GraphFormat::Mermaid)
            .contains("n0 -->|normal| n1")
    );
    assert!(graph.render(GraphFormat::Dot).contains("n0 -> n1"));
}

#[test]
fn workspace_finds_implicit_path_members_and_rejects_cycles_and_layer_crossings() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    write(root, "Cargo.toml", "[workspace]\nmembers = [\"areas/one\"]");
    package(
        root,
        "areas/one",
        "one",
        "[dependencies]\ntwo = { path = \"../two\" }\n",
    );
    package(
        root,
        "areas/two",
        "two",
        "[dev-dependencies]\none = { path = \"../one\" }\n",
    );
    let config = Config::parse(
        r#"
        [workspace]
        [[layer]]
        name = "one"
        matches = ["areas/one"]
        required_directories = ["src/contracts"]
        require_companion_api = "-api"
        [[layer]]
        name = "two"
        matches = ["areas/two"]
        may_depend_on = ["one"]
    "#,
    )
    .unwrap();
    let report = analyze(root, &config).unwrap();
    let rules = report
        .diagnostics()
        .iter()
        .map(|item| item.rule)
        .collect::<Vec<_>>();
    for rule in [
        RuleId::LayerDependency,
        RuleId::DependencyCycle,
        RuleId::RequiredDirectory,
        RuleId::CompanionApi,
    ] {
        assert!(rules.contains(&rule), "{rules:?}");
    }
}

#[test]
fn workspace_does_not_count_registry_packages_as_local_edges() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"api\"]",
    );
    package(root, "app", "app", "[dependencies]\napi = \"1\"");
    package(root, "api", "api", "");
    let config = Config::parse("[workspace]").unwrap();
    assert!(analyze(root, &config).unwrap().is_clean());
    assert!(dependency_graph(root, &config).unwrap().edges().is_empty());
}

#[test]
fn workspace_member_and_layer_membership_diagnostics_locate_manifests() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"missing\"]",
    );
    package(root, "app", "app", "");
    let config = Config::parse(
        r#"
        [[layer]]
        name = "first"
        matches = ["app"]
        [[layer]]
        name = "also-first"
        matches = ["app"]
    "#,
    )
    .unwrap();
    let report = analyze(root, &config).unwrap();
    assert_eq!(report.diagnostics().len(), 2);
    assert_eq!(report.diagnostics()[0].rule, RuleId::WorkspaceMember);
    assert_eq!(report.diagnostics()[1].rule, RuleId::LayerMembership);
}

const ROOMS: &str = r#"
    [[rooms]]
    crate_name = "inventory"
    symbol = "Inventory"
    schema = "inventory"
    role = "inventory_writer"

    [rust]
    role_map = "roles.rs"
    room_symbol_type = "RoomId"
    forbidden_paths = ["std::fs", "legacy::transport"]
"#;

fn room(root: &Path, code: &str) {
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"room\", \"room-api\"]",
    );
    package(root, "room", "inventory", "");
    package(
        root,
        "room-api",
        "inventory-api",
        "[lib]\npath = \"library.rs\"",
    );
    write(
        root,
        "room-api/library.rs",
        r##"pub const DB_SCHEMA: &str = r#"inventory"#;"##,
    );
    write(
        root,
        "roles.rs",
        r#"match room { Self::Inventory => "inventory_writer" }"#,
    );
    write(root, "room/src/lib.rs", code);
}

#[test]
fn rust_lexer_ignores_strings_lifetimes_and_nested_comments() {
    let temp = TempDir::new().unwrap();
    room(
        temp.path(),
        r####"
        /* ignored /* also ignored */ RoomId::Other */
        // RoomId::{Other}
        const TEXT: &str = "RoomId::Other and \" std::fs";
        const RAW: &str = r##"RoomId::Other;"##;
        const BYTE: &[u8] = b"RoomId::Other";
        const RAW_BYTE: &[u8] = br#"RoomId::Other"#;
        let _ = c"RoomId::Other";
        fn f<'a>(text: &'a str) {
            let _ = ('\'', b'\\', '\u{1F600}', text, RoomId /* split */ :: Inventory);
        }
    "####,
    );
    let report = analyze(temp.path(), &Config::parse(ROOMS).unwrap()).unwrap();
    assert!(report.is_clean(), "{:#?}", report.diagnostics());
}

#[test]
fn rust_detects_cross_room_paths_import_evasion_and_role_parity() {
    let temp = TempDir::new().unwrap();
    room(
        temp.path(),
        r#"
        use wire::RoomId::*;
        use wire::{RoomId as Alias};
        use wire::RoomId::{Inventory, Other};
        use std::{io, fs};
        use wire::RoomId::Inventory as Hidden;
        fn f() { let _ = RoomId::r#Other; legacy::transport::run(); }
    "#,
    );
    write(
        temp.path(),
        "roles.rs",
        r#"
        match room {
            Self::Inventory => "different",
            RoomId::Inventory => "inventory_writer",
            Self::Ghost => "ghost"
        }
    "#,
    );
    let report = analyze(temp.path(), &Config::parse(ROOMS).unwrap()).unwrap();
    let count = |rule| {
        report
            .diagnostics()
            .iter()
            .filter(|item| item.rule == rule)
            .count()
    };
    assert_eq!(count(RuleId::RoomRoleMap), 3);
    assert_eq!(count(RuleId::RoomSymbol), 2);
    assert_eq!(count(RuleId::RustImport), 4);
    assert_eq!(count(RuleId::ForbiddenRustPath), 2);
}

#[test]
fn cfg_test_opt_out_keeps_items_that_can_compile_outside_tests() {
    let temp = TempDir::new().unwrap();
    room(
        temp.path(),
        r#"
        #[cfg(test)]
        mod test_mod { use wire::RoomId; fn f() { let _ = RoomId::Ignored; } }
        #[cfg(all(feature = "debug", test))]
        use wire::RoomId::AlsoIgnored;
        #[cfg(any(test, feature = "debug"))]
        fn still_checked() { let _ = RoomId::First; }
        #[cfg(not(test))]
        fn production() { let _ = RoomId::Second; }
    "#,
    );
    write(
        temp.path(),
        "room/tests/fixture.rs",
        "fn t() { let _ = RoomId::Integration; }",
    );
    let all = analyze(temp.path(), &Config::parse(ROOMS).unwrap()).unwrap();
    assert_eq!(all.diagnostics().len(), 5, "{:#?}", all.diagnostics());
    let config = Config::parse(&format!("{ROOMS}\nscan_tests = false")).unwrap();
    let production = analyze(temp.path(), &config).unwrap();
    assert_eq!(
        production.diagnostics().len(),
        2,
        "{:#?}",
        production.diagnostics()
    );
    assert!(
        production
            .diagnostics()
            .iter()
            .all(|item| item.rule == RuleId::RoomSymbol)
    );
}

#[test]
fn configuration_rejects_unknown_keys_and_invalid_room_types() {
    assert!(Config::parse("[rust]\nscan_test = false").is_err());
    assert!(
        Config::parse("[[layer]]\nname = \"a\"\nmatches = [\"a\"]\nmay_depend_on = [\"b\"]")
            .is_err()
    );
    let schema = serde_json::to_value(Config::schema()).unwrap();
    assert_eq!(schema["additionalProperties"], false);
    assert!(schema["properties"]["layer"].is_object());
    assert!(schema["properties"]["postgres"].is_object());
}

#[test]
fn workspace_excludes_glob_and_path_members_but_keeps_explicit_members() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    write(
        root,
        "Cargo.toml",
        r#"
        [workspace]
        members = ["app", "room", "helpers/*"]
        exclude = ["room", "helpers/skip", "standalone"]
    "#,
    );
    package(
        root,
        "app",
        "app",
        "[dependencies]\nstandalone = { path = \"../standalone\" }",
    );
    package(
        root,
        "room",
        "room",
        "[dependencies]\nstorage-driver = \"1\"",
    );
    package(root, "helpers/keep", "keep", "");
    package(
        root,
        "helpers/skip",
        "skip",
        "[dependencies]\nstorage-driver = \"1\"",
    );
    package(
        root,
        "standalone",
        "standalone",
        "[dependencies]\nstorage-driver = \"1\"",
    );
    let config = Config::parse(
        r#"
        [[layer]]
        name = "member"
        matches = ["**"]
        forbid_dependencies = ["storage-*"]
    "#,
    )
    .unwrap();
    let report = analyze(root, &config).unwrap();
    let [diagnostic] = report.diagnostics() else {
        panic!("{:#?}", report.diagnostics());
    };
    assert_eq!(diagnostic.rule, RuleId::ForbiddenDependency);
    assert_eq!(diagnostic.path, Path::new("room/Cargo.toml"));
    let graph = dependency_graph(root, &config).unwrap();
    let names = graph
        .nodes()
        .iter()
        .map(|node| node.package.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["app", "keep", "room"]);
}

#[test]
fn companion_schema_is_a_production_crate_root_public_str_constant() {
    let temp = TempDir::new().unwrap();
    room(temp.path(), "fn f() { let _ = RoomId::Inventory; }");
    let config = Config::parse(ROOMS).unwrap();
    for source in [
        r#"#[cfg(test)] mod tests { pub const DB_SCHEMA: &str = "inventory"; }"#,
        r#"mod sub { pub const DB_SCHEMA: &str = "inventory"; }"#,
        r#"const DB_SCHEMA: &str = "inventory";"#,
        r#"pub(crate) const DB_SCHEMA: &str = "inventory";"#,
        r#"pub const DB_SCHEMA: &Other = "inventory";"#,
        r#"#[cfg(all(test, feature = "sample"))] #[doc = "test marker"] pub const DB_SCHEMA: &str = "inventory";"#,
        "#![cfg(test)]\npub const DB_SCHEMA: &str = \"inventory\";",
        r#"pub const DB_SCHEMA: &str = { "inventory" };"#,
    ] {
        write(temp.path(), "room-api/library.rs", source);
        let report = analyze(temp.path(), &config).unwrap();
        let [diagnostic] = report.diagnostics() else {
            panic!("{source}: {:#?}", report.diagnostics());
        };
        assert_eq!(diagnostic.rule, RuleId::RoomSchema, "{source}");
    }
    for source in [
        r#"pub const DB_SCHEMA: &str = "inventory";"#,
        r#"pub const DB_SCHEMA: &'static str = "inventory";"#,
        r#"
            #[cfg(test)]
            pub const DB_SCHEMA: &str = "test_schema";
            #[cfg(not(test))]
            pub const DB_SCHEMA: &str = "inventory";
        "#,
    ] {
        write(temp.path(), "room-api/library.rs", source);
        let report = analyze(temp.path(), &config).unwrap();
        assert!(report.is_clean(), "{source}: {:#?}", report.diagnostics());
    }
}

#[test]
fn configured_room_layer_requires_bindings_for_all_implementation_packages() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    write(root, "Cargo.toml", "[workspace]\nmembers = [\"rooms/*\"]");
    for name in ["inventory", "inventory-api", "extra", "extra-api"] {
        package(root, &format!("rooms/{name}"), name, "");
    }
    for (api, schema) in [("inventory-api", "inventory"), ("extra-api", "extra")] {
        write(
            root,
            &format!("rooms/{api}/src/lib.rs"),
            &format!("pub const DB_SCHEMA: &str = {schema:?};"),
        );
    }
    write(
        root,
        "roles.rs",
        r#"match self { Self::Inventory => "inventory_writer" }"#,
    );
    let config = r#"
        [[layer]]
        name = "room"
        matches = ["rooms/*"]
        exclude = ["rooms/*-api"]
        require_companion_api = "-api"

        [[layer]]
        name = "api"
        matches = ["rooms/*-api"]
    "#;
    let configured = format!("{config}{ROOMS}\nroom_layer = \"room\"");
    let report = analyze(root, &Config::parse(&configured).unwrap()).unwrap();
    let [diagnostic] = report.diagnostics() else {
        panic!("{:#?}", report.diagnostics());
    };
    assert_eq!(diagnostic.rule, RuleId::RoomSchema);
    assert_eq!(diagnostic.path, Path::new("rooms/extra/Cargo.toml"));
    assert!(diagnostic.message.contains("has no [[rooms]] binding"));
    assert!(
        analyze(root, &Config::parse(&format!("{config}{ROOMS}")).unwrap())
            .unwrap()
            .is_clean()
    );
    assert!(
        Config::parse(&configured.replace("room_layer = \"room\"", "room_layer = \"unknown\""))
            .is_err()
    );
}
