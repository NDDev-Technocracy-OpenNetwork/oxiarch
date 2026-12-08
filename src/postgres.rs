mod grants;
mod split;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use regex::Regex;
use sqlparser::ast::AlterDefaultPrivilegesOperation;
use sqlparser::ast::{
    AlterColumnOperation, AlterTable, AlterTableOperation, ArrayElemTypeDef, ColumnDef,
    ColumnOption, ContextModifier, CreateTable, DataType, Expr, ForeignKeyConstraint, Ident,
    ObjectName, ObjectType, RenameTableNameKind, Set, Statement, TableConstraint,
};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::Token;

use crate::config::{PostgresConfig, RoomConfig, TenantColumn};
use crate::diagnostics::Lines;
use crate::{Error, Report, RuleId, Span, files, read};

use grants::Grants;

const PARSER_RECURSION_LIMIT: usize = 64;

pub(crate) fn check(
    root: &Path,
    settings: &PostgresConfig,
    rooms: &[RoomConfig],
    report: &mut Report,
) -> Result<(), Error> {
    let filename = settings
        .filename_pattern
        .as_deref()
        .map(Regex::new)
        .transpose()?;
    let tenant = settings
        .tenant_column
        .as_ref()
        .map(Tenant::compile)
        .transpose()?;
    let grants = Grants::new(&settings.grants, rooms);
    for path in migrations(root, &settings.migrations)? {
        let relative = files::relative(root, &path);
        let name = path
            .file_name()
            .expect("migration file name")
            .to_string_lossy();
        let captures = filename
            .as_ref()
            .and_then(|pattern| pattern.captures(&name));
        if settings.check_filenames && filename.is_some() && captures.is_none() {
            report.add(
                RuleId::MigrationName,
                &relative,
                Span::start(),
                format!("migration file {name:?} must match the configured filename pattern"),
            );
        }
        if let Some(minimum) = settings.min_guarded_version {
            let version = if filename.is_some() {
                captures
                    .as_ref()
                    .and_then(|captures| captures.name("version"))
                    .map(|matched| matched.as_str())
            } else {
                Some(
                    name.split(|character: char| !character.is_ascii_digit())
                        .next()
                        .unwrap_or_default(),
                )
            }
            .and_then(|version| version.parse::<u64>().ok());
            match version {
                Some(version) if version < minimum => continue,
                Some(_) => {}
                None => {
                    if captures.is_some() || !settings.check_filenames || filename.is_none() {
                        report.add(
                            RuleId::MigrationName,
                            &relative,
                            Span::start(),
                            format!("migration file {name:?} must contain a numeric version"),
                        );
                    }
                }
            }
        }
        let source = read(&path)?;
        let mut migration = Migration {
            path: &relative,
            settings,
            tenant: tenant.as_ref(),
            grants: &grants,
            tables: BTreeMap::new(),
            report,
        };
        migration.check(&source);
    }
    Ok(())
}

fn migrations(root: &Path, sources: &[PathBuf]) -> Result<BTreeSet<PathBuf>, Error> {
    let mut result = BTreeSet::new();
    for source in sources {
        let path = root.join(source);
        let metadata = path.metadata().map_err(|source| Error::Io {
            path: path.clone(),
            source,
        })?;
        if metadata.is_file() {
            result.insert(path);
        } else {
            for entry in files::walk(&path) {
                let entry = entry?;
                if entry.file_type().is_file()
                    && entry
                        .path()
                        .extension()
                        .is_some_and(|extension| extension.eq_ignore_ascii_case("sql"))
                {
                    result.insert(entry.into_path());
                }
            }
        }
    }
    Ok(result)
}

struct Tenant<'a> {
    config: &'a TenantColumn,
    data_type: String,
}

impl<'a> Tenant<'a> {
    fn compile(config: &'a TenantColumn) -> Result<Self, Error> {
        let data_type = parse_data_type(&config.data_type).map_err(|error| {
            Error::Config(format!(
                "invalid tenant column type {:?}: {error}",
                config.data_type
            ))
        })?;
        Ok(Self {
            config,
            data_type: tenant_type_name(&data_type),
        })
    }

    fn accepts(&self, column: &KnownColumn) -> bool {
        column
            .data_type
            .as_ref()
            .is_none_or(|data_type| *data_type == self.data_type)
            && (!self.config.not_null || column.not_null != Some(false))
    }
}

fn parse_data_type(source: &str) -> Result<DataType, ParserError> {
    let dialect = PostgreSqlDialect {};
    let mut parser = parser(&dialect, source)?;
    let data_type = parser.parse_data_type()?;
    if parser.peek_token_ref().token != Token::EOF {
        return Err(ParserError::ParserError(
            "unexpected tokens after type".into(),
        ));
    }
    Ok(data_type)
}

fn tenant_type_name(data_type: &DataType) -> String {
    if let DataType::Array(ArrayElemTypeDef::SquareBracket(element, size)) = data_type {
        let size = size.map(|size| size.to_string()).unwrap_or_default();
        return format!("{}[{size}]", tenant_type_name(element));
    }
    if let DataType::Custom(name, modifiers) = data_type
        && let [catalogue, name] = name.0.as_slice()
        && catalogue
            .as_ident()
            .is_some_and(|name| name.value.eq_ignore_ascii_case("pg_catalog"))
    {
        let unqualified = DataType::Custom(ObjectName(vec![name.clone()]), modifiers.clone());
        if let Ok(builtin) = parse_data_type(&unqualified.to_string())
            && !matches!(builtin, DataType::Custom(..))
        {
            return builtin.to_string();
        }
    }
    data_type.to_string()
}

fn parser<'a>(dialect: &'a PostgreSqlDialect, source: &str) -> Result<Parser<'a>, ParserError> {
    Parser::new(dialect)
        .with_recursion_limit(PARSER_RECURSION_LIMIT)
        .try_with_sql(source)
}

fn parse(statement: &split::Statement<'_>) -> Result<Vec<Statement>, ParserError> {
    let dialect = PostgreSqlDialect {};
    if let Some(range) = &statement.concurrent_drop {
        // The PostgreSQL grammar permits this keyword, but the DROP AST has no field for it.
        let mut sql = statement.sql.to_owned();
        sql.replace_range(range.clone(), &" ".repeat(range.len()));
        parser(&dialect, &sql)?.parse_statements()
    } else {
        parser(&dialect, statement.sql)?.parse_statements()
    }
}

type TableName = Vec<String>;

struct Migration<'a> {
    path: &'a Path,
    settings: &'a PostgresConfig,
    tenant: Option<&'a Tenant<'a>>,
    grants: &'a Grants<'a>,
    tables: BTreeMap<TableName, Table>,
    report: &'a mut Report,
}

struct Table {
    declaration: Span,
    security_change: Option<Span>,
    created: bool,
    global: bool,
    enabled: bool,
    forced: bool,
    columns: BTreeMap<String, KnownColumn>,
    removed_columns: BTreeSet<String>,
    policies: BTreeSet<String>,
}

impl Table {
    fn at(span: Span) -> Self {
        Self {
            declaration: span,
            security_change: None,
            created: false,
            global: false,
            enabled: false,
            forced: false,
            columns: BTreeMap::new(),
            removed_columns: BTreeSet::new(),
            policies: BTreeSet::new(),
        }
    }
}

#[derive(Default)]
struct KnownColumn {
    data_type: Option<String>,
    not_null: Option<bool>,
}

impl From<&ColumnDef> for KnownColumn {
    fn from(column: &ColumnDef) -> Self {
        Self {
            data_type: Some(tenant_type_name(&column.data_type)),
            not_null: Some(not_null(column)),
        }
    }
}

fn primary_key_columns(constraint: &TableConstraint) -> impl Iterator<Item = String> {
    let columns = match constraint {
        TableConstraint::PrimaryKey(key) => key.columns.as_slice(),
        _ => &[],
    };
    columns.iter().filter_map(|entry| match &entry.column.expr {
        Expr::Identifier(name) => Some(identifier(name)),
        _ => None,
    })
}

impl Migration<'_> {
    fn check(&mut self, source: &str) {
        let lines = Lines::new(source);
        let statements = match split::statements(source) {
            Ok(statements) => statements,
            Err(error) => {
                self.add(
                    RuleId::SqlSyntax,
                    lines.span(error.start, source.len()),
                    format!("close the unterminated {}", error.message),
                );
                return;
            }
        };

        let mut leading = true;
        let mut local_settings = BTreeSet::new();
        for statement in statements {
            let span = lines.span(statement.range.start, statement.range.end);
            if statement.opaque_do {
                leading = false;
                continue;
            }
            let parsed = match parse(&statement) {
                Ok(parsed) => parsed,
                Err(error) => {
                    self.add(
                        RuleId::SqlSyntax,
                        span,
                        format!("could not parse PostgreSQL statement: {error}"),
                    );
                    leading = false;
                    continue;
                }
            };
            for item in parsed {
                if leading && statement.local_setting && matches!(item, Statement::Set(_)) {
                    if let Statement::Set(Set::SingleAssignment {
                        scope: Some(ContextModifier::Local),
                        variable,
                        ..
                    }) = &item
                        && let Some(parts) = name_parts(variable)
                    {
                        local_settings.insert(parts.join("."));
                    }
                } else {
                    leading = false;
                }
                self.statement(item, span, &statement);
            }
        }
        for setting in &self.settings.required_local_settings {
            if !local_settings.contains(&setting.to_ascii_lowercase()) {
                self.add(
                    RuleId::LocalSetting,
                    Span::start(),
                    format!(
                        "start this migration with SET LOCAL {setting} before other statements"
                    ),
                );
            }
        }
        self.final_tables();
    }

    fn statement(&mut self, ast: Statement, span: Span, statement: &split::Statement<'_>) {
        let global = self.settings.allow_global_table_directive && statement.global;
        match ast {
            Statement::CreateTable(table) => self.create(table, span, global),
            Statement::AlterTable(table) => self.alter(table, span, global),
            Statement::CreatePolicy(policy) => {
                if let Some(key) = name_parts(&policy.table_name) {
                    self.tables
                        .entry(key)
                        .or_insert_with(|| Table::at(span))
                        .policies
                        .insert(identifier(&policy.name));
                }
            }
            Statement::DropPolicy(policy) => {
                if let Some(key) = name_parts(&policy.table_name)
                    && let Some(table) = self.tables.get_mut(&key)
                {
                    table.policies.remove(&identifier(&policy.name));
                }
            }
            Statement::Drop {
                object_type: ObjectType::Table,
                names,
                ..
            } => {
                for key in names.iter().filter_map(name_parts) {
                    self.tables.remove(&key);
                }
            }
            Statement::Grant(grant) if self.settings.grants.enabled => {
                for message in self.grants.violations(&grant) {
                    self.add(RuleId::Grant, span, message);
                }
            }
            Statement::GrantRole(_) if self.settings.grants.enabled => {
                self.add(
                    RuleId::Grant,
                    span,
                    "keep role membership grants outside guarded migrations",
                );
            }
            Statement::AlterDefaultPrivileges(defaults)
                if self.settings.grants.enabled
                    && matches!(
                        defaults.operation,
                        AlterDefaultPrivilegesOperation::Grant { .. }
                    ) =>
            {
                self.add(
                    RuleId::Grant,
                    span,
                    "grant privileges on explicit schema-qualified objects",
                );
            }
            Statement::CreateIndex(index)
                if self.settings.safety.concurrent_indexes && !index.concurrently =>
            {
                self.add(
                    RuleId::IndexConcurrently,
                    span,
                    "use CREATE INDEX CONCURRENTLY",
                );
            }
            Statement::Drop {
                object_type: ObjectType::Index,
                ..
            } if self.settings.safety.concurrent_indexes && statement.concurrent_drop.is_none() => {
                self.add(
                    RuleId::IndexConcurrently,
                    span,
                    "use DROP INDEX CONCURRENTLY",
                );
            }
            Statement::Lock(_) | Statement::LockTables { .. }
                if self.settings.safety.lock_table =>
            {
                self.add(
                    RuleId::LockTable,
                    span,
                    "remove this explicit table lock or move it out of guarded migrations",
                );
            }
            _ => {}
        }
    }

    fn create(&mut self, table: CreateTable, span: Span, global: bool) {
        self.qualification(&table.name, span);
        for column in &table.columns {
            self.column_foreign_keys(column, &table.name, span);
        }
        for constraint in &table.constraints {
            if let TableConstraint::ForeignKey(foreign) = constraint {
                self.foreign_key(foreign, &table.name, span);
            }
        }
        if let Some(key) = name_parts(&table.name) {
            let mut state = Table::at(span);
            state.created = true;
            state.global = global;
            if self.tenant.is_some() {
                state.columns.extend(
                    table
                        .columns
                        .iter()
                        .map(|column| (identifier(&column.name), KnownColumn::from(column))),
                );
                for name in table.constraints.iter().flat_map(primary_key_columns) {
                    state.columns.entry(name).or_default().not_null = Some(true);
                }
            }
            self.tables.insert(key, state);
        }
    }

    fn alter(&mut self, table: AlterTable, span: Span, global: bool) {
        self.qualification(&table.name, span);
        let Some(mut key) = name_parts(&table.name) else {
            return;
        };
        let mut state = self.tables.remove(&key).unwrap_or_else(|| Table::at(span));
        state.global |= global;
        for operation in table.operations {
            match operation {
                AlterTableOperation::EnableRowLevelSecurity
                | AlterTableOperation::DisableRowLevelSecurity => {
                    state.enabled =
                        matches!(operation, AlterTableOperation::EnableRowLevelSecurity);
                    state.security_change = Some(span);
                }
                AlterTableOperation::ForceRowLevelSecurity
                | AlterTableOperation::NoForceRowLevelSecurity => {
                    state.forced = matches!(operation, AlterTableOperation::ForceRowLevelSecurity);
                    state.security_change = Some(span);
                }
                AlterTableOperation::AddConstraint {
                    constraint: TableConstraint::ForeignKey(foreign),
                    not_valid,
                } => {
                    self.foreign_key(&foreign, &table.name, span);
                    if self.settings.safety.foreign_key_not_valid && !not_valid {
                        self.add(
                            RuleId::ValidateForeignKey,
                            span,
                            "add the foreign key with NOT VALID, then validate it separately",
                        );
                    }
                }
                AlterTableOperation::AddConstraint { constraint, .. } if self.tenant.is_some() => {
                    for name in primary_key_columns(&constraint) {
                        state.columns.entry(name).or_default().not_null = Some(true);
                    }
                }
                AlterTableOperation::AddColumn { column_def, .. } => {
                    self.column_foreign_keys(&column_def, &table.name, span);
                    if self.settings.safety.not_null_without_default
                        && not_null(&column_def)
                        && !column_def
                            .options
                            .iter()
                            .any(|option| matches!(option.option, ColumnOption::Default(_)))
                    {
                        self.add(
                            RuleId::AddNotNull,
                            span,
                            format!(
                                "add {} with a default or backfill it before making it required",
                                column_def.name
                            ),
                        );
                    }
                    if self.settings.safety.foreign_key_not_valid
                        && column_def
                            .options
                            .iter()
                            .any(|option| matches!(option.option, ColumnOption::ForeignKey(_)))
                    {
                        self.add(RuleId::ValidateForeignKey, span, "add the column and its foreign key separately. Use NOT VALID on the foreign key.");
                    }
                    if self.tenant.is_some() {
                        let name = identifier(&column_def.name);
                        state.removed_columns.remove(&name);
                        state.columns.insert(name, KnownColumn::from(&column_def));
                    }
                }
                AlterTableOperation::AlterColumn { column_name, op } => {
                    if self.settings.safety.alter_column_type
                        && matches!(op, AlterColumnOperation::SetDataType { .. })
                    {
                        self.add(
                            RuleId::AlterColumnType,
                            span,
                            format!("change the type of {column_name} with a staged migration"),
                        );
                    }
                    if self.tenant.is_some() {
                        let column = state.columns.entry(identifier(&column_name)).or_default();
                        match op {
                            AlterColumnOperation::DropNotNull => column.not_null = Some(false),
                            AlterColumnOperation::SetNotNull => column.not_null = Some(true),
                            AlterColumnOperation::SetDataType { data_type, .. } => {
                                column.data_type = Some(tenant_type_name(&data_type))
                            }
                            _ => {}
                        }
                    }
                }
                AlterTableOperation::DropColumn { column_names, .. } if self.tenant.is_some() => {
                    for name in column_names.iter().map(identifier) {
                        state.columns.remove(&name);
                        state.removed_columns.insert(name);
                    }
                }
                AlterTableOperation::RenameColumn {
                    old_column_name,
                    new_column_name,
                } if self.tenant.is_some() => {
                    let old = identifier(&old_column_name);
                    let new = identifier(&new_column_name);
                    let column = state.columns.remove(&old).unwrap_or_default();
                    state.removed_columns.insert(old);
                    state.removed_columns.remove(&new);
                    state.columns.insert(new, column);
                }
                AlterTableOperation::RenameTable {
                    table_name: RenameTableNameKind::As(name) | RenameTableNameKind::To(name),
                } => {
                    if let (Some(previous), Some(next)) = (
                        key.last_mut(),
                        name_parts(&name).and_then(|mut parts| parts.pop()),
                    ) {
                        *previous = next;
                    }
                }
                _ => {}
            }
        }
        self.tables.insert(key, state);
    }

    fn qualification(&mut self, table: &ObjectName, span: Span) {
        if self.settings.qualified_tables && qualified_name(table).is_none() {
            self.add(
                RuleId::QualifiedTable,
                span,
                format!("use a schema-qualified table name for {table}"),
            );
        }
    }

    fn column_foreign_keys(&mut self, column: &ColumnDef, table: &ObjectName, span: Span) {
        for option in &column.options {
            if let ColumnOption::ForeignKey(foreign) = &option.option {
                self.foreign_key(foreign, table, span);
            }
        }
    }

    fn foreign_key(&mut self, foreign: &ForeignKeyConstraint, table: &ObjectName, span: Span) {
        if !self.settings.same_schema_foreign_keys {
            return;
        }
        let target = &foreign.foreign_table;
        let message = match (qualified_name(table), qualified_name(target)) {
            (_, None) => Some(format!("schema-qualify REFERENCES {target}")),
            (None, _) => Some(format!(
                "schema-qualify {table} so the foreign key schema can be verified"
            )),
            (Some((own, _)), Some((target_schema, _))) if own != target_schema => Some(format!(
                "foreign key from {table} to {target} crosses schemas"
            )),
            _ => None,
        };
        if let Some(message) = message {
            self.add(RuleId::ForeignKey, span, message);
        }
    }

    fn final_tables(&mut self) {
        for (name, table) in std::mem::take(&mut self.tables) {
            if table.global {
                continue;
            }
            let label = name
                .iter()
                .map(|part| format!("{part:?}"))
                .collect::<Vec<_>>()
                .join(".");
            let tenant_column = self
                .tenant
                .and_then(|tenant| table.columns.get(&tenant.config.name));
            let matching_tenant_column = self.tenant.is_some_and(|tenant| {
                tenant.config.validate_matching_column && tenant_column.is_some()
            });
            if self.settings.row_level_security
                && (table.created || table.security_change.is_some() || matching_tenant_column)
                && !(table.enabled && table.forced)
            {
                self.add(
                    RuleId::RowLevelSecurity,
                    table.security_change.unwrap_or(table.declaration),
                    format!(
                        "{label} must finish the migration with ENABLE and FORCE ROW LEVEL SECURITY"
                    ),
                );
            }
            if self.settings.require_policy && table.created && table.policies.is_empty() {
                self.add(
                    RuleId::RowPolicy,
                    table.declaration,
                    format!("create a row policy for {label} in this migration"),
                );
            }
            let tenant_schema = matches!(name.as_slice(), [schema, _] if self.settings.tenant_schemas.contains(schema));
            if let Some(tenant) = self.tenant
                && (tenant_schema || matching_tenant_column)
                && !tenant_column.map_or_else(
                    || !table.created && !table.removed_columns.contains(&tenant.config.name),
                    |column| tenant.accepts(column),
                )
            {
                let nullability = if tenant.config.not_null {
                    " NOT NULL"
                } else {
                    ""
                };
                self.add(
                    RuleId::TenantColumn,
                    table.declaration,
                    format!(
                        "{label} requires {} {}{nullability}",
                        tenant.config.name, tenant.config.data_type
                    ),
                );
            }
        }
    }

    fn add(&mut self, rule: RuleId, span: Span, message: impl Into<String>) {
        self.report.add(rule, self.path, span, message);
    }
}

fn not_null(column: &ColumnDef) -> bool {
    column.options.iter().any(|option| {
        matches!(
            option.option,
            ColumnOption::NotNull | ColumnOption::PrimaryKey(_)
        )
    })
}

fn identifier(ident: &Ident) -> String {
    if ident.quote_style.is_some() {
        ident.value.clone()
    } else {
        ident.value.to_ascii_lowercase()
    }
}

fn name_parts(name: &ObjectName) -> Option<TableName> {
    name.0
        .iter()
        .map(|part| part.as_ident().map(identifier))
        .collect()
}

fn qualified_name(name: &ObjectName) -> Option<(String, String)> {
    let [schema, table] = name.0.as_slice() else {
        return None;
    };
    Some((
        identifier(schema.as_ident()?),
        identifier(table.as_ident()?),
    ))
}
