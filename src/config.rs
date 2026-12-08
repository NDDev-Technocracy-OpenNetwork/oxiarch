use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use schemars::{JsonSchema, Schema, schema_for};
use serde::Deserialize;

use crate::{Error, read};

/// The contents of oxiarch.toml. Each omitted engine section is disabled.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub workspace: Option<WorkspaceConfig>,
    #[serde(rename = "layer")]
    pub layers: Vec<LayerConfig>,
    pub rooms: Vec<RoomConfig>,
    pub rust: Option<RustConfig>,
    pub postgres: Option<PostgresConfig>,
    pub openapi: Option<OpenApiConfig>,
}

impl Config {
    /// Read and validate a TOML configuration file.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        let content = read(path)?;
        Self::parse(&content)
    }

    /// Parse and validate configuration from a TOML string.
    pub fn parse(source: &str) -> Result<Self, Error> {
        let config: Self = toml_edit::de::from_str(source)?;
        config.validate()?;
        Ok(config)
    }

    /// Generate the JSON Schema used by editors and by the schema command.
    pub fn schema() -> Schema {
        schema_for!(Self)
    }

    pub(crate) fn validate(&self) -> Result<(), Error> {
        let mut layer_names = BTreeSet::new();
        for layer in &self.layers {
            if layer.name.is_empty() || !layer_names.insert(&layer.name) {
                return Err(Error::Config(format!(
                    "empty or repeated layer name {:?}",
                    layer.name
                )));
            }
            if layer.matches.is_empty() {
                return Err(Error::Config(format!(
                    "layer {:?} needs at least one match",
                    layer.name
                )));
            }
            for directory in &layer.required_directories {
                relative(directory)?;
            }
            if layer.require_companion_api.as_deref() == Some("") {
                return Err(Error::Config(
                    "the companion suffix must be nonempty".into(),
                ));
            }
        }
        for layer in &self.layers {
            for name in &layer.may_depend_on {
                if !layer_names.contains(name) {
                    return Err(Error::Config(format!(
                        "layer {:?} names unknown layer {name:?}",
                        layer.name
                    )));
                }
            }
        }
        let (mut crates, mut symbols, mut schemas, mut roles) = (
            BTreeSet::new(),
            BTreeSet::new(),
            BTreeSet::new(),
            BTreeSet::new(),
        );
        for room in &self.rooms {
            if [&room.crate_name, &room.symbol, &room.schema, &room.role]
                .into_iter()
                .any(|value| value.is_empty())
                || !crates.insert(&room.crate_name)
                || !symbols.insert(&room.symbol)
                || !schemas.insert(&room.schema)
                || !roles.insert(&room.role)
            {
                return Err(Error::Config(format!(
                    "room {:?} must have a unique, nonempty crate name, symbol, schema and role",
                    room.crate_name
                )));
            }
        }
        if let Some(workspace) = &self.workspace {
            relative(&workspace.manifest)?;
        }
        if let Some(rust) = &self.rust {
            if let Some(name) = &rust.room_layer
                && !layer_names.contains(name)
            {
                return Err(Error::Config(format!(
                    "rust.room_layer names unknown layer {name:?}"
                )));
            }
            if let Some(pattern) = &rust.db_schema_pattern {
                regex::Regex::new(pattern)?;
            }
            if let Some(path) = &rust.role_map {
                relative(path)?;
            }
            if rust.companion_api_suffix.is_empty()
                || rust.db_schema_constant.is_empty()
                || rust.room_symbol_type.is_empty()
                || rust
                    .forbidden_paths
                    .iter()
                    .any(|path| path.split("::").any(str::is_empty))
            {
                return Err(Error::Config(
                    "invalid Rust symbol, suffix or forbidden path".into(),
                ));
            }
        }
        if let Some(postgres) = &self.postgres {
            for path in &postgres.migrations {
                relative(path)?;
            }
            let filename = postgres
                .filename_pattern
                .as_deref()
                .map(regex::Regex::new)
                .transpose()?;
            if let Some(column) = &postgres.tenant_column
                && (column.name.is_empty() || column.data_type.is_empty())
            {
                return Err(Error::Config(
                    "tenant column requires a name and type".into(),
                ));
            }
            if postgres.min_guarded_version.is_some()
                && filename
                    .as_ref()
                    .is_some_and(|regex| !regex.capture_names().any(|name| name == Some("version")))
            {
                return Err(Error::Config(
                    "the filename pattern needs a named version capture".into(),
                ));
            }
            for (schema, role) in &postgres.grants.owners {
                if schema.is_empty()
                    || role.is_empty()
                    || self
                        .rooms
                        .iter()
                        .any(|room| room.schema == *schema && room.role != *role)
                {
                    return Err(Error::Config(format!(
                        "invalid or conflicting grant owner for schema {schema:?}"
                    )));
                }
            }
            for exception in &postgres.grants.shared_exceptions {
                if exception.schema.is_empty()
                    || exception.object.is_empty()
                    || !exception.valid_roles()
                    || exception.privileges.is_empty()
                    || exception
                        .privileges
                        .iter()
                        .any(|name| name.is_empty() || name.eq_ignore_ascii_case("all"))
                {
                    return Err(Error::Config("grant exceptions require an exact schema, object, explicit privileges and either a nonempty role or a nonempty list of roles".into()));
                }
            }
        }
        if let Some(openapi) = &self.openapi {
            relative(&openapi.spec)?;
            if let Some(path) = &openapi.catalogue {
                relative(path)?;
            }
            if let Some(pattern) = &openapi.pattern {
                regex::Regex::new(pattern)?;
            }
            if openapi
                .route_prefixes
                .iter()
                .any(|prefix| !prefix.starts_with('/'))
            {
                return Err(Error::Config(
                    "OpenAPI route prefixes must start with /".into(),
                ));
            }
            if !openapi.extension.starts_with("x-") || openapi.extension.len() == 2 {
                return Err(Error::Config(
                    "the OpenAPI extension must start with x- and have a name".into(),
                ));
            }
            if openapi.catalogue.is_none() && openapi.pattern.is_none() {
                return Err(Error::Config(
                    "OpenAPI requires a catalogue or pattern".into(),
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceConfig {
    /// Cargo manifest relative to the analysis root.
    pub manifest: PathBuf,
    /// Check for cycles in the local workspace dependency graph.
    pub detect_cycles: bool,
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            manifest: "Cargo.toml".into(),
            detect_cycles: true,
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LayerConfig {
    pub name: String,
    /// Workspace-relative directory globs.
    pub matches: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Names of layers this layer may depend on, including itself where desired.
    #[serde(default)]
    pub may_depend_on: Vec<String>,
    /// Globs matched against the published package name and its manifest alias.
    #[serde(default)]
    pub forbid_dependencies: Vec<String>,
    #[serde(default = "all_scopes")]
    pub forbid_scopes: Vec<DependencyScope>,
    #[serde(default)]
    pub required_directories: Vec<PathBuf>,
    /// Suffix appended to a package name when looking for its companion.
    pub require_companion_api: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DependencyScope {
    Normal,
    Dev,
    Build,
}

fn all_scopes() -> Vec<DependencyScope> {
    vec![
        DependencyScope::Normal,
        DependencyScope::Dev,
        DependencyScope::Build,
    ]
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoomConfig {
    pub crate_name: String,
    pub symbol: String,
    pub schema: String,
    pub role: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct RustConfig {
    /// Require a room binding for every package in this layer.
    pub room_layer: Option<String>,
    pub role_map: Option<PathBuf>,
    pub companion_api_suffix: String,
    pub db_schema_constant: String,
    /// Optional regex matched against the declared schema string.
    pub db_schema_pattern: Option<String>,
    pub room_symbol_type: String,
    pub forbidden_paths: Vec<String>,
    pub scan_tests: bool,
}

impl Default for RustConfig {
    fn default() -> Self {
        Self {
            room_layer: None,
            role_map: None,
            companion_api_suffix: "-api".into(),
            db_schema_constant: "DB_SCHEMA".into(),
            db_schema_pattern: None,
            room_symbol_type: "Room".into(),
            forbidden_paths: Vec::new(),
            scan_tests: true,
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PostgresConfig {
    pub migrations: Vec<PathBuf>,
    /// Regex matched against the file name. Capture the numeric version as "version" when guarding by version.
    pub filename_pattern: Option<String>,
    pub check_filenames: bool,
    /// Files below this numeric version are exempt from SQL rules.
    pub min_guarded_version: Option<u64>,
    pub required_local_settings: Vec<String>,
    pub qualified_tables: bool,
    pub row_level_security: bool,
    pub allow_global_table_directive: bool,
    pub tenant_schemas: Vec<String>,
    pub tenant_column: Option<TenantColumn>,
    pub require_policy: bool,
    pub grants: GrantConfig,
    pub same_schema_foreign_keys: bool,
    pub safety: SafetyConfig,
}

impl Default for PostgresConfig {
    fn default() -> Self {
        Self {
            migrations: vec!["migrations".into()],
            check_filenames: true,
            filename_pattern: Some(r"^(?P<version>[0-9]+)_[^.]+\.sql$".into()),
            min_guarded_version: None,
            required_local_settings: Vec::new(),
            qualified_tables: true,
            row_level_security: true,
            allow_global_table_directive: false,
            tenant_schemas: Vec::new(),
            tenant_column: None,
            require_policy: false,
            grants: GrantConfig::default(),
            same_schema_foreign_keys: true,
            safety: SafetyConfig::default(),
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TenantColumn {
    pub name: String,
    #[serde(rename = "type")]
    pub data_type: String,
    #[serde(default = "yes")]
    pub not_null: bool,
    /// Also check tables that declare this column outside the configured tenant schemas.
    #[serde(default)]
    pub validate_matching_column: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GrantConfig {
    pub enabled: bool,
    /// Room mappings provide default owners. Explicit entries can cover other schemas.
    pub owners: BTreeMap<String, String>,
    pub shared_exceptions: Vec<GrantException>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("oneOf" = [
    { "required": ["role"], "not": { "required": ["roles"] }, "properties": { "role": { "type": "string", "minLength": 1 } } },
    { "required": ["roles"], "not": { "required": ["role"] }, "properties": { "roles": { "type": "array", "minItems": 1, "items": { "type": "string", "minLength": 1 } } } }
]))]
pub struct GrantException {
    pub schema: String,
    pub object: String,
    /// Use either role or roles for this exception.
    pub role: Option<String>,
    pub roles: Option<Vec<String>>,
    pub privileges: Vec<String>,
}

impl GrantException {
    fn valid_roles(&self) -> bool {
        match (&self.role, &self.roles) {
            (Some(role), None) => !role.trim().is_empty(),
            (None, Some(roles)) => {
                !roles.is_empty() && roles.iter().all(|role| !role.trim().is_empty())
            }
            _ => false,
        }
    }

    pub(crate) fn includes_role(&self, role: &str) -> bool {
        self.role.as_deref() == Some(role)
            || self
                .roles
                .as_ref()
                .is_some_and(|roles| roles.iter().any(|entry| entry == role))
    }
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SafetyConfig {
    /// Require CONCURRENTLY for CREATE INDEX and DROP INDEX.
    pub concurrent_indexes: bool,
    pub not_null_without_default: bool,
    pub foreign_key_not_valid: bool,
    pub alter_column_type: bool,
    pub lock_table: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenApiConfig {
    pub spec: PathBuf,
    #[serde(default)]
    pub route_prefixes: Vec<String>,
    pub extension: String,
    /// Newline-delimited IDs. Blank lines and lines starting with # are ignored.
    pub catalogue: Option<PathBuf>,
    /// Regex applied to each ID. When a catalogue is also set, both checks must pass.
    pub pattern: Option<String>,
}

fn relative(path: &Path) -> Result<(), Error> {
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return Err(Error::Config(format!(
            "expected a root-relative path, got {}",
            path.display()
        )));
    }
    Ok(())
}
