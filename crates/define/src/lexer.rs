//! Text into tokens: words, parameters, strings, numbers and symbols, each
//! with the span of text it came from. Spaces and `--` comments go.

use crate::{Error, Span};

/// One word of the language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Token {
    /// A name or a keyword: keywords are told apart by the parser, without
    /// regard to case, so `limit` can still be a name where one is due.
    Word(String),
    /// `$name`.
    Param(String),
    /// `'text'`, with `''` read as one quote.
    Str(String),
    /// Digits, with an optional fraction: kept as written, never as a
    /// float, so `12.50` stays exact.
    Number(String),
    /// Punctuation and operators.
    Symbol(Symbol),
}

/// Punctuation and operators: those the language uses, and those SQL
/// uses that it refuses, so the refusal can name them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Symbol {
    LeftParen,
    RightParen,
    LeftBracket,
    RightBracket,
    Comma,
    Dot,
    Semicolon,
    Star,
    Equals,
    NotEquals,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    Plus,
    Minus,
    Slash,
}

impl Symbol {
    pub(crate) fn text(self) -> &'static str {
        match self {
            Symbol::LeftParen => "(",
            Symbol::RightParen => ")",
            Symbol::LeftBracket => "[",
            Symbol::RightBracket => "]",
            Symbol::Comma => ",",
            Symbol::Dot => ".",
            Symbol::Semicolon => ";",
            Symbol::Star => "*",
            Symbol::Equals => "=",
            Symbol::NotEquals => "<>",
            Symbol::Less => "<",
            Symbol::LessEqual => "<=",
            Symbol::Greater => ">",
            Symbol::GreaterEqual => ">=",
            Symbol::Plus => "+",
            Symbol::Minus => "-",
            Symbol::Slash => "/",
        }
    }
}

/// The tokens of `text`, each with its span.
pub(crate) fn tokens(text: &str) -> Result<Vec<(Token, Span)>, Error> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        let byte = bytes[at];
        let token = match byte {
            b' ' | b'\t' | b'\r' | b'\n' => {
                at += 1;
                continue;
            }
            b'-' if bytes.get(at + 1) == Some(&b'-') => {
                while at < bytes.len() && bytes[at] != b'\n' {
                    at += 1;
                }
                continue;
            }
            b'\'' => {
                at += 1;
                let mut value = String::new();
                loop {
                    match text[at..].find('\'') {
                        None => {
                            return Err(Error::new(
                                "this string is never closed: add a ' at its end",
                                Span::new(start, text.len()),
                            ));
                        }
                        Some(quote) => {
                            value.push_str(&text[at..at + quote]);
                            at += quote + 1;
                            if bytes.get(at) == Some(&b'\'') {
                                value.push('\'');
                                at += 1;
                            } else {
                                break;
                            }
                        }
                    }
                }
                Token::Str(value)
            }
            b'$' => {
                at += 1;
                let name_start = at;
                while at < bytes.len() && is_name_byte(bytes[at]) {
                    at += 1;
                }
                if at == name_start || bytes[name_start].is_ascii_digit() {
                    return Err(Error::new(
                        "a parameter needs a name after $, such as $category",
                        Span::new(start, at.max(start + 1)),
                    ));
                }
                Token::Param(text[name_start..at].to_owned())
            }
            b'0'..=b'9' => {
                while at < bytes.len() && bytes[at].is_ascii_digit() {
                    at += 1;
                }
                if bytes.get(at) == Some(&b'.') && bytes.get(at + 1).is_some_and(u8::is_ascii_digit)
                {
                    at += 1;
                    while at < bytes.len() && bytes[at].is_ascii_digit() {
                        at += 1;
                    }
                }
                if at < bytes.len() && is_name_byte(bytes[at]) {
                    return Err(Error::new(
                        "a name can't start with a digit",
                        Span::new(start, at + 1),
                    ));
                }
                Token::Number(text[start..at].to_owned())
            }
            byte if is_name_byte(byte) => {
                while at < bytes.len() && is_name_byte(bytes[at]) {
                    at += 1;
                }
                Token::Word(text[start..at].to_owned())
            }
            _ => {
                let next = bytes.get(at + 1).copied();
                let (symbol, len) = match (byte, next) {
                    (b'<', Some(b'=')) => (Symbol::LessEqual, 2),
                    (b'<', Some(b'>')) => (Symbol::NotEquals, 2),
                    (b'>', Some(b'=')) => (Symbol::GreaterEqual, 2),
                    (b'!', Some(b'=')) => (Symbol::NotEquals, 2),
                    (b'(', _) => (Symbol::LeftParen, 1),
                    (b')', _) => (Symbol::RightParen, 1),
                    (b'[', _) => (Symbol::LeftBracket, 1),
                    (b']', _) => (Symbol::RightBracket, 1),
                    (b',', _) => (Symbol::Comma, 1),
                    (b'.', _) => (Symbol::Dot, 1),
                    (b';', _) => (Symbol::Semicolon, 1),
                    (b'*', _) => (Symbol::Star, 1),
                    (b'=', _) => (Symbol::Equals, 1),
                    (b'<', _) => (Symbol::Less, 1),
                    (b'>', _) => (Symbol::Greater, 1),
                    (b'+', _) => (Symbol::Plus, 1),
                    (b'-', _) => (Symbol::Minus, 1),
                    (b'/', _) => (Symbol::Slash, 1),
                    _ => {
                        let width = text[at..].chars().next().map_or(1, char::len_utf8);
                        let shown = &text[at..at + width];
                        let hint = match byte {
                            b'"' => ": strings take single quotes, as in 'red'",
                            b'`' => ": names need no quotes",
                            _ => "",
                        };
                        return Err(Error::new(
                            format!("unexpected character {shown:?}{hint}"),
                            Span::new(at, at + width),
                        ));
                    }
                };
                at += len;
                Token::Symbol(symbol)
            }
        };
        out.push((token, Span::new(start, at)));
    }
    Ok(out)
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}
