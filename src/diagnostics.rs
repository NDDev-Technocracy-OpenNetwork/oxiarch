use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::json;

use crate::{Error, files};

macro_rules! rules {
    ($($name:ident => $code:literal, $title:literal;)+) => {
        /// Stable identifier of a lint rule.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
        pub enum RuleId {
            $(#[serde(rename = $code)] $name,)+
        }

        impl RuleId {
            /// The public diagnostic code.
            pub fn code(self) -> &'static str {
                match self { $(Self::$name => $code,)+ }
            }

            fn title(self) -> &'static str {
                match self { $(Self::$name => $title,)+ }
            }
        }
    };
}

rules! {
    WorkspaceMember => "OXA001", "Workspace member";
    LayerMembership => "OXA002", "Layer membership";
    LayerDependency => "OXA003", "Layer dependency";
    ForbiddenDependency => "OXA004", "Forbidden dependency";
    RequiredDirectory => "OXA005", "Required directory";
    CompanionApi => "OXA006", "Companion API";
    DependencyCycle => "OXA007", "Dependency cycle";
    RoomSchema => "OXA101", "Room schema constant";
    RoomRoleMap => "OXA102", "Room role map";
    RoomSymbol => "OXA103", "Room symbol isolation";
    RustImport => "OXA104", "Room symbol import";
    ForbiddenRustPath => "OXA105", "Forbidden Rust path";
    MigrationName => "OXA201", "Migration file name";
    SqlSyntax => "OXA202", "SQL syntax";
    LocalSetting => "OXA203", "Leading transaction-local setting";
    QualifiedTable => "OXA204", "Qualified table name";
    RowLevelSecurity => "OXA205", "Final row-level security state";
    TenantColumn => "OXA206", "Tenant column";
    RowPolicy => "OXA207", "Row policy";
    Grant => "OXA208", "Schema owner grant";
    ForeignKey => "OXA209", "Foreign key schema";
    IndexConcurrently => "OXA210", "Concurrent index operation";
    AddNotNull => "OXA211", "Adding a required column";
    ValidateForeignKey => "OXA212", "Deferred foreign key validation";
    AlterColumnType => "OXA213", "Column type change";
    LockTable => "OXA214", "Explicit table lock";
    OpenApiTrace => "OXA401", "OpenAPI operation traceability";
}

/// One-based Unicode scalar columns and lines, with a zero-based half-open byte range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Span {
    pub line: usize,
    pub column: usize,
    pub end_line: usize,
    pub end_column: usize,
    pub start_byte: usize,
    pub end_byte: usize,
}

impl Span {
    pub(crate) fn start() -> Self {
        Self {
            line: 1,
            column: 1,
            end_line: 1,
            end_column: 1,
            start_byte: 0,
            end_byte: 0,
        }
    }
}

pub(crate) struct Lines<'a> {
    source: &'a str,
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    pub(crate) fn new(source: &'a str) -> Self {
        let starts = std::iter::once(0)
            .chain(
                source
                    .bytes()
                    .enumerate()
                    .filter_map(|(index, byte)| (byte == b'\n').then_some(index + 1)),
            )
            .collect();
        Self { source, starts }
    }

    pub(crate) fn span(&self, start: usize, end: usize) -> Span {
        let (line, column) = self.position(start);
        let (end_line, end_column) = self.position(end);
        Span {
            line,
            column,
            end_line,
            end_column,
            start_byte: start,
            end_byte: end,
        }
    }

    fn position(&self, offset: usize) -> (usize, usize) {
        let index = self.starts.partition_point(|start| *start <= offset) - 1;
        (
            index + 1,
            self.source[self.starts[index]..offset].chars().count() + 1,
        )
    }
}

/// One rule violation.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub rule: RuleId,
    pub path: PathBuf,
    pub span: Span,
    pub message: String,
}

/// The order of diagnostics is deterministic by path, position, rule and message.
#[derive(Debug, Default)]
pub struct Report {
    diagnostics: Vec<Diagnostic>,
}

/// Diagnostic output supported by the library and CLI.
#[derive(Clone, Copy, Debug)]
pub enum OutputFormat {
    Human,
    Json,
    Sarif,
    Github,
}

impl Report {
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    pub fn is_clean(&self) -> bool {
        self.diagnostics.is_empty()
    }

    /// Render diagnostics without reading or changing any files.
    pub fn render(&self, format: OutputFormat) -> Result<String, Error> {
        match format {
            OutputFormat::Human => Ok(self.human()),
            OutputFormat::Json => Ok(serde_json::to_string_pretty(&self.diagnostics)?),
            OutputFormat::Sarif => self.sarif(),
            OutputFormat::Github => Ok(self.github()),
        }
    }

    pub(crate) fn add(
        &mut self,
        rule: RuleId,
        path: &Path,
        span: Span,
        message: impl Into<String>,
    ) {
        self.diagnostics.push(Diagnostic {
            rule,
            path: files::portable(path).into(),
            span,
            message: message.into(),
        });
    }

    pub(crate) fn sort(&mut self) {
        self.diagnostics.sort_by(|a, b| {
            (
                &a.path,
                a.span.start_byte,
                a.span.end_byte,
                a.rule,
                &a.message,
            )
                .cmp(&(
                    &b.path,
                    b.span.start_byte,
                    b.span.end_byte,
                    b.rule,
                    &b.message,
                ))
        });
        self.diagnostics.dedup();
    }

    fn human(&self) -> String {
        if self.is_clean() {
            return "No violations.\n".into();
        }
        let mut output = String::new();
        for item in &self.diagnostics {
            let _ = writeln!(
                output,
                "{}:{}:{} [{}] {}",
                item.path.display(),
                item.span.line,
                item.span.column,
                item.rule.code(),
                item.message
            );
        }
        output
    }

    fn github(&self) -> String {
        let mut output = String::new();
        for item in &self.diagnostics {
            let path = workflow_escape(&item.path.to_string_lossy())
                .replace(':', "%3A")
                .replace(',', "%2C");
            let span = item.span;
            let _ = writeln!(
                output,
                "::error file={path},line={},col={},endLine={},endColumn={},title={}::{}",
                span.line,
                span.column,
                span.end_line,
                span.end_column,
                item.rule.code(),
                workflow_escape(&item.message)
            );
        }
        output
    }

    fn sarif(&self) -> Result<String, Error> {
        let mut identifiers = self
            .diagnostics
            .iter()
            .map(|item| item.rule)
            .collect::<Vec<_>>();
        identifiers.sort_unstable();
        identifiers.dedup();
        let rules = identifiers
            .iter()
            .map(|rule| json!({ "id": rule.code(), "shortDescription": { "text": rule.title() } }))
            .collect::<Vec<_>>();
        let results = self.diagnostics.iter().map(|item| {
            let span = item.span;
            json!({
                "ruleId": item.rule.code(),
                "ruleIndex": identifiers.binary_search(&item.rule).expect("registered diagnostic rule"),
                "level": "error",
                "message": { "text": item.message },
                "locations": [{ "physicalLocation": {
                    "artifactLocation": { "uri": path_uri(&item.path) },
                    "region": {
                        "startLine": span.line, "startColumn": span.column,
                        "endLine": span.end_line, "endColumn": span.end_column
                    }
                }}]
            })
        }).collect::<Vec<_>>();
        Ok(serde_json::to_string_pretty(&json!({
            "$schema": "https://docs.oasis-open.org/sarif/sarif/v2.1.0/os/schemas/sarif-schema-2.1.0.json",
            "version": "2.1.0",
            "runs": [{
                "tool": { "driver": { "name": "oxiarch", "version": env!("CARGO_PKG_VERSION"), "rules": rules } },
                "columnKind": "unicodeCodePoints",
                "results": results
            }]
        }))?)
    }
}

fn workflow_escape(value: &str) -> String {
    value
        .replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

fn path_uri(path: &Path) -> String {
    let mut uri = String::new();
    for byte in path.to_string_lossy().bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'_' | b'~' | b'-') {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}
