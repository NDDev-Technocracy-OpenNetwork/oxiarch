#![cfg(feature = "cli")]

use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

fn check(exe: &str, path: &Path, prefix: &[&str], extra: &[&str]) -> Output {
    Command::new(exe)
        .args(prefix)
        .args(["check", "--root"])
        .arg(path)
        .args(extra)
        .output()
        .unwrap()
}

#[test]
fn binaries_honor_exit_codes_config_and_cargo_plugin_arguments() {
    let temp = TempDir::new().unwrap();
    let base = temp.path();
    let exe = env!("CARGO_BIN_EXE_oxiarch");
    let cargo_plugin = env!("CARGO_BIN_EXE_cargo-oxiarch");
    std::fs::write(base.join("clean.toml"), "").unwrap();
    let clean = check(
        exe,
        base,
        &[],
        &["--config", "clean.toml", "--format", "json"],
    );
    assert_eq!(clean.status.code(), Some(0));
    assert_eq!(String::from_utf8(clean.stdout).unwrap().trim(), "[]");

    let clean = check(
        cargo_plugin,
        base,
        &["oxiarch"],
        &["--config", "clean.toml"],
    );
    assert_eq!(clean.status.code(), Some(0), "{:?}", clean.stderr);
    let missing = check(exe, base, &[], &[]);
    assert_eq!(missing.status.code(), Some(2));

    std::fs::write(
        base.join("oxiarch.toml"),
        "[postgres]\nmigrations = [\"001_sample.sql\"]",
    )
    .unwrap();
    std::fs::write(
        base.join("001_sample.sql"),
        "CREATE TABLE unqualified (id int);",
    )
    .unwrap();
    let violations = check(exe, base, &[], &["--format", "github"]);
    assert_eq!(violations.status.code(), Some(1));
    assert!(
        String::from_utf8(violations.stdout)
            .unwrap()
            .contains("title=OXA204")
    );
    let invalid_args = check(exe, base, &[], &["--format", "yaml"]);
    assert_eq!(invalid_args.status.code(), Some(2));
}

#[test]
fn schema_and_graph_commands_write_to_stdout() {
    let exe = env!("CARGO_BIN_EXE_oxiarch");
    let output = Command::new(exe).arg("schema").output().unwrap();
    assert!(output.status.success());
    let schema: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(schema["properties"]["workspace"].is_object());
    assert!(schema["$defs"]["RustConfig"]["properties"]["room_layer"].is_object());
    let matching = &schema["$defs"]["TenantColumn"]["properties"]["validate_matching_column"];
    assert_eq!(matching["type"], "boolean");
    assert_eq!(matching["default"], false);
    let exception = &schema["$defs"]["GrantException"];
    assert!(exception["properties"]["role"].is_object());
    assert!(exception["properties"]["roles"].is_object());
    assert_eq!(
        exception["oneOf"][0]["required"],
        serde_json::json!(["role"])
    );
    assert_eq!(
        exception["oneOf"][1]["required"],
        serde_json::json!(["roles"])
    );

    oxiarch::Config::parse(include_str!("../examples/oxiarch.toml")).unwrap();

    let temp = TempDir::new().unwrap();
    std::fs::write(
        temp.path().join("Cargo.toml"),
        "[package]\nname = \"example\"",
    )
    .unwrap();
    std::fs::write(temp.path().join("oxiarch.toml"), "[workspace]").unwrap();
    for (format, header) in [("mermaid", "flowchart LR"), ("dot", "digraph workspace")] {
        let output = Command::new(exe)
            .arg("graph")
            .arg("--root")
            .arg(temp.path())
            .args(["--format", format])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .starts_with(header)
        );
    }
}
