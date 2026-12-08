use oxiarch::{Config, analyze};
use tempfile::TempDir;

const CONFIG: &str = r#"
[openapi]
spec = "routes.json"
route_prefixes = ["/v1"]
extension = "x-operation-ids"
catalogue = "catalogue.txt"
pattern = "^stock:[a-z]+$"
"#;

#[cfg(feature = "openapi")]
#[test]
fn checks_all_in_scope_operations_and_validates_references() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    std::fs::write(
        root.join("catalogue.txt"),
        "# identifiers\nstock:list\nstock:add\n",
    )
    .unwrap();
    std::fs::write(
        root.join("routes.json"),
        r##"{
      "openapi": "3.2.0",
      "components": {"pathItems":{"stock":{"post":{"x-operation-ids":"stock:add"}}}},
      "paths": {
        "/v1/stock": {
          "$ref": "#/components/pathItems/stock",
          "get": {"x-operation-ids":["stock:list"]},
          "patch": {"x-operation-ids":["misc:unknown", "stock:unknown"]},
          "query": {},
          "additionalOperations":{"SEARCH":{"x-operation-ids":"stock:list"}}
        },
        "/v10": {"get": {}},
        "/health": {"get": {}}
      }
    }"##,
    )
    .unwrap();
    let report = analyze(root, &Config::parse(CONFIG).unwrap()).unwrap();
    assert_eq!(report.diagnostics().len(), 3, "{:#?}", report.diagnostics());
    assert!(
        report
            .diagnostics()
            .iter()
            .all(|item| item.rule == oxiarch::RuleId::OpenApiTrace && item.span.line > 5)
    );
    assert_eq!(
        report
            .diagnostics()
            .iter()
            .filter(|item| item.message.contains("PATCH"))
            .count(),
        2
    );
    assert!(
        report
            .diagnostics()
            .iter()
            .any(|item| item.message.contains("QUERY"))
    );
}

#[cfg(not(feature = "openapi"))]
#[test]
fn feature_disabled_is_a_configuration_error() {
    let temp = TempDir::new().unwrap();
    let error = analyze(temp.path(), &Config::parse(CONFIG).unwrap()).unwrap_err();
    assert!(error.to_string().contains("requires the openapi feature"));
}
