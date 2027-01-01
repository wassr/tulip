// SPDX-License-Identifier: GPL-3.0-or-later

//! Hand-written lexer for Tulip source files.

use crate::diag::{Diagnostic, DiagnosticBag};
use crate::span::{FileId, Span};
use crate::token::{IntWidth, Token, TokenKind};

/// Tokenize a single Tulip source file into a [`Vec<Token>`] ending with [`TokenKind::Eof`].
pub fn lex(file: FileId, source: &str, diags: &mut DiagnosticBag) -> Vec<Token> {
    let mut lexer = Lexer {
        file,
        src: source,
        bytes: source.as_bytes(),
        pos: 0,
        diags,
    };
    let mut tokens = Vec::new();
    while let Some(tok) = lexer.next_token() {
        tokens.push(tok);
    }
    let eof_span = Span::new(file, source.len(), source.len());
    tokens.push(Token::new(TokenKind::Eof, eof_span));
    tokens
}

struct Lexer<'a> {
    file: FileId,
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    diags: &'a mut DiagnosticBag,
}

impl<'a> Lexer<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn span(&self, start: usize, end: usize) -> Span {
        Span::new(self.file, start, end)
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                self.pos += 1;
            }
            match (self.peek(), self.peek_at(1)) {
                (Some(b'/'), Some(b'/')) => {
                    self.pos += 2;
                    while let Some(b) = self.peek() {
                        if b == b'\n' {
                            break;
                        }
                        self.pos += 1;
                    }
                }
                (Some(b'/'), Some(b'*')) => {
                    let start = self.pos;
                    self.pos += 2;
                    let mut closed = false;
                    while let Some(b) = self.bump() {
                        if b == b'*' && self.peek() == Some(b'/') {
                            self.pos += 1;
                            closed = true;
                            break;
                        }
                    }
                    if !closed {
                        let span = self.span(start, self.pos);
                        self.diags.push(
                            Diagnostic::error("unterminated block comment")
                                .with_code("E0001")
                                .with_label(span, "comment starts here"),
                        );
                    }
                }
                _ => break,
            }
        }
    }

    fn next_token(&mut self) -> Option<Token> {
        self.skip_ws_and_comments();
        let start = self.pos;
        let b = self.bump()?;

        let kind = match b {
            b'(' => TokenKind::LParen,
            b')' => TokenKind::RParen,
            b'[' => TokenKind::LBracket,
            b']' => TokenKind::RBracket,
            b'{' => TokenKind::LBrace,
            b'}' => TokenKind::RBrace,
            b',' => TokenKind::Comma,
            b';' => TokenKind::Semicolon,
            b'.' => TokenKind::Dot,
            b'@' => TokenKind::At,
            b'+' => TokenKind::Plus,
            b'*' => TokenKind::Star,
            b'/' => TokenKind::Slash,
            b'%' => TokenKind::Percent,
            b'~' => TokenKind::Tilde,
            b'^' => TokenKind::Caret,
            b':' => {
                if self.peek() == Some(b':') {
                    self.pos += 1;
                    TokenKind::ColonColon
                } else {
                    TokenKind::Colon
                }
            }
            b'-' => {
                if self.peek() == Some(b'>') {
                    self.pos += 1;
                    TokenKind::Arrow
                } else {
                    TokenKind::Minus
                }
            }
            b'=' => match self.peek() {
                Some(b'=') => {
                    self.pos += 1;
                    TokenKind::EqEq
                }
                Some(b'>') => {
                    self.pos += 1;
                    TokenKind::FatArrow
                }
                _ => TokenKind::Eq,
            },
            b'!' => {
                if self.peek() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::BangEq
                } else {
                    TokenKind::Bang
                }
            }
            b'<' => match self.peek() {
                Some(b'<') => {
                    self.pos += 1;
                    TokenKind::Shl
                }
                Some(b'=') => {
                    self.pos += 1;
                    TokenKind::LtEq
                }
                _ => TokenKind::Lt,
            },
            b'>' => match self.peek() {
                Some(b'>') => {
                    self.pos += 1;
                    TokenKind::Shr
                }
                Some(b'=') => {
                    self.pos += 1;
                    TokenKind::GtEq
                }
                _ => TokenKind::Gt,
            },
            b'&' => {
                if self.peek() == Some(b'&') {
                    self.pos += 1;
                    TokenKind::AmpAmp
                } else {
                    TokenKind::Amp
                }
            }
            b'|' => {
                if self.peek() == Some(b'|') {
                    self.pos += 1;
                    TokenKind::PipePipe
                } else {
                    TokenKind::Pipe
                }
            }
            b'"' => return Some(self.lex_string(start)),
            b'\'' => return Some(self.lex_quote_or_label(start)),
            b'0'..=b'9' => return Some(self.lex_number(start, b)),
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => return Some(self.lex_ident(start)),
            _ => {
                // Consume the full UTF-8 character so spans align on char boundaries.
                let ch_start = start;
                while self.pos < self.bytes.len() && !self.src.is_char_boundary(self.pos) {
                    self.pos += 1;
                }
                let bad = &self.src[ch_start..self.pos];
                let span = self.span(ch_start, self.pos);
                self.diags.push(
                    Diagnostic::error(format!("unexpected character '{bad}'"))
                        .with_code("E0002")
                        .with_label(span, "unrecognized token"),
                );
                return self.next_token();
            }
        };

        Some(Token::new(kind, self.span(start, self.pos)))
    }

    fn lex_ident(&mut self, start: usize) -> Token {
        while matches!(self.peek(), Some(b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_')) {
            self.pos += 1;
        }
        let text = &self.src[start..self.pos];
        let kind = TokenKind::keyword(text).unwrap_or_else(|| TokenKind::Ident(text.to_string()));
        Token::new(kind, self.span(start, self.pos))
    }

    fn lex_quote_or_label(&mut self, start: usize) -> Token {
        match self.peek() {
            None | Some(b'\n') => {
                let span = self.span(start, self.pos);
                self.diags.push(
                    Diagnostic::error("unterminated character literal or empty local label")
                        .with_code("E0003")
                        .with_label(span, "expected character or label name"),
                );
                Token::new(TokenKind::Char(0), span)
            }
            Some(b'\\') => {
                self.pos += 1;
                let byte = self.lex_escape(start);
                if self.peek() == Some(b'\'') {
                    self.pos += 1;
                } else {
                    let span = self.span(start, self.pos);
                    self.diags.push(
                        Diagnostic::error("unterminated character literal")
                            .with_code("E0003")
                            .with_label(span, "expected closing quote '''"),
                    );
                }
                Token::new(TokenKind::Char(byte), self.span(start, self.pos))
            }
            Some(b'a'..=b'z' | b'A'..=b'Z' | b'_') => {
                let ident_start = self.pos;
                while matches!(self.peek(), Some(b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_')) {
                    self.pos += 1;
                }
                let text = &self.src[ident_start..self.pos];
                if self.peek() == Some(b'\'') {
                    self.pos += 1;
                    let span = self.span(start, self.pos);
                    if text.len() != 1 {
                        self.diags.push(
                            Diagnostic::error("character literal must encode a single byte")
                                .with_code("E0004")
                                .with_label(span, "multi-character literal"),
                        );
                        return Token::new(TokenKind::Char(0), span);
                    }
                    Token::new(TokenKind::Char(text.as_bytes()[0]), span)
                } else {
                    Token::new(
                        TokenKind::LocalRef(text.to_string()),
                        self.span(start, self.pos),
                    )
                }
            }
            Some(b'\'') => {
                self.pos += 1;
                let span = self.span(start, self.pos);
                self.diags.push(
                    Diagnostic::error("empty character literal")
                        .with_code("E0004")
                        .with_label(span, "expected a single byte"),
                );
                Token::new(TokenKind::Char(0), span)
            }
            Some(b) => {
                self.pos += 1;
                while self.pos < self.bytes.len() && !self.src.is_char_boundary(self.pos) {
                    self.pos += 1;
                }
                let is_ascii = self.pos - start == 2 && b.is_ascii();
                if self.peek() == Some(b'\'') {
                    self.pos += 1;
                } else {
                    let span = self.span(start, self.pos);
                    self.diags.push(
                        Diagnostic::error("unterminated character literal")
                            .with_code("E0003")
                            .with_label(span, "expected closing quote '''"),
                    );
                    return Token::new(TokenKind::Char(0), span);
                }
                let span = self.span(start, self.pos);
                if !is_ascii {
                    self.diags.push(
                        Diagnostic::error("character literal must encode a single byte")
                            .with_code("E0004")
                            .with_label(span, "use ASCII or \\xNN escape"),
                    );
                    return Token::new(TokenKind::Char(0), span);
                }
                Token::new(TokenKind::Char(b), span)
            }
        }
    }

    fn lex_string(&mut self, start: usize) -> Token {
        let mut out = Vec::new();
        let mut closed = false;
        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    self.pos += 1;
                    closed = true;
                    break;
                }
                b'\\' => {
                    self.pos += 1;
                    out.push(self.lex_escape(self.pos - 1));
                }
                _ => {
                    self.pos += 1;
                    out.push(b);
                }
            }
        }
        let span = self.span(start, self.pos);
        if !closed {
            self.diags.push(
                Diagnostic::error("unterminated string literal")
                    .with_code("E0005")
                    .with_label(span, "missing closing '\"'"),
            );
        }
        Token::new(TokenKind::Str(out), span)
    }

    fn lex_escape(&mut self, esc_start: usize) -> u8 {
        let Some(b) = self.bump() else {
            let span = self.span(esc_start, self.pos);
            self.diags.push(
                Diagnostic::error("unterminated escape sequence")
                    .with_code("E0006")
                    .with_label(span, "expected escape character"),
            );
            return 0;
        };
        match b {
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'0' => 0,
            b'\\' => b'\\',
            b'\'' => b'\'',
            b'"' => b'"',
            b'x' => {
                let h1 = self.bump().and_then(hex_val);
                let h2 = self.bump().and_then(hex_val);
                match (h1, h2) {
                    (Some(a), Some(b)) => (a << 4) | b,
                    _ => {
                        let span = self.span(esc_start, self.pos);
                        self.diags.push(
                            Diagnostic::error("invalid hex escape sequence")
                                .with_code("E0006")
                                .with_label(span, "expected two hex digits after '\\x'"),
                        );
                        0
                    }
                }
            }
            other => {
                let span = self.span(esc_start, self.pos);
                self.diags.push(
                    Diagnostic::error(format!("unknown escape sequence '\\{}'", other as char))
                        .with_code("E0006")
                        .with_label(span, "supported: \\n, \\r, \\t, \\0, \\\\, \\', \\\", \\xNN"),
                );
                0
            }
        }
    }

    fn lex_number(&mut self, start: usize, first: u8) -> Token {
        let after_dot = start > 0 && self.bytes[start - 1] == b'.';
        let (radix, prefix_len) = if first == b'0' {
            match self.peek() {
                Some(b'x' | b'X') => {
                    self.pos += 1;
                    (16u32, 2)
                }
                Some(b'b' | b'B') => {
                    self.pos += 1;
                    (2u32, 2)
                }
                _ => (10u32, 0),
            }
        } else {
            (10u32, 0)
        };

        let digits_start = start + prefix_len;
        let mut digits = String::new();
        if prefix_len == 0 {
            digits.push(first as char);
        }

        while let Some(b) = self.peek() {
            if b == b'_' {
                self.pos += 1;
                continue;
            }
            let valid = match radix {
                2 => matches!(b, b'0' | b'1'),
                10 => b.is_ascii_digit(),
                16 => b.is_ascii_hexdigit(),
                _ => false,
            };
            if valid {
                digits.push(b as char);
                self.pos += 1;
            } else {
                break;
            }
        }

        let suffix_start = self.pos;
        let width = if matches!(self.peek(), Some(b'a'..=b'z' | b'A'..=b'Z')) {
            // Allow dot-separated mode suffixes like `.2k`, `.2r`, `.2kr` to be
            // parsed by the parser as `Dot`, `Int(2)`, `Ident("k"|"r"|"kr")`.
            if after_dot && prefix_len == 0 && digits == "2" {
                let mut end = self.pos;
                while matches!(
                    self.bytes.get(end),
                    Some(b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_')
                ) {
                    end += 1;
                }
                if matches!(&self.src[self.pos..end], "k" | "r" | "kr") {
                    None
                } else {
                    self.pos = end;
                    let suffix = &self.src[suffix_start..self.pos];
                    match suffix {
                        "u8" => Some(IntWidth::U8),
                        "u16" => Some(IntWidth::U16),
                        other => {
                            let span = self.span(suffix_start, self.pos);
                            self.diags.push(
                                Diagnostic::error(format!("invalid numeric suffix '{other}'"))
                                    .with_code("E0007")
                                    .with_label(span, "expected 'u8' or 'u16'"),
                            );
                            None
                        }
                    }
                }
            } else {
                while matches!(self.peek(), Some(b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_')) {
                    self.pos += 1;
                }
                let suffix = &self.src[suffix_start..self.pos];
                match suffix {
                    "u8" => Some(IntWidth::U8),
                    "u16" => Some(IntWidth::U16),
                    other => {
                        let span = self.span(suffix_start, self.pos);
                        self.diags.push(
                            Diagnostic::error(format!("invalid numeric suffix '{other}'"))
                                .with_code("E0007")
                                .with_label(span, "expected 'u8' or 'u16'"),
                        );
                        None
                    }
                }
            }
        } else {
            None
        };

        let span = self.span(start, self.pos);
        if digits.is_empty() {
            self.diags.push(
                Diagnostic::error("expected digits in numeric literal")
                    .with_code("E0007")
                    .with_label(self.span(start, digits_start), "missing digits"),
            );
            return Token::new(TokenKind::Int { value: 0, width }, span);
        }

        let value = match u64::from_str_radix(&digits, radix) {
            Ok(v) => v,
            Err(_) => {
                self.diags.push(
                    Diagnostic::error("integer literal overflows 64 bits")
                        .with_code("E0008")
                        .with_label(span, "value too large"),
                );
                0
            }
        };

        if let Some(w) = width
            && value > w.max_value()
        {
            self.diags.push(
                Diagnostic::error(format!(
                    "literal {value} does not fit in {}",
                    w.name()
                ))
                .with_code("E0008")
                .with_label(span, format!("must be in 0..={}", w.max_value())),
            );
        }

        Token::new(TokenKind::Int { value, width }, span)
    }
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::WarningPolicy;

    fn lex_ok(src: &str) -> Vec<TokenKind> {
        let mut bag = DiagnosticBag::new(WarningPolicy::default());
        let toks = lex(FileId(0), src, &mut bag);
        assert!(!bag.has_errors(), "unexpected errors: {:?}", bag.items());
        toks.into_iter().map(|t| t.kind).collect()
    }

    #[test]
    fn distinguishes_char_literals_from_local_labels() {
        let toks = lex_ok("'A' 'loop_start: 'a 'z' '\\n' '\\x1B'");
        assert_eq!(
            toks,
            vec![
                TokenKind::Char(b'A'),
                TokenKind::LocalRef("loop_start".into()),
                TokenKind::Colon,
                TokenKind::LocalRef("a".into()),
                TokenKind::Char(b'z'),
                TokenKind::Char(b'\n'),
                TokenKind::Char(0x1B),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn lexes_bases_separators_and_widths() {
        let toks = lex_ok("42u8 1_000u16 0xFF_00u16 0b0100_0001u8 256");
        assert_eq!(
            toks,
            vec![
                TokenKind::Int {
                    value: 42,
                    width: Some(IntWidth::U8)
                },
                TokenKind::Int {
                    value: 1000,
                    width: Some(IntWidth::U16)
                },
                TokenKind::Int {
                    value: 0xFF00,
                    width: Some(IntWidth::U16)
                },
                TokenKind::Int {
                    value: 0b0100_0001,
                    width: Some(IntWidth::U8)
                },
                TokenKind::Int {
                    value: 256,
                    width: None
                },
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn lexes_comments_and_strings() {
        let toks = lex_ok("// hi\n/* multi\nline */ \"Tulip\\0\\x21\"");
        assert_eq!(
            toks,
            vec![TokenKind::Str(b"Tulip\0!".to_vec()), TokenKind::Eof]
        );
    }
}
