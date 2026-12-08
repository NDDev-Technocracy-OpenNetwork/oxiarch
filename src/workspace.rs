use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use regex::Regex;
use toml_edit::{Document, Item, TableLike};

use crate::config::{Config, DependencyScope, LayerConfig, WorkspaceConfig};
use crate::diagnostics::Lines;
use crate::graph::{Edge, Graph, Node};
use crate::{Error, Report, RuleId, Span, files, read};

#[derive(Debug)]
pub(crate) struct Package {
    pub(crate) directory: PathBuf,
    pub(crate) library: Option<PathBuf>,
    manifest: PathBuf,
    span: Span,
    layer: Option<usize>,
    dependencies: Vec<Dependency>,
}

#[derive(Debug)]
struct Dependency {
    alias: String,
    name: String,
    directory: Option<PathBuf>,
    scope: DependencyScope,
    span: Span,
}

pub(crate) struct Workspace<'a> {
    pub(crate) packages: BTreeMap<String, Package>,
    config: &'a Config,
}

pub(crate) fn load<'a>(
    root: &Path,
    config: &'a Config,
    report: &mut Report,
) -> Result<Workspace<'a>, Error> {
    let defaults = WorkspaceConfig::default();
    let settings = config.workspace.as_ref().unwrap_or(&defaults);
    let root_manifest = root.join(&settings.manifest);
    let base = root_manifest.parent().expect("manifest has a parent");
    let root_doc = document(&root_manifest, root)?;
    let section = root_doc.get("workspace");
    let inherited = section.and_then(|table| table.get("dependencies"));
    let members = manifest_strings(section, "members", root, &root_manifest)?;
    let excludes = manifest_strings(section, "exclude", root, &root_manifest)?;
    let exclusions = files::globs(&excludes)?;
    let root_relative = files::relative(root, &root_manifest);

    let mut manifests = BTreeSet::new();
    if root_doc.contains_key("package") {
        manifests.insert((root_manifest.clone(), true));
    }
    if !members.is_empty() {
        discover(
            base,
            &members,
            &exclusions,
            &root_relative,
            report,
            &mut manifests,
        )?;
    }
    let mut queue: VecDeque<_> = manifests.into_iter().collect();
    let mut seen = BTreeSet::new();
    let mut packages = BTreeMap::new();
    let layers = config
        .layers
        .iter()
        .map(Layer::compile)
        .collect::<Result<Vec<_>, _>>()?;

    while let Some((path, explicit)) = queue.pop_front() {
        let canonical = files::canonicalize(&path)?;
        if !canonical.starts_with(base) {
            return Err(invalid(
                root,
                &path,
                "workspace member resolves outside the workspace",
            ));
        }
        if !seen.insert(canonical) {
            continue;
        }
        let workspace_root = path == root_manifest;
        let member_doc;
        let doc = if workspace_root {
            &root_doc
        } else {
            member_doc = document(&path, root)?;
            &member_doc
        };
        if !explicit
            && (doc.contains_key("workspace")
                || doc
                    .get("package")
                    .and_then(|table| table.get("workspace"))
                    .is_some_and(|owner| {
                        owner.as_str().is_none_or(|owner| {
                            files::normalize(&path.parent().unwrap_or(base).join(owner)) != base
                        })
                    }))
        {
            continue;
        }
        let name = doc
            .get("package")
            .and_then(|table| table.get("name"))
            .and_then(Item::as_str)
            .ok_or_else(|| invalid(root, &path, "workspace member needs a package name"))?;
        let directory = path.parent().expect("member manifest has a parent");
        let lines = Lines::new(doc.raw());
        let span = doc
            .get("package")
            .and_then(|table| table.get("name"))
            .and_then(Item::span)
            .map_or_else(Span::start, |range| lines.span(range.start, range.end));
        let relative = files::relative(root, &path);
        let relative_dir = relative_directory(base, directory);
        let layer = classify(name, &relative_dir, &layers, &relative, span, report);
        let dependencies = dependencies(doc, inherited, directory, base, &relative)?;
        let library = doc
            .get("lib")
            .and_then(|lib| lib.get("path"))
            .and_then(Item::as_str)
            .map(PathBuf::from);
        if section.is_some() {
            for target in dependencies
                .iter()
                .filter_map(|dependency| dependency.directory.as_ref())
            {
                if target.starts_with(base) && !excluded(base, target, &exclusions) {
                    queue.push_back((target.join("Cargo.toml"), false));
                }
            }
        }
        if packages
            .insert(
                name.to_owned(),
                Package {
                    directory: directory.into(),
                    library,
                    manifest: relative,
                    span,
                    layer,
                    dependencies,
                },
            )
            .is_some()
        {
            return Err(invalid(
                root,
                &path,
                format!("duplicate workspace package {name:?}"),
            ));
        }
    }

    let workspace = Workspace { packages, config };
    workspace.check_layers(&layers, report);
    if settings.detect_cycles {
        workspace.check_cycles(report);
    }
    Ok(workspace)
}

fn document(path: &Path, root: &Path) -> Result<Document<String>, Error> {
    Document::parse(read(path)?).map_err(|error| invalid(root, path, error.to_string()))
}

fn invalid(root: &Path, path: &Path, message: impl Into<String>) -> Error {
    Error::Manifest {
        path: files::relative(root, path),
        message: message.into(),
    }
}

fn manifest_strings(
    section: Option<&Item>,
    key: &str,
    root: &Path,
    manifest: &Path,
) -> Result<Vec<String>, Error> {
    let Some(value) = section.and_then(|section| section.get(key)) else {
        return Ok(Vec::new());
    };
    value
        .as_array()
        .ok_or_else(|| invalid(root, manifest, format!("workspace.{key} must be an array")))?
        .iter()
        .map(|item| {
            item.as_str().map(str::to_owned).ok_or_else(|| {
                invalid(
                    root,
                    manifest,
                    format!("workspace.{key} must contain strings"),
                )
            })
        })
        .collect()
}

fn relative_directory(base: &Path, path: &Path) -> String {
    let relative = files::relative(base, path);
    if relative.as_os_str().is_empty() {
        ".".into()
    } else {
        files::portable(&relative)
    }
}

fn excluded(base: &Path, path: &Path, exclusions: &[Regex]) -> bool {
    path.ancestors()
        .take_while(|parent| *parent != base)
        .any(|parent| files::matches(exclusions, &relative_directory(base, parent)))
}

fn discover(
    base: &Path,
    members: &[String],
    exclusions: &[Regex],
    root_manifest: &Path,
    report: &mut Report,
    manifests: &mut BTreeSet<(PathBuf, bool)>,
) -> Result<(), Error> {
    let patterns = files::globs(members)?;
    let mut matched = vec![false; members.len()];
    for (index, member) in members.iter().enumerate() {
        if member.contains(['*', '?', '[']) {
            continue;
        }
        let directory = files::normalize(&base.join(member));
        if !directory.starts_with(base) {
            return Err(Error::Manifest {
                path: root_manifest.into(),
                message: format!("workspace member {member:?} is outside the workspace"),
            });
        }
        let manifest = directory.join("Cargo.toml");
        matched[index] = excluded(base, &directory, exclusions)
            || manifest.try_exists().map_err(|source| Error::Io {
                path: manifest.clone(),
                source,
            })?;
        if matched[index] && !excluded(base, &directory, exclusions) {
            manifests.insert((manifest, true));
        }
    }
    if members
        .iter()
        .any(|member| member.contains(['*', '?', '[']))
    {
        for entry in files::walk(base) {
            let entry = entry?;
            if !entry.file_type().is_file() || entry.file_name() != "Cargo.toml" {
                continue;
            }
            let directory = entry.path().parent().expect("manifest has a parent");
            let relative = relative_directory(base, directory);
            for (index, pattern) in patterns.iter().enumerate() {
                if pattern.is_match(&relative) {
                    matched[index] = true;
                    if !excluded(base, directory, exclusions) {
                        manifests.insert((entry.path().into(), true));
                    }
                }
            }
        }
    }
    for (member, matched) in members.iter().zip(matched) {
        if !matched {
            report.add(
                RuleId::WorkspaceMember,
                root_manifest,
                Span::start(),
                format!("workspace member {member:?} has no Cargo.toml"),
            );
        }
    }
    Ok(())
}

fn dependencies(
    doc: &Document<String>,
    inherited: Option<&Item>,
    directory: &Path,
    base: &Path,
    relative: &Path,
) -> Result<Vec<Dependency>, Error> {
    let mut result = Vec::new();
    let lines = Lines::new(doc.raw());
    let targets = doc
        .get("target")
        .and_then(Item::as_table_like)
        .into_iter()
        .flat_map(TableLike::iter);
    for table in std::iter::once(doc.as_item()).chain(targets.map(|(_, table)| table)) {
        for (key, scope) in [
            ("dependencies", DependencyScope::Normal),
            ("dev-dependencies", DependencyScope::Dev),
            ("build-dependencies", DependencyScope::Build),
        ] {
            let legacy = key.replace('-', "_");
            let Some(deps) = table.get(key).or_else(|| table.get(&legacy)) else {
                continue;
            };
            let deps = deps
                .as_table_like()
                .ok_or_else(|| manifest_error(relative, format!("{key} must be a table")))?;
            for (alias, item) in deps.iter() {
                let span = item
                    .span()
                    .map_or_else(Span::start, |range| lines.span(range.start, range.end));
                let (spec, origin) = if item.get("workspace").and_then(Item::as_bool) == Some(true)
                {
                    let resolved = inherited
                        .and_then(|inherited| inherited.get(alias))
                        .ok_or_else(|| {
                            manifest_error(
                                relative,
                                format!(
                                    "dependency {alias:?} is missing from workspace.dependencies"
                                ),
                            )
                        })?;
                    (resolved, base)
                } else {
                    (item, directory)
                };
                let name = spec.get("package").and_then(Item::as_str).unwrap_or(alias);
                let directory = spec
                    .get("path")
                    .and_then(Item::as_str)
                    .map(|path| files::normalize(&origin.join(path)));
                result.push(Dependency {
                    alias: alias.into(),
                    name: name.into(),
                    directory,
                    scope,
                    span,
                });
            }
        }
    }
    Ok(result)
}

fn manifest_error(path: &Path, message: String) -> Error {
    Error::Manifest {
        path: path.into(),
        message,
    }
}

struct Layer<'a> {
    config: &'a LayerConfig,
    matches: Vec<Regex>,
    exclude: Vec<Regex>,
    forbidden: Vec<Regex>,
}

impl<'a> Layer<'a> {
    fn compile(config: &'a LayerConfig) -> Result<Self, Error> {
        Ok(Self {
            config,
            matches: files::globs(&config.matches)?,
            exclude: files::globs(&config.exclude)?,
            forbidden: files::globs(&config.forbid_dependencies)?,
        })
    }
}

fn classify(
    name: &str,
    directory: &str,
    layers: &[Layer<'_>],
    manifest: &Path,
    span: Span,
    report: &mut Report,
) -> Option<usize> {
    if layers.is_empty() {
        return None;
    }
    let matching: Vec<_> = layers
        .iter()
        .enumerate()
        .filter(|(_, layer)| {
            files::matches(&layer.matches, directory) && !files::matches(&layer.exclude, directory)
        })
        .collect();
    match matching.as_slice() {
        [(index, _)] => Some(*index),
        [] => {
            report.add(
                RuleId::LayerMembership,
                manifest,
                span,
                format!("package {name:?} must match a configured layer"),
            );
            None
        }
        _ => {
            let names = matching
                .iter()
                .map(|(_, layer)| layer.config.name.as_str())
                .collect::<Vec<_>>();
            report.add(
                RuleId::LayerMembership,
                manifest,
                span,
                format!(
                    "package {name:?} matches multiple layers: {}",
                    names.join(", ")
                ),
            );
            None
        }
    }
}

impl Workspace<'_> {
    fn local(&self, dependency: &Dependency) -> Option<&Package> {
        let target = self.packages.get(&dependency.name)?;
        (dependency.directory.as_ref()? == &target.directory).then_some(target)
    }

    fn check_layers(&self, layers: &[Layer<'_>], report: &mut Report) {
        for (name, package) in &self.packages {
            let Some(layer) = package.layer.map(|index| &layers[index]) else {
                continue;
            };
            for directory in &layer.config.required_directories {
                if !package.directory.join(directory).is_dir() {
                    report.add(
                        RuleId::RequiredDirectory,
                        &package.manifest,
                        package.span,
                        format!("package {name:?} needs directory {}", directory.display()),
                    );
                }
            }
            if let Some(suffix) = &layer.config.require_companion_api {
                let companion = format!("{name}{suffix}");
                if !self.packages.contains_key(&companion) {
                    report.add(
                        RuleId::CompanionApi,
                        &package.manifest,
                        package.span,
                        format!("package {name:?} needs companion {companion:?}"),
                    );
                }
            }
            for dep in &package.dependencies {
                if layer.config.forbid_scopes.contains(&dep.scope)
                    && (files::matches(&layer.forbidden, &dep.name)
                        || files::matches(&layer.forbidden, &dep.alias))
                {
                    report.add(
                        RuleId::ForbiddenDependency,
                        &package.manifest,
                        dep.span,
                        format!(
                            "package {name:?} declares forbidden {:?} dependency {:?} as {:?}",
                            dep.scope, dep.name, dep.alias
                        ),
                    );
                }
                if let Some(target) = self
                    .local(dep)
                    .and_then(|package| package.layer)
                    .map(|index| &layers[index].config.name)
                    && !layer.config.may_depend_on.contains(target)
                {
                    report.add(
                        RuleId::LayerDependency,
                        &package.manifest,
                        dep.span,
                        format!(
                            "layer {:?} cannot depend on {target:?} through package {:?}",
                            layer.config.name, dep.name
                        ),
                    );
                }
            }
        }
    }

    pub(crate) fn graph(&self) -> Graph {
        let indices: BTreeMap<_, _> = self
            .packages
            .keys()
            .enumerate()
            .map(|(index, name)| (name.as_str(), index))
            .collect();
        let nodes = self
            .packages
            .iter()
            .map(|(name, package)| Node {
                package: name.clone(),
                layer: package
                    .layer
                    .map(|index| self.config.layers[index].name.clone()),
            })
            .collect();
        let mut edges = BTreeSet::new();
        for (name, package) in &self.packages {
            for dependency in &package.dependencies {
                if self.local(dependency).is_some() {
                    edges.insert((
                        indices[name.as_str()],
                        indices[dependency.name.as_str()],
                        dependency.scope,
                    ));
                }
            }
        }
        Graph {
            nodes,
            edges: edges
                .into_iter()
                .map(|(from, to, scope)| Edge { from, to, scope })
                .collect(),
        }
    }

    fn check_cycles(&self, report: &mut Report) {
        let graph = self.graph();
        let mut neighbors = vec![Vec::new(); graph.nodes.len()];
        for edge in &graph.edges {
            if neighbors[edge.from].last() != Some(&edge.to) {
                neighbors[edge.from].push(edge.to);
            }
        }
        let mut visited = vec![false; graph.nodes.len()];
        let mut active = vec![None; graph.nodes.len()];
        for start in 0..graph.nodes.len() {
            if visited[start] {
                continue;
            }
            let mut stack = vec![(start, neighbors[start].iter())];
            visited[start] = true;
            active[start] = Some(0);
            while let Some((node, targets)) = stack.last_mut() {
                let from = *node;
                let Some(&to) = targets.next() else {
                    active[from] = None;
                    stack.pop();
                    continue;
                };
                if let Some(first) = active[to] {
                    let cycle = stack[first..]
                        .iter()
                        .map(|(node, _)| graph.nodes[*node].package.as_str())
                        .chain(std::iter::once(graph.nodes[to].package.as_str()))
                        .collect::<Vec<_>>();
                    let package = &self.packages[&graph.nodes[from].package];
                    let span = package
                        .dependencies
                        .iter()
                        .find(|dep| {
                            dep.name == graph.nodes[to].package && self.local(dep).is_some()
                        })
                        .map_or(package.span, |dep| dep.span);
                    report.add(
                        RuleId::DependencyCycle,
                        &package.manifest,
                        span,
                        format!("workspace dependency cycle: {}", cycle.join(" -> ")),
                    );
                } else if !visited[to] {
                    active[to] = Some(stack.len());
                    visited[to] = true;
                    stack.push((to, neighbors[to].iter()));
                }
            }
        }
    }
}
