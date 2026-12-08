use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::Path;

use regex::Regex;
use serde_json::{Map, Value};

use crate::config::OpenApiConfig;
use crate::diagnostics::Lines;
use crate::{Error, Report, RuleId, Span, read};

const METHODS: [&str; 9] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace", "query",
];

pub(crate) fn check(root: &Path, config: &OpenApiConfig, report: &mut Report) -> Result<(), Error> {
    let spec = read(&root.join(&config.spec))?;
    let catalogue = config
        .catalogue
        .as_ref()
        .map(|path| read(&root.join(path)))
        .transpose()?;
    let ids = catalogue.as_deref().map(|catalogue| {
        catalogue
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect::<BTreeSet<_>>()
    });
    let regex = config.pattern.as_deref().map(Regex::new).transpose()?;
    let document: Value = serde_json::from_str(&spec).map_err(|source| Error::JsonFile {
        path: config.spec.clone(),
        source,
    })?;
    let paths = document
        .get("paths")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            Error::Config(format!(
                "OpenAPI document {} needs a paths object",
                config.spec.display()
            ))
        })?;
    let locations = keys(&spec, 0);
    let path_locations = locations
        .get("paths")
        .map_or_else(BTreeMap::new, |entry| keys(&spec, entry.value));
    let trace = Trace {
        config,
        ids,
        regex,
        lines: Lines::new(&spec),
    };
    for (route, path) in paths
        .iter()
        .filter(|(route, _)| route.starts_with('/') && matches_prefix(config, route))
    {
        let location = path_locations.get(route);
        let span = trace.span(location);
        let Ok(path_items) = resolve(&document, path) else {
            trace.add(
                report,
                span,
                format!("{route} needs a path item object with resolvable local references"),
            );
            continue;
        };
        let operations = location.map_or_else(BTreeMap::new, |entry| keys(&spec, entry.value));
        for method in METHODS {
            if let Some(operation) = path_items.iter().find_map(|item| item.get(method)) {
                let operation_span = operations
                    .get(method)
                    .map_or(span, |entry| trace.span(Some(entry)));
                trace.operation(route, method, operation, operation_span, report);
            }
        }
        if let Some(additional) = path_items
            .iter()
            .find_map(|item| item.get("additionalOperations"))
        {
            if let Some(additional) = additional.as_object() {
                let extra = operations
                    .get("additionalOperations")
                    .map_or_else(BTreeMap::new, |entry| keys(&spec, entry.value));
                for (method, operation) in additional {
                    let operation_span = extra
                        .get(method)
                        .map_or(span, |entry| trace.span(Some(entry)));
                    trace.operation(route, method, operation, operation_span, report);
                }
            } else {
                trace.add(
                    report,
                    span,
                    format!("{route} additionalOperations must be an object"),
                );
            }
        }
    }
    Ok(())
}

fn matches_prefix(config: &OpenApiConfig, route: &str) -> bool {
    config.route_prefixes.is_empty()
        || config.route_prefixes.iter().any(|prefix| {
            route.strip_prefix(prefix).is_some_and(|rest| {
                prefix.ends_with('/') || rest.is_empty() || rest.starts_with('/')
            })
        })
}

fn resolve<'a>(
    document: &'a Value,
    mut item: &'a Value,
) -> Result<Vec<&'a Map<String, Value>>, ()> {
    let mut visited = BTreeSet::new();
    let mut layers = Vec::new();
    loop {
        let object = item.as_object().ok_or(())?;
        layers.push(object);
        let Some(reference) = object.get("$ref") else {
            return Ok(layers);
        };
        let pointer = reference
            .as_str()
            .and_then(|reference| reference.strip_prefix("#/"))
            .ok_or(())?;
        if !visited.insert(pointer) {
            return Err(());
        }
        item = document.pointer(&format!("/{pointer}")).ok_or(())?;
    }
}

struct Trace<'a> {
    config: &'a OpenApiConfig,
    ids: Option<BTreeSet<&'a str>>,
    regex: Option<Regex>,
    lines: Lines<'a>,
}

impl Trace<'_> {
    fn span(&self, entry: Option<&Key>) -> Span {
        entry.map_or_else(Span::start, |entry| {
            self.lines.span(entry.range.start, entry.range.end)
        })
    }

    fn add(&self, report: &mut Report, span: Span, message: String) {
        report.add(RuleId::OpenApiTrace, &self.config.spec, span, message);
    }

    fn operation(
        &self,
        route: &str,
        method: &str,
        operation: &Value,
        span: Span,
        report: &mut Report,
    ) {
        let label = format!("{} {route}", method.to_ascii_uppercase());
        let field = &self.config.extension;
        let values = match operation.get(field) {
            Some(Value::Array(values)) if !values.is_empty() => values.as_slice(),
            Some(value @ Value::String(_)) => std::slice::from_ref(value),
            _ => {
                self.add(
                    report,
                    span,
                    format!("{label} needs {field} with one or more string IDs"),
                );
                return;
            }
        };
        for value in values {
            let valid = value.as_str().is_some_and(|id| {
                !id.is_empty()
                    && self
                        .ids
                        .as_ref()
                        .is_none_or(|catalogue| catalogue.contains(id))
                    && self.regex.as_ref().is_none_or(|regex| regex.is_match(id))
            });
            if !valid {
                self.add(
                    report,
                    span,
                    format!("{label} has an invalid {field} ID {value}"),
                );
            }
        }
    }
}

struct Key {
    range: Range<usize>,
    value: usize,
}

// The JSON parser validates the document before this pass locates object keys.
fn keys(source: &str, mut offset: usize) -> BTreeMap<String, Key> {
    let mut keys = BTreeMap::new();
    let bytes = source.as_bytes();
    offset = space(bytes, offset);
    if bytes.get(offset) != Some(&b'{') {
        return keys;
    }
    offset = space(bytes, offset + 1);
    while bytes.get(offset) == Some(&b'"') {
        let start = offset;
        let end = string_end(bytes, start);
        let value = space(bytes, space(bytes, end) + 1);
        let Ok(key) = serde_json::from_str(&source[start..end]) else {
            break;
        };
        keys.insert(
            key,
            Key {
                range: start..end,
                value,
            },
        );
        offset = space(bytes, value_end(bytes, value));
        if bytes.get(offset) != Some(&b',') {
            break;
        }
        offset = space(bytes, offset + 1);
    }
    keys
}

fn space(bytes: &[u8], mut offset: usize) -> usize {
    while bytes.get(offset).is_some_and(u8::is_ascii_whitespace) {
        offset += 1;
    }
    offset
}

fn string_end(bytes: &[u8], start: usize) -> usize {
    let mut offset = start + 1;
    while let Some(byte) = bytes.get(offset) {
        match byte {
            b'\\' => offset += 2,
            b'"' => return offset + 1,
            _ => offset += 1,
        }
    }
    bytes.len()
}

fn value_end(bytes: &[u8], mut offset: usize) -> usize {
    let mut depth = 0;
    while let Some(byte) = bytes.get(offset) {
        match byte {
            b'"' => {
                offset = string_end(bytes, offset);
                continue;
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' | b',' if depth == 0 => break,
            b'}' | b']' => depth -= 1,
            _ => {}
        }
        offset += 1;
    }
    offset
}
