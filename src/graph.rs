use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::config::DependencyScope;

/// A package and its optional layer.
#[derive(Debug)]
pub struct Node {
    pub package: String,
    pub layer: Option<String>,
}

/// A workspace dependency and its Cargo dependency scope.
#[derive(Debug)]
pub struct Edge {
    pub from: usize,
    pub to: usize,
    pub scope: DependencyScope,
}

/// Deterministic workspace graph. The endpoints of edges index the nodes.
#[derive(Debug)]
pub struct Graph {
    pub(crate) nodes: Vec<Node>,
    pub(crate) edges: Vec<Edge>,
}

#[derive(Clone, Copy, Debug)]
pub enum GraphFormat {
    Mermaid,
    Dot,
}

impl Graph {
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }

    /// Render groups for the configured layers and edges for local dependencies.
    pub fn render(&self, format: GraphFormat) -> String {
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        for (index, node) in self.nodes.iter().enumerate() {
            groups
                .entry(node.layer.as_deref())
                .or_default()
                .push((index, node));
        }
        let mut output = match format {
            GraphFormat::Mermaid => String::from("flowchart LR\n"),
            GraphFormat::Dot => String::from("digraph workspace {\n  rankdir=LR;\n"),
        };
        for (group, (layer, members)) in groups.into_iter().enumerate() {
            if let Some(layer) = layer {
                match format {
                    GraphFormat::Mermaid => {
                        let _ =
                            writeln!(output, "  subgraph g{group}[\"{}\"]", mermaid_label(layer));
                    }
                    GraphFormat::Dot => {
                        let _ = writeln!(
                            output,
                            "  subgraph cluster_{group} {{ label=\"{}\";",
                            dot_label(layer)
                        );
                    }
                }
            }
            for (index, node) in members {
                match format {
                    GraphFormat::Mermaid => {
                        let _ =
                            writeln!(output, "    n{index}[\"{}\"]", mermaid_label(&node.package));
                    }
                    GraphFormat::Dot => {
                        let _ = writeln!(
                            output,
                            "    n{index} [label=\"{}\"];",
                            dot_label(&node.package)
                        );
                    }
                }
            }
            if layer.is_some() {
                output.push_str(match format {
                    GraphFormat::Mermaid => "  end\n",
                    GraphFormat::Dot => "  }\n",
                });
            }
        }
        for edge in &self.edges {
            let scope = match edge.scope {
                DependencyScope::Normal => "normal",
                DependencyScope::Dev => "dev",
                DependencyScope::Build => "build",
            };
            let (from, to) = (edge.from, edge.to);
            match format {
                GraphFormat::Mermaid => {
                    let _ = writeln!(output, "  n{from} -->|{scope}| n{to}");
                }
                GraphFormat::Dot => {
                    let _ = writeln!(output, "  n{from} -> n{to} [label=\"{scope}\"];");
                }
            }
        }
        if matches!(format, GraphFormat::Dot) {
            output.push_str("}\n");
        }
        output
    }
}

fn mermaid_label(text: &str) -> String {
    let mut label = String::new();
    for character in text.chars() {
        if character.is_alphanumeric() || matches!(character, ' ' | '-' | '_' | '.') {
            label.push(character);
        } else {
            let _ = write!(label, "#{};", u32::from(character));
        }
    }
    label
}

fn dot_label(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}
