#[test]
fn dependency_requirements_are_caret_compatible_and_resolve_to_the_registry_baseline() {
    let manifest = toml_edit::Document::parse(include_str!("../Cargo.toml")).unwrap();
    let lockfile = toml_edit::Document::parse(include_str!("../Cargo.lock")).unwrap();
    let packages = lockfile["package"].as_array_of_tables().unwrap();
    let authors = manifest["package"]["authors"].as_array().unwrap();
    assert_eq!(
        authors.get(0).and_then(toml_edit::Value::as_str),
        Some("Danil Silantyev, NDDev")
    );
    for section in ["dependencies", "dev-dependencies"] {
        let dependencies = manifest[section].as_table().unwrap();
        for (name, dependency) in dependencies {
            let requirement = dependency
                .as_str()
                .or_else(|| dependency.get("version").and_then(toml_edit::Item::as_str))
                .unwrap();
            let pieces: Vec<_> = requirement.split('.').collect();
            assert!(
                pieces.len() == 3 && pieces.iter().all(|piece| piece.parse::<u32>().is_ok()),
                "{name}: {requirement}"
            );
            let resolved = packages
                .iter()
                .find(|package| package["name"].as_str() == Some(name))
                .unwrap();
            let version = resolved["version"].as_str().unwrap();
            assert_eq!(version.split('+').next(), Some(requirement), "{name}");
        }
    }
}
