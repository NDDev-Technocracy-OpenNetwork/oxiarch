use oxiarch::{Config, OutputFormat, Report, RuleId, analyze};
use tempfile::TempDir;

const SETTINGS: &str = r#"
[postgres]
required_local_settings = ["lock_timeout", "statement_timeout"]
allow_global_table_directive = true
tenant_schemas = ["Orders"]
require_policy = true
[postgres.tenant_column]
name = "tenant_id"
type = "uuid"
[postgres.grants]
enabled = true
[postgres.grants.owners]
"Orders" = "Orders Owner"
shared = "shared_owner"
[[postgres.grants.shared_exceptions]]
schema = "shared"
object = "events"
role = "Orders Owner"
privileges = ["INSERT"]
"#;

const HEADER: &str = "SET LOCAL lock_timeout TO '3s';\nSET LOCAL statement_timeout = E'5s';\n";

fn run(sql: &str, settings: &str) -> Report {
    let temp = TempDir::new().unwrap();
    std::fs::create_dir(temp.path().join("migrations")).unwrap();
    std::fs::write(temp.path().join("migrations/002_create.sql"), sql).unwrap();
    analyze(temp.path(), &Config::parse(settings).unwrap()).unwrap()
}

fn rules(report: &Report) -> Vec<RuleId> {
    report.diagnostics().iter().map(|item| item.rule).collect()
}

#[test]
fn accepts_quoted_names_opaque_do_and_ordered_ddl() {
    let report = run(
        &format!(
            "{HEADER}{}",
            r#"
        /* outer /* nested ; */ outer */
        DO LANGUAGE plpgsql $tag$ BEGIN RAISE NOTICE 'ALTER TABLE unqualified;'; END $tag$;
        CREATE TABLE "Orders"."Line.Items" (
            id int,
            tenant_id uuid NOT NULL,
            parent int REFERENCES "Orders"."Line.Items" (id),
            description text DEFAULT 'a;''b'
        );
        ALTER TABLE "Orders"."Line.Items"
            ENABLE ROW LEVEL SECURITY,
            FORCE ROW LEVEL SECURITY;
        CREATE POLICY own ON "Orders"."Line.Items" USING (true);
        GRANT USAGE ON SCHEMA "Orders" TO "Orders Owner";
        GRANT SELECT (id) ON "Orders"."Line.Items" TO "Orders Owner";
        GRANT INSERT ON shared.events TO "Orders Owner";
        CREATE TABLE shared.codes(id int); -- oxiarch: global-table
    "#
        ),
        SETTINGS,
    );
    assert!(report.is_clean(), "{:#?}", report.diagnostics());
}

#[test]
fn requires_final_rls_and_policy_state_in_same_migration() {
    let report = run(
        &format!(
            "{HEADER}{}",
            r#"
        CREATE TABLE "Orders".items (tenant_id uuid);
        ALTER TABLE "Orders".items ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY;
        CREATE POLICY own ON "Orders".items USING (true);
        DROP POLICY own ON "Orders".items;
        ALTER TABLE "Orders".items NO FORCE ROW LEVEL SECURITY, DISABLE ROW LEVEL SECURITY;
        ALTER TABLE "Orders".legacy NO FORCE ROW LEVEL SECURITY;
    "#
        ),
        SETTINGS,
    );
    let ids = rules(&report);
    assert_eq!(
        ids.iter()
            .filter(|rule| **rule == RuleId::RowLevelSecurity)
            .count(),
        2,
        "{:#?}",
        report.diagnostics()
    );
    assert!(ids.contains(&RuleId::RowPolicy));
    assert!(ids.contains(&RuleId::TenantColumn));
    assert!(
        !ids.contains(&RuleId::SqlSyntax),
        "{:#?}",
        report.diagnostics()
    );
}

#[test]
fn ignores_lookalike_sql_directives_in_strings_and_blocks() {
    let report = run(
        &format!(
            "{HEADER}{}",
            r#"
        DO $$ BEGIN
          -- oxiarch: global-table
          EXECUTE 'CREATE TABLE hidden (id int)';
        END $$;
        CREATE TABLE shared.codes (note text DEFAULT '-- oxiarch: global-table');
    "#
        ),
        SETTINGS,
    );
    assert_eq!(
        rules(&report),
        [RuleId::RowLevelSecurity, RuleId::RowPolicy]
    );
}

#[test]
fn checks_all_foreign_keys_in_multi_action_alter_and_create() {
    let report = run(
        &format!(
            "{HEADER}{}",
            r#"
        -- oxiarch: global-table
        CREATE TABLE "Orders".items (
            parent int REFERENCES items(id),
            CONSTRAINT other FOREIGN KEY (parent) REFERENCES shared.items(id)
        );
        ALTER TABLE "Orders".items
            ADD COLUMN first int REFERENCES "Orders".items(id),
            ADD CONSTRAINT bad1 FOREIGN KEY (first) REFERENCES items(id) NOT VALID,
            ADD CONSTRAINT bad2 FOREIGN KEY (first) REFERENCES shared.items(id);
        ALTER TABLE items ADD COLUMN other int;
    "#
        ),
        SETTINGS,
    );
    assert_eq!(
        rules(&report)
            .iter()
            .filter(|id| **id == RuleId::ForeignKey)
            .count(),
        4,
        "{:#?}",
        report.diagnostics()
    );
    assert!(rules(&report).contains(&RuleId::QualifiedTable));
    assert!(
        !rules(&report).contains(&RuleId::SqlSyntax),
        "{:#?}",
        report.diagnostics()
    );
}

#[test]
fn rejects_public_membership_and_overbroad_or_misdirected_grants() {
    let report = run(
        &format!(
            "{HEADER}{}",
            r#"
        GRANT SELECT ON "Orders".items TO PUBLIC;
        GRANT inventory_writer TO api_login;
        GRANT SELECT ON "Orders".items, shared.events TO "Orders Owner";
        GRANT INSERT, SELECT ON shared.events TO "Orders Owner";
        GRANT INSERT ON shared.events TO "Orders Owner" WITH GRANT OPTION;
        GRANT INSERT ON shared.unknown TO "Orders Owner";
        GRANT SELECT ON items TO "Orders Owner";
        GRANT SELECT ON ALL TABLES IN SCHEMA shared TO shared_owner;
        GRANT USAGE ON SCHEMA unknown TO guest;
        ALTER DEFAULT PRIVILEGES IN SCHEMA shared GRANT INSERT ON TABLES TO "Orders Owner";
    "#
        ),
        SETTINGS,
    );
    assert_eq!(
        rules(&report),
        vec![RuleId::Grant; 10],
        "{:#?}",
        report.diagnostics()
    );
}

#[test]
fn respects_leading_settings_and_migration_versions() {
    let source = "SET LOCAL lock_timeout TO '3s'; SELECT 1;\nSET LOCAL statement_timeout = '1s';";
    let report = run(source, SETTINGS);
    assert_eq!(rules(&report), [RuleId::LocalSetting]);
    let guarded = SETTINGS.replace("[postgres]", "[postgres]\nmin_guarded_version = 3");
    assert!(run("CREATE TABLE name();", &guarded).is_clean());

    let temp = TempDir::new().unwrap();
    std::fs::create_dir(temp.path().join("migrations")).unwrap();
    std::fs::write(temp.path().join("migrations/no-version.sql"), "SELECT 1;").unwrap();
    let report = analyze(temp.path(), &Config::parse("[postgres]").unwrap()).unwrap();
    assert_eq!(rules(&report), [RuleId::MigrationName]);
    let config = Config::parse("[postgres]\ncheck_filenames = false").unwrap();
    assert!(analyze(temp.path(), &config).unwrap().is_clean());
}

#[test]
fn optional_lock_hazards_are_independent_and_ast_based() {
    let settings = r#"
        [postgres]
        row_level_security = false
        [postgres.safety]
        concurrent_indexes = true
        not_null_without_default = true
        foreign_key_not_valid = true
        alter_column_type = true
        lock_table = true
    "#;
    let report = run(
        r#"
        CREATE INDEX hazard ON catalog.stock (id);
        CREATE INDEX CONCURRENTLY ok ON catalog.stock (id);
        DROP INDEX catalog.hazard;
        DROP /* comment */ INDEX CONCURRENTLY IF EXISTS catalog.ok;
        ALTER TABLE catalog.stock
          ADD COLUMN must_backfill int NOT NULL,
          ADD COLUMN skip_backfill int DEFAULT 0 NOT NULL,
          ADD CONSTRAINT hazard FOREIGN KEY (id) REFERENCES catalog.parent(id),
          ADD CONSTRAINT ok FOREIGN KEY (id) REFERENCES catalog.parent(id) NOT VALID,
          ALTER COLUMN id TYPE bigint;
        LOCK TABLE catalog.stock IN ACCESS EXCLUSIVE MODE;
    "#,
        settings,
    );
    assert_eq!(
        rules(&report),
        [
            RuleId::IndexConcurrently,
            RuleId::IndexConcurrently,
            RuleId::AddNotNull,
            RuleId::ValidateForeignKey,
            RuleId::AlterColumnType,
            RuleId::LockTable,
        ],
        "{:#?}",
        report.diagnostics()
    );
}

#[test]
fn preserves_statement_byte_and_column_ranges_and_sarif_links() {
    let report = run(
        "SELECT 'é'; ALTER TABLE items ADD COLUMN x int;",
        "[postgres]",
    );
    let [diagnostic] = report.diagnostics() else {
        panic!("{:#?}", report.diagnostics());
    };
    assert_eq!(diagnostic.rule, RuleId::QualifiedTable);
    assert_eq!(diagnostic.span.start_byte, 13);
    assert_eq!(diagnostic.span.column, 13);
    assert_eq!(diagnostic.span.line, 1);
    let sarif: serde_json::Value =
        serde_json::from_str(&report.render(OutputFormat::Sarif).unwrap()).unwrap();
    assert_eq!(sarif["version"], "2.1.0");
    let run = &sarif["runs"][0];
    assert_eq!(run["tool"]["driver"]["name"], "oxiarch");
    assert_eq!(run["tool"]["driver"]["rules"][0]["id"], "OXA204");
    let result = &run["results"][0];
    assert_eq!(result["ruleId"], "OXA204");
    assert_eq!(result["ruleIndex"], 0);
    let physical = &result["locations"][0]["physicalLocation"];
    assert_eq!(
        physical["artifactLocation"]["uri"],
        "migrations/002_create.sql"
    );
    assert_eq!(physical["region"]["startColumn"], 13);
    assert_eq!(physical["region"]["endColumn"], diagnostic.span.end_column);

    let github = report.render(OutputFormat::Github).unwrap();
    assert!(github.starts_with("::error file=migrations/002_create.sql,line=1,col=13,"));
    assert!(
        report
            .render(OutputFormat::Human)
            .unwrap()
            .contains("[OXA204]")
    );
    let json: serde_json::Value =
        serde_json::from_str(&report.render(OutputFormat::Json).unwrap()).unwrap();
    assert_eq!(json[0]["rule"], "OXA204");
}

#[test]
fn unterminated_quoted_strings_and_comments_are_diagnostics() {
    for sql in [
        "SELECT 'unclosed",
        "SELECT E'unclosed",
        "DO $tag$ BEGIN",
        "/* open /* nested */",
        "SELECT \"unterminated",
    ] {
        let report = run(sql, "[postgres]");
        assert_eq!(rules(&report), [RuleId::SqlSyntax], "{sql}");
    }
}

#[test]
fn tenant_column_uses_the_final_type_name_and_nullability() {
    let report = run(
        &format!(
            "{HEADER}{}",
            r#"
        CREATE TABLE "Orders".items (original uuid);
        ALTER TABLE "Orders".items RENAME COLUMN original TO tenant_id;
        ALTER TABLE "Orders".items
            ALTER COLUMN tenant_id SET NOT NULL,
            ENABLE ROW LEVEL SECURITY,
            FORCE ROW LEVEL SECURITY;
        CREATE POLICY own ON "Orders".items USING (true);

        CREATE TABLE "Orders".secondary (tenant_id uuid, PRIMARY KEY (tenant_id));
        ALTER TABLE "Orders".secondary ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY;
        CREATE POLICY own ON "Orders".secondary USING (true);

        ALTER TABLE "Orders".existing ALTER COLUMN tenant_id TYPE text;
    "#
        ),
        SETTINGS,
    );
    assert_eq!(
        rules(&report),
        [RuleId::TenantColumn],
        "{:#?}",
        report.diagnostics()
    );
    assert!(report.diagnostics()[0].message.contains("existing"));
}

#[test]
fn tenant_types_accept_catalog_qualification_and_keep_other_schemas_distinct() {
    let settings = r#"
        [postgres]
        tenant_schemas = ["inventory"]
        row_level_security = false
        [postgres.tenant_column]
        name = "tenant_id"
        type = "uuid"
    "#;
    for ty in [
        "uuid",
        "pg_catalog.uuid",
        "PG_CATALOG.UUID",
        "\"pg_catalog\".uuid",
        "\"PG_CATALOG\".uuid",
    ] {
        let create = format!("CREATE TABLE inventory.items (tenant_id {ty} NOT NULL);");
        let report = run(&create, settings);
        assert!(report.is_clean(), "{ty}: {:#?}", report.diagnostics());
    }
    let input = r#"
        CREATE TABLE inventory.items (tenant_id text NOT NULL);
        ALTER TABLE inventory.items ALTER COLUMN tenant_id TYPE "pg_catalog".uuid;
    "#;
    assert!(run(input, settings).is_clean());
    let unqualified = "CREATE TABLE inventory.items (tenant_id uuid NOT NULL);";
    assert!(
        run(
            unqualified,
            &settings.replace("type = \"uuid\"", "type = \"pg_catalog.uuid\"")
        )
        .is_clean()
    );

    let foreign = "CREATE TABLE inventory.items (tenant_id audit.uuid NOT NULL);";
    assert_eq!(rules(&run(foreign, settings)), [RuleId::TenantColumn]);
    let array = "CREATE TABLE inventory.items (tenant_id pg_catalog.uuid[] NOT NULL);";
    assert!(
        run(
            array,
            &settings.replace("type = \"uuid\"", "type = \"uuid[]\"")
        )
        .is_clean()
    );
}

#[test]
fn matching_tenant_columns_extend_type_nullability_and_rls_rules() {
    let settings = r#"
        [postgres]
        tenant_schemas = ["inventory"]
        allow_global_table_directive = true
        [postgres.tenant_column]
        name = "tenant_id"
        type = "uuid"
    "#;
    let enabled = format!("{settings}\nvalidate_matching_column = true");
    let wrong = "CREATE TABLE audit.events (tenant_id text NOT NULL);";
    assert_eq!(
        rules(&run(wrong, &enabled)),
        [RuleId::RowLevelSecurity, RuleId::TenantColumn]
    );
    assert_eq!(rules(&run(wrong, settings)), [RuleId::RowLevelSecurity]);
    let global = format!("-- oxiarch: global-table\n{wrong}");
    assert!(run(&global, &enabled).is_clean());

    let rls = "ALTER TABLE audit.events ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY;";
    let nullable = format!("CREATE TABLE audit.events (tenant_id uuid);\n{rls}");
    assert_eq!(rules(&run(&nullable, &enabled)), [RuleId::TenantColumn]);
    let correct = format!("CREATE TABLE audit.events (tenant_id uuid NOT NULL);\n{rls}");
    assert!(run(&correct, &enabled).is_clean());

    let added = "ALTER TABLE audit.events ADD COLUMN tenant_id uuid NOT NULL;";
    assert_eq!(rules(&run(added, &enabled)), [RuleId::RowLevelSecurity]);
    assert!(run(added, settings).is_clean());
    let disabled_rls = enabled.replace("[postgres]", "[postgres]\nrow_level_security = false");
    assert_eq!(rules(&run(wrong, &disabled_rls)), [RuleId::TenantColumn]);
}
