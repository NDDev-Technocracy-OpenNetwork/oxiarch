#![forbid(unsafe_code)]

//! Read-only architecture checks for Cargo workspaces and PostgreSQL migrations.
//!
//! ~~~
//! use oxiarch::{Config, OutputFormat, analyze};
//!
//! # fn main() -> Result<(), oxiarch::Error> {
//! let config = Config::parse("")?;
//! let report = analyze(".", &config)?;
//! assert!(report.is_clean());
//! assert_eq!(report.render(OutputFormat::Json)?, "[]");
//! # Ok(()) }
//! ~~~

pub mod config;
mod diagnostics;
mod files;
mod graph;
#[cfg(feature = "openapi")]
mod openapi;
mod postgres;
mod rust;
mod workspace;

use std::path::{Path, PathBuf};

pub use config::Config;
pub use diagnostics::{Diagnostic, OutputFormat, Report, RuleId, Span};
pub use graph::{Edge, Graph, GraphFormat, Node};

/// An error that prevents analysis from completing.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot walk files: {0}")]
    Walk(#[from] walkdir::Error),
    #[error("invalid configuration: {0}")]
    Config(String),
    #[error("invalid TOML configuration: {0}")]
    Toml(#[from] toml_edit::de::Error),
    #[error("invalid manifest {path}: {message}")]
    Manifest { path: PathBuf, message: String },
    #[error("invalid regular expression: {0}")]
    Pattern(#[from] regex::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[cfg(feature = "openapi")]
    #[error("invalid JSON in {path}: {source}")]
    JsonFile {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// Run all enabled rules under the specified root.
pub fn analyze(root: impl AsRef<Path>, config: &Config) -> Result<Report, Error> {
    config.validate()?;
    let root = files::canonicalize(root.as_ref())?;
    let mut report = Report::default();
    if config.workspace.is_some()
        || !config.layers.is_empty()
        || !config.rooms.is_empty()
        || config.rust.is_some()
    {
        let workspace = workspace::load(&root, config, &mut report)?;
        rust::check(&root, config, &workspace, &mut report)?;
    }
    if let Some(postgres) = &config.postgres {
        postgres::check(&root, postgres, &config.rooms, &mut report)?;
    }
    if let Some(openapi) = &config.openapi {
        #[cfg(feature = "openapi")]
        openapi::check(&root, openapi, &mut report)?;
        #[cfg(not(feature = "openapi"))]
        {
            let _ = openapi;
            return Err(Error::Config(
                "[openapi] requires the openapi feature".into(),
            ));
        }
    }
    report.sort();
    Ok(report)
}

/// Discover workspace packages and resolved local dependency edges.
pub fn dependency_graph(root: impl AsRef<Path>, config: &Config) -> Result<Graph, Error> {
    config.validate()?;
    let root = files::canonicalize(root.as_ref())?;
    let mut report = Report::default();
    let workspace = workspace::load(&root, config, &mut report)?;
    if let Some(diagnostic) = report.diagnostics().iter().find(|diagnostic| {
        matches!(
            diagnostic.rule,
            RuleId::WorkspaceMember | RuleId::LayerMembership
        )
    }) {
        return Err(Error::Config(format!(
            "{}: {}",
            diagnostic.path.display(),
            diagnostic.message
        )));
    }
    Ok(workspace.graph())
}

pub(crate) fn read(path: &Path) -> Result<String, Error> {
    std::fs::read_to_string(path).map_err(|source| Error::Io {
        path: path.into(),
        source,
    })
}
