use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand, ValueEnum};
use oxiarch::{Config, GraphFormat, OutputFormat, analyze, dependency_graph};

#[derive(Parser)]
#[command(
    name = "oxiarch",
    version,
    about = "Check Cargo workspace architecture and PostgreSQL migrations"
)]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the configured rules.
    Check {
        #[command(flatten)]
        project: Project,
        #[arg(long, value_enum, default_value = "human")]
        format: CheckFormat,
    },
    /// Print the configuration JSON Schema.
    Schema,
    /// Print the local Cargo dependency graph.
    Graph {
        #[command(flatten)]
        project: Project,
        #[arg(long, value_enum, default_value = "mermaid")]
        format: GraphOutput,
    },
}

#[derive(Args)]
struct Project {
    /// Workspace to analyze.
    #[arg(long, default_value = ".")]
    root: PathBuf,
    /// Configuration path. Relative paths start at the workspace root.
    #[arg(long)]
    config: Option<PathBuf>,
}

impl Project {
    fn config(&self) -> Result<Config, oxiarch::Error> {
        self.config.as_ref().map_or_else(
            || Config::load(self.root.join("oxiarch.toml")),
            |path| Config::load(self.root.join(path)),
        )
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum CheckFormat {
    Human,
    Json,
    Sarif,
    Github,
}

impl From<CheckFormat> for OutputFormat {
    fn from(format: CheckFormat) -> Self {
        match format {
            CheckFormat::Human => Self::Human,
            CheckFormat::Json => Self::Json,
            CheckFormat::Sarif => Self::Sarif,
            CheckFormat::Github => Self::Github,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum GraphOutput {
    Mermaid,
    Dot,
}

impl From<GraphOutput> for GraphFormat {
    fn from(format: GraphOutput) -> Self {
        match format {
            GraphOutput::Mermaid => Self::Mermaid,
            GraphOutput::Dot => Self::Dot,
        }
    }
}

pub(crate) fn main(cargo_plugin: bool) -> ExitCode {
    let mut args: Vec<_> = std::env::args_os().collect();
    if cargo_plugin && args.get(1).is_some_and(|arg| arg == "oxiarch") {
        args.remove(1);
    }
    let command = Arguments::parse_from(args).command;
    match run(command) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("oxiarch: {error:#}");
            ExitCode::from(2)
        }
    }
}

fn run(command: Command) -> anyhow::Result<ExitCode> {
    let (mut output, code) = match command {
        Command::Check { project, format } => {
            let report = analyze(&project.root, &project.config()?)?;
            let code = if report.is_clean() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            };
            (report.render(format.into())?, code)
        }
        Command::Schema => (
            serde_json::to_string_pretty(&Config::schema())?,
            ExitCode::SUCCESS,
        ),
        Command::Graph { project, format } => {
            let graph = dependency_graph(&project.root, &project.config()?)?;
            (graph.render(format.into()), ExitCode::SUCCESS)
        }
    };
    if !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    io::stdout().lock().write_all(output.as_bytes())?;
    Ok(code)
}
