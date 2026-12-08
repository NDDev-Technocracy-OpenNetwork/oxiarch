mod lexer;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use regex::Regex;

use crate::config::{Config, RoomConfig, RustConfig};
use crate::diagnostics::Lines;
use crate::workspace::{Package, Workspace};
use crate::{Error, Report, RuleId, Span, files, read};

use lexer::{Token, closing, is, lex};

pub(crate) fn check(
    root: &Path,
    config: &Config,
    workspace: &Workspace<'_>,
    report: &mut Report,
) -> Result<(), Error> {
    if config.rust.is_none() && config.rooms.is_empty() {
        return Ok(());
    }
    let defaults = RustConfig::default();
    let settings = config.rust.as_ref().unwrap_or(&defaults);
    let schema_pattern = settings
        .db_schema_pattern
        .as_deref()
        .map(Regex::new)
        .transpose()?;
    let rooms = config
        .rooms
        .iter()
        .map(|room| (room.crate_name.as_str(), room))
        .collect::<BTreeMap<_, _>>();
    let directories = workspace
        .packages
        .values()
        .map(|package| package.directory.as_path())
        .collect::<BTreeSet<_>>();

    if let Some(layer) = settings
        .room_layer
        .as_ref()
        .and_then(|name| config.layers.iter().position(|layer| &layer.name == name))
    {
        for (name, package) in &workspace.packages {
            if package.layer == Some(layer) && !rooms.contains_key(name.as_str()) {
                report.add(
                    RuleId::RoomSchema,
                    &package.manifest,
                    package.span,
                    format!("room package {name:?} has no [[rooms]] binding"),
                );
            }
        }
    }

    for room in &config.rooms {
        let companion = format!("{}{}", room.crate_name, settings.companion_api_suffix);
        if !workspace.packages.contains_key(&room.crate_name) {
            report.add(
                RuleId::RoomSchema,
                Path::new("Cargo.toml"),
                Span::start(),
                format!("room package {:?} is missing", room.crate_name),
            );
        }
        if let Some(api) = workspace.packages.get(&companion) {
            check_schema(root, api, room, settings, schema_pattern.as_ref(), report)?;
        } else {
            report.add(
                RuleId::RoomSchema,
                Path::new("Cargo.toml"),
                Span::start(),
                format!("room {:?} needs API package {companion:?}", room.crate_name),
            );
        }
    }
    if let Some(role_map) = &settings.role_map {
        check_roles(
            root,
            role_map,
            &config.rooms,
            &settings.room_symbol_type,
            report,
        )?;
    }

    let forbidden = settings
        .forbidden_paths
        .iter()
        .map(|path| (path, path.split("::").collect::<Vec<_>>()))
        .collect::<Vec<_>>();
    for (name, package) in &workspace.packages {
        let room = rooms.get(name.as_str()).copied();
        if room.is_none() && forbidden.is_empty() {
            continue;
        }
        for entry in files::walk(&package.directory) {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "rs")
                || !entry.file_type().is_file()
            {
                continue;
            }
            let relative = files::relative(&package.directory, path);
            if (!settings.scan_tests && relative.starts_with("tests"))
                || path
                    .ancestors()
                    .skip(1)
                    .take_while(|ancestor| *ancestor != package.directory.as_path())
                    .any(|ancestor| directories.contains(ancestor))
            {
                continue;
            }
            let source = read(path)?;
            let tokens = lex(&source);
            let scanner = Scanner {
                source: Lines::new(&source),
                path: &files::relative(root, path),
                forbidden: &forbidden,
                room,
                settings,
            };
            scanner.check(&tokens, report);
        }
    }
    Ok(())
}

fn check_schema(
    root: &Path,
    api: &Package,
    room: &RoomConfig,
    settings: &RustConfig,
    pattern: Option<&Regex>,
    report: &mut Report,
) -> Result<(), Error> {
    let path = api.library.as_deref().unwrap_or(Path::new("src/lib.rs"));
    let full = api.directory.join(path);
    let relative = files::relative(root, &full);
    let source = match read(&full) {
        Err(Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            String::new()
        }
        other => other?,
    };
    let tokens = lex(&source);
    let lines = Lines::new(&source);
    let declarations = schema_declarations(&source, &tokens, &settings.db_schema_constant);
    let valid = matches!(declarations.as_slice(), [(_, Some(value))]
        if *value == room.schema && pattern.is_none_or(|pattern| pattern.is_match(value)));
    if !valid {
        let span = declarations.first().map_or_else(Span::start, |(index, _)| {
            lines.span(tokens[*index].start, tokens[index + 2].end)
        });
        report.add(
            RuleId::RoomSchema,
            &relative,
            span,
            format!(
                "API for {:?} must declare exactly one crate-root public {} string constant with value {:?} outside test-only code",
                room.crate_name, settings.db_schema_constant, room.schema
            ),
        );
    }
    Ok(())
}

fn schema_declarations<'a>(
    source: &str,
    tokens: &'a [Token<'_>],
    name: &str,
) -> Vec<(usize, Option<&'a str>)> {
    let mut declarations = Vec::new();
    let mut index = 0;
    while let Some(token) = tokens.get(index) {
        if let Some((end, inner)) = attribute(tokens, index) {
            let args = &tokens[index + 2 + usize::from(inner)..end];
            index = if test_attribute(args) {
                skip_item(tokens, end + 1, inner)
            } else {
                end + 1
            };
            continue;
        }
        if let Some((open, close)) = [("{", "}"), ("(", ")"), ("[", "]")]
            .into_iter()
            .find(|(open, _)| token.is(open))
        {
            index = closing(tokens, index, open, close).map_or(tokens.len(), |end| end + 1);
            continue;
        }
        if token.is("pub") && is(tokens, index + 1, "const") && is(tokens, index + 2, name) {
            let tail = &tokens[index + 3..];
            let kind = if tail
                .get(2)
                .is_some_and(|lifetime| &source[lifetime.start..lifetime.end] == "'static")
            {
                3
            } else {
                2
            };
            let literal = (is(tail, 0, ":")
                && is(tail, 1, "&")
                && is(tail, kind, "str")
                && is(tail, kind + 1, "=")
                && is(tail, kind + 3, ";"))
            .then(|| tail[kind + 2].text())
            .flatten();
            declarations.push((index, literal));
        }
        index += 1;
    }
    declarations
}

fn check_roles(
    root: &Path,
    path: &Path,
    rooms: &[RoomConfig],
    symbol_type: &str,
    report: &mut Report,
) -> Result<(), Error> {
    let source = read(&root.join(path))?;
    let tokens = lex(&source);
    let lines = Lines::new(&source);
    let expected = rooms
        .iter()
        .map(|room| (room.symbol.as_str(), room.role.as_str()))
        .collect::<BTreeMap<_, _>>();
    let mut seen = BTreeSet::new();
    for arm in tokens.windows(5) {
        if (arm[0].is(symbol_type) || arm[0].is("Self"))
            && arm[1].is("::")
            && arm[3].is("=>")
            && let (Some(variant), Some(role)) = (arm[2].word(), arm[4].text())
        {
            let wanted = expected.get(variant).copied();
            let duplicate = !seen.insert(variant);
            let message = if duplicate {
                Some(format!("duplicate role mapping for {variant}"))
            } else if let Some(wanted) = wanted {
                (role != wanted).then(|| format!("{variant} maps to {role:?}. Use {wanted:?}."))
            } else {
                Some(format!("unexpected role-map variant {variant}"))
            };
            if let Some(message) = message {
                report.add(
                    RuleId::RoomRoleMap,
                    path,
                    lines.span(arm[0].start, arm[4].end),
                    message,
                );
            }
        }
    }
    for (variant, role) in expected {
        if !seen.contains(variant) {
            report.add(
                RuleId::RoomRoleMap,
                path,
                Span::start(),
                format!("missing role mapping {variant} to {role:?}"),
            );
        }
    }
    Ok(())
}

struct Scanner<'a> {
    source: Lines<'a>,
    path: &'a Path,
    forbidden: &'a [(&'a String, Vec<&'a str>)],
    room: Option<&'a RoomConfig>,
    settings: &'a RustConfig,
}

impl Scanner<'_> {
    fn check(&self, tokens: &[Token<'_>], report: &mut Report) {
        let mut index = 0;
        while index < tokens.len() {
            if !self.settings.scan_tests
                && tokens[index].is("#")
                && let Some((end, inner)) = attribute(tokens, index)
                && test_attribute(&tokens[index + 2 + usize::from(inner)..end])
            {
                index = skip_item(tokens, end + 1, inner);
                continue;
            }
            if tokens[index].is("use") {
                index = self.use_tree(tokens, index + 1, report);
                continue;
            }
            let start = index;
            let mut path = Vec::new();
            while let Some(word) = tokens.get(index).and_then(Token::word) {
                path.push((word, &tokens[index]));
                index += 1;
                if !is(tokens, index, "::") {
                    break;
                }
                index += 1;
            }
            if path.len() > 1 || self.forbidden.iter().any(|(_, parts)| parts.len() == 1) {
                self.check_path(&path, report);
            }
            if let Some(&(head, token)) = path.last()
                && self.room.is_some()
                && head == self.settings.room_symbol_type
                && is(tokens, index, "as")
            {
                self.banned_import(token, report);
            }
            if index == start {
                index += 1;
            }
        }
    }

    fn check_path(&self, path: &[(&str, &Token<'_>)], report: &mut Report) {
        for (text, parts) in self.forbidden {
            for segment in path.windows(parts.len()) {
                if segment
                    .iter()
                    .zip(parts)
                    .all(|((word, _), part)| word == part)
                {
                    let (first, last) = (segment[0].1, segment[segment.len() - 1].1);
                    report.add(
                        RuleId::ForbiddenRustPath,
                        self.path,
                        self.source.span(first.start, last.end),
                        format!("remove forbidden Rust path {text}"),
                    );
                }
            }
        }
        let Some(room) = self.room else {
            return;
        };
        for pair in path.windows(2) {
            let [(head, first), (variant, last)] = pair else {
                unreachable!()
            };
            if *head == self.settings.room_symbol_type && *variant != room.symbol {
                report.add(
                    RuleId::RoomSymbol,
                    self.path,
                    self.source.span(first.start, last.end),
                    format!(
                        "room {:?} may use only {}::{}, found {head}::{variant}",
                        room.crate_name, self.settings.room_symbol_type, room.symbol
                    ),
                );
            }
        }
    }

    fn banned_import(&self, token: &Token<'_>, report: &mut Report) {
        report.add(
            RuleId::RustImport,
            self.path,
            self.source.span(token.start, token.end),
            format!(
                "refer to {} variants directly. Remove the glob, brace import or alias.",
                self.settings.room_symbol_type
            ),
        );
    }

    fn use_tree(&self, tokens: &[Token<'_>], mut index: usize, report: &mut Report) -> usize {
        let mut path: Vec<(&str, &Token<'_>)> = Vec::new();
        let mut groups = Vec::new();
        // A brace group preserves its prefix for each comma-separated branch.
        while let Some(token) = tokens.get(index) {
            match &token.kind {
                lexer::Kind::Word("as") => {
                    if self.room.is_some()
                        && let Some((_, symbol)) = path
                            .iter()
                            .find(|(word, _)| *word == self.settings.room_symbol_type)
                    {
                        self.banned_import(symbol, report);
                    }
                    index += 1;
                }
                lexer::Kind::Word(word) => {
                    if *word != "self" || path.is_empty() {
                        path.push((*word, token));
                    }
                }
                lexer::Kind::Symbol("{" | "*") => {
                    if self.room.is_some()
                        && let Some((_, symbol)) = path
                            .last()
                            .filter(|(word, _)| *word == self.settings.room_symbol_type)
                    {
                        self.banned_import(symbol, report);
                    }
                    if token.is("{") {
                        groups.push(path.len());
                    } else {
                        self.check_path(&path, report);
                    }
                }
                lexer::Kind::Symbol("}") => {
                    if let Some(prefix) = groups.pop() {
                        if path.len() > prefix {
                            self.check_path(&path, report);
                        }
                        path.truncate(prefix);
                    } else {
                        return index;
                    }
                }
                lexer::Kind::Symbol(",") => {
                    self.check_path(&path, report);
                    path.truncate(groups.last().copied().unwrap_or(0));
                }
                lexer::Kind::Symbol(";") => {
                    self.check_path(&path, report);
                    return index + 1;
                }
                lexer::Kind::Symbol("::") => {}
                _ => return index,
            }
            index += 1;
        }
        index
    }
}

fn attribute(tokens: &[Token<'_>], index: usize) -> Option<(usize, bool)> {
    if !is(tokens, index, "#") {
        return None;
    }
    let inner = is(tokens, index + 1, "!");
    let start = index + 1 + usize::from(inner);
    if !is(tokens, start, "[") {
        return None;
    }
    closing(tokens, start, "[", "]").map(|end| (end, inner))
}

fn test_attribute(tokens: &[Token<'_>]) -> bool {
    is(tokens, 0, "test")
        || (is(tokens, 0, "cfg")
            && is(tokens, 1, "(")
            && is(tokens, tokens.len().saturating_sub(1), ")")
            && when_not_test(&tokens[2..tokens.len() - 1], 0) == Some(false))
}

fn when_not_test(tokens: &[Token<'_>], depth: usize) -> Option<bool> {
    if depth == 64 {
        return None;
    }
    if tokens.len() == 1 && is(tokens, 0, "test") {
        return Some(false);
    }
    if tokens.len() < 3 || !is(tokens, 1, "(") || !is(tokens, tokens.len() - 1, ")") {
        return None;
    }
    let operator = tokens.first()?.word()?;
    let mut args = Vec::new();
    let mut start = 2;
    let end = tokens.len() - 1;
    let mut index = start;
    while index < end {
        if tokens[index].is("(") {
            index = closing(tokens, index, "(", ")")?;
        } else if tokens[index].is(",") {
            args.push(when_not_test(&tokens[start..index], depth + 1));
            start = index + 1;
        }
        index += 1;
    }
    if start < end {
        args.push(when_not_test(&tokens[start..end], depth + 1));
    }
    match operator {
        "not" if args.len() == 1 => args[0].map(|value| !value),
        "all" if args.contains(&Some(false)) => Some(false),
        "all" if args.iter().all(|arg| *arg == Some(true)) => Some(true),
        "any" if args.contains(&Some(true)) => Some(true),
        "any" if args.iter().all(|arg| *arg == Some(false)) => Some(false),
        _ => None,
    }
}

fn skip_item(tokens: &[Token<'_>], mut index: usize, inner: bool) -> usize {
    if inner {
        while index < tokens.len() {
            if tokens[index].is("}") {
                return index + 1;
            }
            if tokens[index].is("{") {
                let Some(end) = closing(tokens, index, "{", "}") else {
                    return tokens.len();
                };
                index = end;
            }
            index += 1;
        }
        return index;
    }
    let start = index;
    let mut assignment = false;
    while index < tokens.len() {
        let token = &tokens[index];
        if token.is("#")
            && let Some((end, _)) = attribute(tokens, index)
        {
            index = end + 1;
            continue;
        }
        for (open, close) in [("(", ")"), ("[", "]"), ("{", "}")] {
            if token.is(open) {
                let Some(end) = closing(tokens, index, open, close) else {
                    return tokens.len();
                };
                if open == "{"
                    && !assignment
                    && !tokens[start..index].iter().any(|token| token.is("use"))
                {
                    return end + 1;
                }
                index = end;
                break;
            }
        }
        if token.is("=") {
            assignment = true;
        }
        if token.is(";") {
            return index + 1;
        }
        if token.is("}") {
            return index;
        }
        index += 1;
    }
    index
}
