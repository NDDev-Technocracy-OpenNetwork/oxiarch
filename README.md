# oxiarch

Check Cargo workspace boundaries, Rust room isolation and PostgreSQL 18/19
migrations from one TOML file. oxiarch reads local files and runs offline.

## Quickstart

From a checkout of this repository, run:

```sh
cargo install --path . --locked
```

Create `oxiarch.toml` next to the Cargo workspace manifest. Start with the
workspace check and enable other sections as needed.

```toml
[workspace]
```

```sh
oxiarch check
cargo oxiarch check --root ./backend --config oxiarch.toml --format json
oxiarch graph --format mermaid
oxiarch graph --format dot
oxiarch schema > oxiarch.schema.json
```

`--root` defaults to the working directory. A relative `--config` is resolved
against the root and defaults to `oxiarch.toml`. The CLI exits with `0` on success,
`1` for rule violations and `2` if arguments, configuration or file reads fail.
`check`, `graph` and `schema` write to standard output. The commands leave the
workspace untouched.

### Use as a library

The library works with default features disabled. Enable `openapi` to include
OpenAPI checks. The default `cli` feature builds both binaries.

```toml
[dependencies]
oxiarch = { version = "0.1.0", default-features = false }
```

```rust
use oxiarch::{Config, OutputFormat, analyze};

fn main() -> Result<(), oxiarch::Error> {
    let config = Config::load("oxiarch.toml")?;
    let report = analyze(".", &config)?;
    print!("{}", report.render(OutputFormat::Human)?);
    Ok(())
}
```

## Configuration

Start with the sections that match your project. The complete example is also in
[examples/oxiarch.toml](examples/oxiarch.toml).

```toml
[workspace]
manifest = "Cargo.toml"
detect_cycles = true

[[layer]]
name = "app"
matches = ["apps/*"]
may_depend_on = ["room", "api", "platform"]

[[layer]]
name = "room"
matches = ["rooms/*"]
exclude = ["rooms/*-api"]
may_depend_on = ["api", "platform"]
forbid_dependencies = ["storage-*"]
forbid_scopes = ["normal", "build", "dev"]
required_directories = ["src"]
require_companion_api = "-api"

[[layer]]
name = "api"
matches = ["rooms/*-api"]
may_depend_on = ["platform"]

[[layer]]
name = "platform"
matches = ["platform/*"]
may_depend_on = ["platform"]

[[rooms]]
crate_name = "inventory"
symbol = "Inventory"
schema = "inventory"
role = "inventory_writer"

[rust]
room_layer = "room"
role_map = "platform/database/src/roles.rs"
room_symbol_type = "RoomId"
companion_api_suffix = "-api"
db_schema_constant = "DB_SCHEMA"
db_schema_pattern = '^[a-z][a-z0-9_]*$'
scan_tests = true
forbidden_paths = ["legacy::transport"]

[postgres]
migrations = ["migrations"]
check_filenames = true
filename_pattern = '^(?P<version>[0-9]+)_[^.]+\.sql$'
min_guarded_version = 2
required_local_settings = ["lock_timeout", "statement_timeout"]
qualified_tables = true
row_level_security = true
allow_global_table_directive = true
tenant_schemas = ["inventory"]
require_policy = true
same_schema_foreign_keys = true

[postgres.tenant_column]
name = "tenant_id"
type = "uuid"
not_null = true
validate_matching_column = true

[postgres.grants]
enabled = true

[postgres.grants.owners]
shared = "shared_owner"

[[postgres.grants.shared_exceptions]]
schema = "shared"
object = "events"
roles = ["inventory_writer"]
privileges = ["INSERT"]

[postgres.safety]
concurrent_indexes = true
not_null_without_default = true
foreign_key_not_valid = true
alter_column_type = true
lock_table = true

[openapi]
spec = "api/openapi.json"
route_prefixes = ["/v1/inventory"]
extension = "x-operation-ids"
catalogue = "api/operation-ids.txt"
pattern = '^inventory:[a-z0-9-]+$'
```

- **Cargo workspace.** The root package, matching members, and in-tree path
  dependencies are checked. Cargo workspace exclusions filter glob matches
  and automatic path dependencies. Explicit members are always analyzed. Layer
  matches and excludes use workspace-relative directory paths with `/` as the
  separator and `.` for the root package. `*` and `?` stay within one path
  segment and `**` spans directories. Character classes such as `[a-z]` work
  in the Cargo member, layer, and forbidden dependency globs. Each package
  must match exactly one layer when layers are configured. Add a layer to its
  own `may_depend_on` list to permit edges within that layer. Cargo aliases
  resolve to package names, including inherited workspace dependencies.
  Declared target-specific, optional, build, and dev edges are analyzed
  independently of the host or currently selected features.
- **Rust rooms.** Set `[rust].room_layer` to a layer name to require a
  `[[rooms]]` binding for every package in that layer. The companion API
  library must declare exactly one crate-root `pub const` with the configured
  name and schema. Use `&str` or `&'static str` and keep it available outside
  test builds. The central role-map file
  uses match arms such as `Self::Inventory => "inventory_writer"` or
  `RoomId::Inventory => "inventory_writer"`. Its literal arms must match
  the configured rooms one to one. Each implementation names its own
  room variant directly. The Rust checks operate on tokens. Test code is
  included by default. With `scan_tests = false`, integration test directories
  and items gated exclusively to tests are skipped.
- **PostgreSQL.** Migration paths name directories or SQL files. If a version
  threshold is set, name the numeric regex capture `version`. Earlier versions
  are exempt from the SQL rules. Required `SET LOCAL` assignments go before the
  first other statement. Use a migration runner that supplies a transaction
  when configuring these settings. Created tables and tables whose RLS is
  changed must end the file with both RLS flags set. Place a permitted
  `-- oxiarch: global-table` on the line before the table declaration or at
  the end of its statement to exempt it from RLS, tenant and policy rules.
  Tenant schemas, names and grant roles use the exact PostgreSQL identifier
  after unquoted names have been folded to lowercase. The tenant column type
  check accepts PostgreSQL built-ins with or without `pg_catalog` qualification. Set
  `validate_matching_column = true` to apply the tenant type, nullability and
  enabled RLS rules when a table declares the key outside `tenant_schemas`.
  Shared grant exceptions name the exact relation and allowed privileges.
  Set `role` for one role or `roles` for a nonempty list of roles.
  Anonymous `DO` bodies are opaque.
  Review procedural SQL and runtime behavior separately.
- **OpenAPI.** Configure a JSON document and match route prefixes at path
  segment boundaries. An empty prefix list checks all paths. Each operation
  needs an extension containing a string ID or a nonempty array of string IDs.
  A catalogue has one ID per line, with blank lines and lines starting with
  `#` ignored. When you supply a catalogue and a regex, each ID must pass
  both. Bundle external path item references into the JSON document before
  analysis.

## Diagnostics

| Rule | Condition |
| --- | --- |
| OXA001 | A Cargo workspace member is missing its manifest |
| OXA002 | A workspace package matches zero or multiple layers |
| OXA003 | A local dependency crosses a disallowed layer boundary |
| OXA004 | A scoped dependency matches a forbidden package or alias |
| OXA005 | A package is missing a required directory |
| OXA006 | A package is missing its companion API |
| OXA007 | The declared workspace dependency graph contains a cycle |
| OXA101 | A room binding, companion package or public schema constant is missing or invalid |
| OXA102 | The central match arms disagree with the room-to-role mapping |
| OXA103 | A room implementation names another room's variant |
| OXA104 | A room implementation aliases its symbol or imports variants with a glob or brace group |
| OXA105 | Rust code references a forbidden path |
| OXA201 | A migration file name or version fails the configured rule |
| OXA202 | A migration contains an unterminated or unparseable statement |
| OXA203 | A required leading transaction-local setting is missing |
| OXA204 | A created or altered table is missing its schema |
| OXA205 | A table fails the final RLS check |
| OXA206 | A tenant column is missing or has the wrong type or nullability |
| OXA207 | A new table has no matching policy in the migration |
| OXA208 | A grant lacks explicit ownership or exceeds a shared exception |
| OXA209 | A foreign key crosses schemas or uses an unqualified table |
| OXA210 | An index is created or dropped without `CONCURRENTLY` |
| OXA211 | A required column is added without a default |
| OXA212 | A foreign key is added without deferred validation |
| OXA213 | A column type is changed in place |
| OXA214 | A migration takes an explicit table lock |
| OXA401 | An OpenAPI operation is missing a valid traceability ID |

Use `human` for terminal output, `json` for structured diagnostics and
`github` for workflow annotations. SARIF uses the 2.1.0 format.

```sh
oxiarch check --format sarif > oxiarch.sarif
```

In GitHub Actions, keep the SARIF file from exit code `1` and pass it to
the code scanning upload step. Exit code `2` means analysis did not finish.

## Runtime pairing

oxiarch checks workspace boundaries and migration source. Projects using
[oxirls](https://github.com/NDDev-Technocracy-OpenNetwork/oxirls) can pair
these checks with transaction-scoped PostgreSQL roles at runtime. The two
crates can be used independently.

## Development

Run `just setup`, then `just verify`. The test suite uses synthetic
workspaces and SQL files and needs no running PostgreSQL instance.

## License

Apache-2.0. If you reuse this work, credit [NDDev](https://nddev.ai) and
link to this repository. See [NOTICE](NOTICE).
