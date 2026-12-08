//! Errors that point at the text.

use std::fmt;

use crate::Span;

/// What is wrong with a shape's text, and where.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    /// What is wrong, in the language's words.
    pub message: String,
    /// The text it is about.
    pub span: Span,
}

impl Error {
    /// An error about `span`.
    pub fn new(message: impl Into<String>, span: Span) -> Error {
        Error {
            message: message.into(),
            span,
        }
    }

    /// Where the error starts in `text`, as a line and a column, both
    /// from 1. Columns count characters, not bytes.
    pub fn position(&self, text: &str) -> Position {
        Position::of(text, self.span.start)
    }

    /// The error shown against `text`: the message, the line and column,
    /// and the line itself with the span underlined.
    pub fn render(&self, text: &str) -> String {
        Rendered { error: self, text }.to_string()
    }
}

/// A line and a column, both from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    /// The line.
    pub line: usize,
    /// The column, in characters.
    pub column: usize,
}

impl Position {
    /// Where byte `offset` of `text` is. An offset past the end, or inside
    /// a character, is taken at the nearest character boundary before it.
    pub fn of(text: &str, offset: usize) -> Position {
        let mut offset = offset.min(text.len());
        while !text.is_char_boundary(offset) {
            offset -= 1;
        }
        let before = &text[..offset];
        let line_start = before.rfind('\n').map_or(0, |at| at + 1);
        Position {
            line: before.matches('\n').count() + 1,
            column: before[line_start..].chars().count() + 1,
        }
    }
}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}, column {}", self.line, self.column)
    }
}

struct Rendered<'a> {
    error: &'a Error,
    text: &'a str,
}

impl fmt::Display for Rendered<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = self.text;
        let position = self.error.position(text);
        writeln!(f, "error: {}", self.error.message)?;
        writeln!(f, " --> {position}")?;
        let line = text.lines().nth(position.line - 1).unwrap_or("");
        let number = position.line.to_string();
        let pad = " ".repeat(number.len());
        writeln!(f, "{pad} |")?;
        writeln!(f, "{number} | {line}")?;
        // Underline the span on this line, at least one character.
        let line_chars = line.chars().count();
        let start = (position.column - 1).min(line_chars);
        let end_position = Position::of(text, self.error.span.end);
        let end = if end_position.line == position.line {
            (end_position.column - 1).min(line_chars)
        } else {
            line_chars
        };
        let width = end.saturating_sub(start).max(1);
        write!(f, "{pad} | {}{}", " ".repeat(start), "^".repeat(width))
    }
}
