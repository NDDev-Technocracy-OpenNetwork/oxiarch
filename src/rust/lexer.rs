use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Kind<'a> {
    Word(&'a str),
    Text(Cow<'a, str>),
    Symbol(&'a str),
    Opaque,
}

#[derive(Debug)]
pub(super) struct Token<'a> {
    pub(super) kind: Kind<'a>,
    pub(super) start: usize,
    pub(super) end: usize,
}

impl Token<'_> {
    pub(super) fn is(&self, text: &str) -> bool {
        matches!(self.kind, Kind::Word(word) | Kind::Symbol(word) if word == text)
    }

    pub(super) fn word(&self) -> Option<&str> {
        if let Kind::Word(word) = self.kind {
            Some(word)
        } else {
            None
        }
    }

    pub(super) fn text(&self) -> Option<&str> {
        if let Kind::Text(text) = &self.kind {
            Some(text)
        } else {
            None
        }
    }
}

static IDENTIFIER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A(?:\p{XID_Start}|_)\p{XID_Continue}*").expect("valid Rust identifier regex")
});

pub(super) fn lex(source: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < source.len() {
        let tail = &source[index..];
        let first = tail.chars().next().expect("nonempty token input");
        if first.is_whitespace() {
            index += first.len_utf8();
            continue;
        }
        if tail.starts_with("//") {
            index += tail.find('\n').unwrap_or(tail.len());
            continue;
        }
        if tail.starts_with("/*") {
            index += block_comment(tail);
            continue;
        }
        let (kind, width) = if let Some((bytes, body, width)) = raw_string(tail) {
            let kind = body
                .filter(|_| !bytes)
                .map_or(Kind::Opaque, |body| Kind::Text(Cow::Borrowed(body)));
            (kind, width)
        } else if let Some((prefix, rest)) = string_start(tail) {
            let closing = quoted(rest);
            let width = prefix + 1 + closing.map_or(rest.len(), |end| end + 1);
            let kind = closing
                .filter(|_| prefix == 0)
                .and_then(|end| decode_string(&rest[..end]))
                .map_or(Kind::Opaque, Kind::Text);
            (kind, width)
        } else if let Some(width) = apostrophe(tail) {
            (Kind::Opaque, width)
        } else if let Some(word) = IDENTIFIER.find(tail.strip_prefix("r#").unwrap_or(tail)) {
            let prefix = usize::from(tail.starts_with("r#")) * 2;
            (Kind::Word(word.as_str()), prefix + word.end())
        } else {
            let width = if tail.starts_with("::") || tail.starts_with("=>") {
                2
            } else {
                first.len_utf8()
            };
            (Kind::Symbol(&tail[..width]), width)
        };
        tokens.push(Token {
            kind,
            start: index,
            end: index + width,
        });
        index += width;
    }
    tokens
}

fn block_comment(source: &str) -> usize {
    let mut tokens = source.as_bytes().windows(2).enumerate();
    let mut depth = 0;
    while let Some((index, token)) = tokens.next() {
        match token {
            b"/*" => {
                depth += 1;
                tokens.next();
            }
            b"*/" => {
                depth -= 1;
                if depth == 0 {
                    return index + 2;
                }
                tokens.next();
            }
            _ => {}
        }
    }
    source.len()
}

fn raw_string(tail: &str) -> Option<(bool, Option<&str>, usize)> {
    let (bytes, rest) =
        if let Some(rest) = tail.strip_prefix("br").or_else(|| tail.strip_prefix("cr")) {
            (true, rest)
        } else {
            (false, tail.strip_prefix('r')?)
        };
    let hashes = rest.bytes().take_while(|byte| *byte == b'#').count();
    let content = rest.get(hashes..)?.strip_prefix('"')?;
    let start = tail.len() - content.len();
    let suffix = format!("\"{}", "#".repeat(hashes));
    let end = content.find(&suffix);
    Some((
        bytes,
        end.map(|end| &content[..end]),
        end.map_or(tail.len(), |end| start + end + suffix.len()),
    ))
}

fn string_start(tail: &str) -> Option<(usize, &str)> {
    if let Some(rest) = tail.strip_prefix('"') {
        Some((0, rest))
    } else {
        tail.strip_prefix("b\"")
            .or_else(|| tail.strip_prefix("c\""))
            .map(|rest| (1, rest))
    }
}

fn quoted(content: &str) -> Option<usize> {
    let mut chars = content.char_indices();
    while let Some((index, character)) = chars.next() {
        match character {
            '"' => return Some(index),
            '\\' => {
                chars.next();
            }
            _ => {}
        }
    }
    None
}

fn apostrophe(tail: &str) -> Option<usize> {
    let (prefix, content) = if let Some(content) = tail.strip_prefix("b'") {
        (2, content)
    } else {
        (1, tail.strip_prefix('\'')?)
    };
    let first = content.chars().next()?;
    let width = if first == '\\' {
        match content.as_bytes().get(1) {
            Some(b'x') => 4,
            Some(b'u') => content.find('}')? + 1,
            Some(_) => 2,
            None => return None,
        }
    } else {
        first.len_utf8()
    };
    if content.as_bytes().get(width) == Some(&b'\'') {
        return Some(prefix + width + 1);
    }
    if prefix == 1 {
        let body = content.strip_prefix("r#").unwrap_or(content);
        return IDENTIFIER
            .find(body)
            .map(|word| prefix + content.len() - body.len() + word.end());
    }
    None
}

fn decode_string(content: &str) -> Option<Cow<'_, str>> {
    if !content.contains('\\') && !content.contains("\r\n") {
        return Some(Cow::Borrowed(content));
    }
    let normalized = content.replace("\r\n", "\n");
    let mut output = String::new();
    let mut chars = normalized.chars().peekable();
    while let Some(character) = chars.next() {
        if character != '\\' {
            output.push(character);
            continue;
        }
        let escaped = match chars.next()? {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            '0' => '\0',
            escaped @ ('"' | '\'' | '\\') => escaped,
            'x' => char::from_u32(chars.next()?.to_digit(16)? * 16 + chars.next()?.to_digit(16)?)?,
            'u' if chars.next() == Some('{') => {
                let hex: String = chars
                    .by_ref()
                    .take_while(|character| *character != '}')
                    .filter(|character| *character != '_')
                    .collect();
                char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?
            }
            '\n' => {
                while chars
                    .next_if(|character| character.is_ascii_whitespace())
                    .is_some()
                {}
                continue;
            }
            _ => return None,
        };
        output.push(escaped);
    }
    Some(Cow::Owned(output))
}

pub(super) fn is(tokens: &[Token<'_>], index: usize, value: &str) -> bool {
    tokens.get(index).is_some_and(|token| token.is(value))
}

pub(super) fn closing(
    tokens: &[Token<'_>],
    start: usize,
    open: &str,
    close: &str,
) -> Option<usize> {
    let mut level = 0;
    for (index, token) in tokens.iter().enumerate().skip(start) {
        if token.is(open) {
            level += 1;
        } else if token.is(close) {
            level -= 1;
            if level == 0 {
                return Some(index);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::lex;

    #[test]
    fn raw_identifier_and_lifetime_are_distinct_from_literals() {
        let tokens = lex(r#"fn f<'room>() { Room::r#Box; let _ = ('r', '\u{20}', b'\''); }"#);
        assert_eq!(
            tokens
                .iter()
                .filter_map(super::Token::word)
                .collect::<Vec<_>>(),
            ["fn", "f", "Room", "Box", "let", "_"]
        );
    }

    proptest! {
        #[test]
        fn raw_string_content_does_not_become_rust_tokens(body in "[^\"]{0,160}") {
            let source = format!("r###\"{body}\"### RoomId::Own");
            let tokens = lex(&source);
            prop_assert_eq!(tokens.len(), 4);
            prop_assert_eq!(tokens[0].text(), Some(body.as_str()));
            prop_assert_eq!(tokens[1].word(), Some("RoomId"));
            prop_assert_eq!(tokens[3].word(), Some("Own"));
        }

        #[test]
        fn ranges_are_monotonic_and_always_utf8_boundaries(source in ".{0,160}") {
            let mut end = 0;
            for token in lex(&source) {
                prop_assert!(token.start >= end);
                end = token.end;
                prop_assert!(source.get(token.start..token.end).is_some());
            }
        }
    }
}
