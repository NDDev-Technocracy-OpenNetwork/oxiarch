use std::ops::Range;

pub(super) struct Statement<'a> {
    pub(super) sql: &'a str,
    pub(super) range: Range<usize>,
    pub(super) global: bool,
    pub(super) opaque_do: bool,
    pub(super) concurrent_drop: Option<Range<usize>>,
    pub(super) local_setting: bool,
}

#[derive(Debug)]
pub(super) struct SplitError {
    pub(super) start: usize,
    pub(super) message: &'static str,
}

pub(super) fn statements(source: &str) -> Result<Vec<Statement<'_>>, SplitError> {
    let mut scanner = Scanner {
        source,
        offset: 0,
        start: None,
        end: 0,
        prefix: Vec::new(),
        global: false,
        body: false,
        statements: Vec::new(),
    };
    while scanner.offset < source.len() {
        scanner.step()?;
    }
    scanner.finish();
    Ok(scanner.statements)
}

struct Scanner<'a> {
    source: &'a str,
    offset: usize,
    start: Option<usize>,
    end: usize,
    prefix: Vec<Option<Range<usize>>>,
    global: bool,
    body: bool,
    statements: Vec<Statement<'a>>,
}

impl<'a> Scanner<'a> {
    fn step(&mut self) -> Result<(), SplitError> {
        let index = self.offset;
        let rest = &self.source[index..];
        let first = rest.chars().next().expect("nonempty SQL input");
        match first {
            c if c.is_whitespace() => self.offset += c.len_utf8(),
            '-' if rest.starts_with("--") => self.line_comment(rest),
            '/' if rest.starts_with("/*") => {
                self.offset += block_comment(rest).ok_or_else(|| self.unclosed("block comment"))?;
            }
            ';' => {
                if self.start.is_some() {
                    self.end = index + 1;
                }
                self.finish();
                self.offset += 1;
            }
            '$' if delimiter(rest).is_some() => {
                let tag = delimiter(rest).expect("matched dollar delimiter");
                let content = &rest[tag.len()..];
                let close = content
                    .find(tag)
                    .ok_or_else(|| self.unclosed("dollar-quoted string"))?;
                self.token(tag.len() * 2 + close, false);
                self.body = true;
            }
            'e' | 'E' if rest.as_bytes().get(1) == Some(&b'\'') => {
                let length =
                    quote(&rest[1..], b'\'', true).ok_or_else(|| self.unclosed("escape string"))?;
                self.token(length + 1, false);
                self.body = true;
            }
            '\'' | '"' => {
                let length = quote(rest, rest.as_bytes()[0], false).ok_or_else(|| {
                    self.unclosed(if first == '\'' {
                        "string"
                    } else {
                        "quoted identifier"
                    })
                })?;
                self.token(length, false);
                self.body |= first == '\'';
            }
            c if identifier_start(c) => {
                let width = rest
                    .char_indices()
                    .find(|(offset, character)| *offset > 0 && !identifier_continue(*character))
                    .map_or(rest.len(), |(index, _)| index);
                self.token(width, true);
            }
            other => self.token(other.len_utf8(), false),
        }
        Ok(())
    }

    fn line_comment(&mut self, rest: &str) {
        let width = rest.find(['\n', '\r']).unwrap_or(rest.len());
        if rest[2..width].trim() == "oxiarch: global-table" {
            let previous = self.statements.last_mut();
            if self.start.is_none()
                && let Some(previous) = previous
                && self.source[previous.range.end..self.offset]
                    .chars()
                    .all(|character| character == ' ' || character == '\t')
            {
                previous.global = true;
            } else {
                self.global = true;
            }
        }
        self.offset += width;
    }

    fn token(&mut self, width: usize, word: bool) {
        self.start.get_or_insert(self.offset);
        if self.prefix.len() < 3 {
            self.prefix
                .push(word.then_some(self.offset..self.offset + width));
        }
        self.offset += width;
        self.end = self.offset;
    }

    fn finish(&mut self) {
        if let Some(start) = self.start.take() {
            let is = |index, expected: &str| {
                self.prefix.get(index).and_then(Option::as_ref).is_some_and(
                    |range: &Range<usize>| {
                        self.source[range.clone()].eq_ignore_ascii_case(expected)
                    },
                )
            };
            let concurrent_drop =
                (is(0, "drop") && is(1, "index") && is(2, "concurrently")).then(|| {
                    let range = self.prefix[2].clone().expect("matched prefix word");
                    range.start - start..range.end - start
                });
            self.statements.push(Statement {
                sql: &self.source[start..self.end],
                range: start..self.end,
                global: self.global,
                opaque_do: is(0, "do") && self.body,
                concurrent_drop,
                local_setting: is(0, "set") && is(1, "local"),
            });
        }
        self.prefix.clear();
        self.global = false;
        self.body = false;
    }

    fn unclosed(&self, kind: &'static str) -> SplitError {
        SplitError {
            start: self.offset,
            message: kind,
        }
    }
}

fn block_comment(rest: &str) -> Option<usize> {
    let mut tokens = rest.as_bytes().windows(2).enumerate();
    let mut depth = 0;
    while let Some((offset, pair)) = tokens.next() {
        match pair {
            b"/*" => {
                depth += 1;
                tokens.next();
            }
            b"*/" => {
                depth -= 1;
                if depth == 0 {
                    return Some(offset + 2);
                }
                tokens.next();
            }
            _ => {}
        }
    }
    None
}

fn quote(rest: &str, mark: u8, escaped: bool) -> Option<usize> {
    let mut bytes = rest
        .as_bytes()
        .iter()
        .copied()
        .enumerate()
        .skip(1)
        .peekable();
    while let Some((index, byte)) = bytes.next() {
        if escaped && byte == b'\\' {
            bytes.next();
        } else if byte == mark && bytes.next_if(|(_, next)| *next == mark).is_none() {
            return Some(index + 1);
        }
    }
    None
}

fn delimiter(source: &str) -> Option<&str> {
    let rest = source.strip_prefix('$')?;
    if rest.starts_with('$') {
        return Some("$$");
    }
    if !rest.chars().next().is_some_and(identifier_start) {
        return None;
    }
    let end = rest.find(|character| character == '$' || !identifier_continue(character))?;
    (rest.as_bytes()[end] == b'$').then(|| &source[..end + 2])
}

fn identifier_start(character: char) -> bool {
    character == '_' || character.is_ascii_alphabetic() || !character.is_ascii()
}

fn identifier_continue(character: char) -> bool {
    identifier_start(character) || character.is_ascii_digit() || character == '$'
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::statements;

    #[test]
    fn separates_prefix_directive_from_same_line_suffix() {
        let statements = statements(concat!(
            "CREATE TABLE inventory.items(id bigint); -- oxiarch: global-table\n",
            "CREATE TABLE inventory.other(id bigint);\n",
            "-- oxiarch: global-table\n",
            "CREATE TABLE inventory.categories(id bigint);\n",
        ))
        .unwrap();
        assert_eq!(
            statements
                .iter()
                .map(|item| item.global)
                .collect::<Vec<_>>(),
            [true, false, true]
        );
    }

    #[test]
    fn preserves_escape_and_dollar_quote_boundaries() {
        let source = r#"SELECT E'escaped\';inside'; SELECT $$dollar;quoted$$;
            SELECT $custom_1$one;two$custom_1$; SELECT "a;b""c" FROM t; DO $$ opaque; $$;"#;
        let items = statements(source).unwrap();
        assert_eq!(items.len(), 5);
        assert!(!items[2].opaque_do);
        assert!(items[4].opaque_do);
        for item in items {
            assert_eq!(item.sql, &source[item.range]);
        }
    }

    proptest! {
        #[test]
        fn arbitrary_content_in_a_nonconflicting_dollar_quote_does_not_split(body in "[^$]{0,160}") {
            let source = format!("DO $body${body}$body$;\nSELECT 1;");
            let items = statements(&source).unwrap();
            prop_assert_eq!(items.len(), 2);
            prop_assert!(items[0].opaque_do);
            prop_assert_eq!(items[1].sql, "SELECT 1;");
        }

        #[test]
        fn ranges_are_monotonic_and_always_utf8_boundaries(source in ".{0,160}") {
            if let Ok(items) = statements(&source) {
                let mut end = 0;
                for item in items {
                    prop_assert!(item.range.start >= end);
                    end = item.range.end;
                    prop_assert_eq!(source.get(item.range), Some(item.sql));
                }
            }
        }
    }
}
