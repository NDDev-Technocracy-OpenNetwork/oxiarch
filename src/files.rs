use std::path::{Component, Path, PathBuf};

use regex::Regex;
use walkdir::{DirEntry, WalkDir};

use crate::Error;

pub(crate) fn canonicalize(path: &Path) -> Result<PathBuf, Error> {
    path.canonicalize().map_err(|source| Error::Io {
        path: path.into(),
        source,
    })
}

pub(crate) fn relative(root: &Path, path: &Path) -> PathBuf {
    path.strip_prefix(root).unwrap_or(path).into()
}

pub(crate) fn portable(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

pub(crate) fn walk(root: &Path) -> impl Iterator<Item = Result<DirEntry, walkdir::Error>> {
    WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0
                || !entry.file_type().is_dir()
                || !matches!(entry.file_name().to_str(), Some(".git" | "target"))
        })
}

pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir if normalized.file_name().is_some_and(|name| name != "..") => {
                normalized.pop();
            }
            other => normalized.push(other),
        }
    }
    normalized
}

pub(crate) fn globs(patterns: &[String]) -> Result<Vec<Regex>, Error> {
    patterns.iter().map(|pattern| glob(pattern)).collect()
}

pub(crate) fn matches(patterns: &[Regex], text: &str) -> bool {
    patterns.iter().any(|pattern| pattern.is_match(text))
}

fn glob(pattern: &str) -> Result<Regex, Error> {
    let pattern = pattern.trim_start_matches("./").trim_end_matches('/');
    let pattern = if pattern.is_empty() { "." } else { pattern };
    let mut chars = pattern.chars().peekable();
    let mut expression = String::from(r"\A");
    while let Some(character) = chars.next() {
        match character {
            '*' if chars.next_if_eq(&'*').is_some() => {
                if chars.next_if_eq(&'/').is_some() {
                    expression.push_str("(?:[^/]+/)*");
                } else {
                    expression.push_str(".*");
                }
            }
            '*' => expression.push_str("[^/]*"),
            '?' => expression.push_str("[^/]"),
            '[' => {
                let mut class = String::from("[");
                if chars.next_if_eq(&'!').is_some() {
                    class.push('^');
                }
                for character in chars.by_ref() {
                    if character == ']' {
                        class.push(']');
                        break;
                    }
                    if matches!(character, '\\' | '[' | '^' | '&' | '~') {
                        class.push('\\');
                    }
                    class.push(character);
                }
                if !class.ends_with(']') {
                    return Err(Error::Config(format!(
                        "unclosed character class in glob {pattern:?}"
                    )));
                }
                expression.push_str(&class);
            }
            plain => expression.push_str(&regex::escape(&plain.to_string())),
        }
    }
    expression.push_str(r"\z");
    Ok(Regex::new(&expression)?)
}
