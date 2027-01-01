// SPDX-License-Identifier: GPL-3.0-or-later

//! Source code formatter for Tulip (`.tul`) files.
//!
//! Validates input with the lexer and parser before formatting so invalid files
//! are never overwritten. Preserves all comments, literals, number bases, and
//! line structure while normalizing indentation, blank lines, and token spacing.

use std::fs;
use std::io;
use std::path::Path;

use crate::cli::FmtArgs;
use crate::diag::{Diagnostic, DiagnosticBag, WarningPolicy};
use crate::lexer::lex;
use crate::parser::parse_module;
use crate::source::SourceMap;

const INDENT_WIDTH: usize = 4;

/// Format a valid Tulip source string into canonical form.
///
/// The transformation is idempotent: `format_source(&format_source(s)) == format_source(s)`.
pub fn format_source(source: &str) -> String {
    let mut out_lines: Vec<String> = Vec::new();
    let mut brace_depth: usize = 0;
    let mut in_block_comment = false;
    let mut prev_blank = false;

    for raw_line in source.lines() {
        let trimmed_end = raw_line.trim_end();
        if in_block_comment {
            // Preserve block-comment continuation lines with only trailing space stripped.
            if let Some(end_idx) = find_block_comment_end(trimmed_end) {
                in_block_comment = false;
                let rest = &trimmed_end[end_idx + 2..];
                let (opens, closes) = count_delims(rest, &mut in_block_comment);
                brace_depth = brace_depth.saturating_add(opens).saturating_sub(closes);
            }
            out_lines.push(trimmed_end.to_string());
            prev_blank = false;
            continue;
        }

        let trimmed = trimmed_end.trim();
        if trimmed.is_empty() {
            if !out_lines.is_empty() && !prev_blank {
                out_lines.push(String::new());
                prev_blank = true;
            }
            continue;
        }
        prev_blank = false;

        // Dedent lines beginning with one or more closing braces/brackets/parens.
        let leading_closes = trimmed
            .bytes()
            .take_while(|&b| matches!(b, b'}' | b']' | b')'))
            .count();
        let line_indent = brace_depth.saturating_sub(leading_closes);

        let formatted_body = format_line(trimmed, &mut in_block_comment);
        let mut line = String::with_capacity(line_indent * INDENT_WIDTH + formatted_body.len());
        for _ in 0..(line_indent * INDENT_WIDTH) {
            line.push(' ');
        }
        line.push_str(&formatted_body);
        out_lines.push(line);

        // Update running delimiter depth across non-comment, non-string code.
        let mut tmp_comment = false;
        let (opens, closes) = count_delims(trimmed, &mut tmp_comment);
        brace_depth = brace_depth.saturating_add(opens).saturating_sub(closes);
    }

    while out_lines.last().is_some_and(|l| l.is_empty()) {
        out_lines.pop();
    }

    if out_lines.is_empty() {
        String::new()
    } else {
        let mut result = out_lines.join("\n");
        result.push('\n');
        result
    }
}

/// Execute `tulip fmt` on all requested input files.
pub fn run_fmt(args: &FmtArgs, color: bool) -> bool {
    let mut ok = true;

    for path in &args.inputs {
        if !format_file(path, args.check, args.quiet, color) {
            ok = false;
        }
    }

    ok
}

fn format_file(path: &Path, check: bool, quiet: bool, color: bool) -> bool {
    let mut sources = SourceMap::new();
    let file_id = match sources.load_file(path) {
        Ok(id) => id,
        Err(err) => {
            if !quiet {
                eprint!(
                    "{}",
                    Diagnostic::error(format!("failed to read '{}': {err}", path.display()))
                        .render_plain(color)
                );
            }
            return false;
        }
    };

    let original = sources.get(file_id).text.clone();
    let mut diags = DiagnosticBag::new(WarningPolicy::default());
    let tokens = lex(file_id, &original, &mut diags);
    let _ = parse_module(&tokens, &mut diags);

    if diags.has_errors() {
        if !quiet {
            let mut stderr = io::stderr().lock();
            let _ = diags.write_all(&mut sources, color, &mut stderr);
        }
        return false;
    }

    let formatted = format_source(&original);
    if formatted == original {
        return true;
    }

    if check {
        if !quiet {
            eprintln!("unformatted: {}", path.display());
        }
        return false;
    }

    if let Err(err) = fs::write(path, formatted) {
        if !quiet {
            eprint!(
                "{}",
                Diagnostic::error(format!("failed to write '{}': {err}", path.display()))
                    .render_plain(color)
            );
        }
        return false;
    }

    true
}

fn find_block_comment_end(line: &str) -> Option<usize> {
    line.find("*/")
}

fn count_delims(line: &str, in_block_comment: &mut bool) -> (usize, usize) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut opens = 0usize;
    let mut closes = 0usize;

    while i < bytes.len() {
        if *in_block_comment {
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                *in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        match bytes[i] {
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => break,
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                *in_block_comment = true;
                i += 2;
            }
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
            }
            b'\'' => {
                // Character literal `'x'` or `'\n'` vs local label `'lbl`.
                if i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                    i += 2;
                    while i < bytes.len() && bytes[i] != b'\'' {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                } else if i + 2 < bytes.len() && bytes[i + 2] == b'\'' {
                    i += 3;
                } else {
                    i += 1;
                }
            }
            b'{' | b'[' | b'(' => {
                opens += 1;
                i += 1;
            }
            b'}' | b']' | b')' => {
                closes += 1;
                i += 1;
            }
            _ => i += 1,
        }
    }

    (opens, closes)
}

/// Normalize spacing between tokens on a single trimmed line while keeping
/// strings, char literals, local labels, and comments untouched.
fn format_line(line: &str, in_block_comment: &mut bool) -> String {
    let bytes = line.as_bytes();
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment runs to end of line.
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            parts.push(line[i..].trim_end().to_string());
            break;
        }
        // Block comment.
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            let mut closed = false;
            while i + 1 < bytes.len() {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                *in_block_comment = true;
                i = bytes.len();
            }
            parts.push(line[start..i].to_string());
            continue;
        }
        // String literal.
        if bytes[i] == b'"' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            parts.push(line[start..i].to_string());
            continue;
        }
        // Char literal or local label.
        if bytes[i] == b'\'' {
            let start = i;
            i += 1;
            if i < bytes.len() && bytes[i] == b'\\' {
                i += 1;
                while i < bytes.len() && bytes[i] != b'\'' {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            } else if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                i += 2;
            } else {
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_')
                {
                    i += 1;
                }
            }
            parts.push(line[start..i].to_string());
            continue;
        }
        // Identifiers and numeric literals (keeping `.r`/`.2k` attached only via spacing rule).
        if bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            parts.push(line[start..i].to_string());
            continue;
        }
        // Two-character operators and punctuation (ASCII only so byte slice is always valid).
        if i + 1 < bytes.len() && bytes[i].is_ascii() && bytes[i + 1].is_ascii() {
            let two = &line[i..i + 2];
            if matches!(
                two,
                "::" | "->" | "=>" | "==" | "!=" | "<=" | ">=" | "<<" | ">>" | "&&" | "||"
            ) {
                parts.push(two.to_string());
                i += 2;
                continue;
            }
        }
        // Single-character token (advance by full UTF-8 char).
        let ch = line[i..].chars().next().unwrap();
        let len = ch.len_utf8();
        parts.push(line[i..i + len].to_string());
        i += len;
    }

    let mut out = String::new();
    let is_decl_pin_line = matches!(
        parts.first().map(String::as_str),
        Some("device" | "zp" | "bss")
    ) || (parts.first().map(String::as_str) == Some("pub")
        && matches!(
            parts.get(1).map(String::as_str),
            Some("device" | "zp" | "bss")
        ));
    for (idx, tok) in parts.iter().enumerate() {
        if idx > 0 {
            let prev = parts[idx - 1].as_str();
            if needs_space(prev, tok.as_str(), is_decl_pin_line) {
                out.push(' ');
            }
        }
        out.push_str(tok);
    }
    out
}

fn needs_space(prev: &str, cur: &str, is_decl_pin_line: bool) -> bool {
    if cur.starts_with("//") || cur.starts_with("/*") {
        return true;
    }
    if prev.starts_with("/*") {
        return true;
    }
    // No space around `::` or `.`, and keep `@builtin` tight except in `@ ADDR` headers.
    if prev == "::" || cur == "::" || prev == "." || cur == "." {
        return false;
    }
    if prev == "@" {
        return is_decl_pin_line && !matches!(cur, "align");
    }
    // Tight before `,`, `;`, `:`, `)`, `]`.
    if matches!(cur, "," | ";" | ":" | ")" | "]") {
        return false;
    }
    // Tight after `(`, `[`, and unary `~`/`!` when followed by an operand (not an operator).
    if matches!(prev, "(" | "[") {
        return false;
    }
    if matches!(prev, "~" | "!")
        && cur
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'(' | b'@' | b'\''))
    {
        return false;
    }
    // Tight between identifiers/builtins and `(` or `[`, except after keywords
    // like `perm` or literals like `0x01u8 (1u8 + 2u8)`.
    if cur == "(" && (is_callable_word(prev) || prev == "]") {
        return false;
    }
    if cur == "[" && is_callable_word(prev) {
        return false;
    }
    true
}

fn is_callable_word(s: &str) -> bool {
    let is_ident = s
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_');
    is_ident
        && !matches!(
            s,
            "perm"
                | "if"
                | "elif"
                | "else"
                | "unless"
                | "while"
                | "until"
                | "when"
                | "return"
                | "call"
                | "tail"
                | "match"
                | "and"
                | "ora"
                | "eor"
                | "add"
                | "sub"
                | "mul"
                | "div"
                | "equ"
                | "neq"
                | "gth"
                | "lth"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_indentation_spacing_and_blank_lines() {
        let input = "\n\n\ndevice  System@0x00{\nvector:u16,\n_pad:[u8;13],\nstate:u8,\n}\n\n\nvector   reset{\n0x80u8   @out( System.state )\n}\n\n";
        let expected = "\
device System @ 0x00 {
    vector: u16,
    _pad: [u8; 13],
    state: u8,
}

vector reset {
    0x80u8 @out(System.state)
}
";
        let once = format_source(input);
        assert_eq!(once, expected);
        assert_eq!(format_source(&once), once, "formatter must be idempotent");
    }

    #[test]
    fn preserves_comments_strings_and_labels() {
        let input = "// header\nvector reset {\n'loop:\n    \"a = b { c }\" pop // keep me\n    jmi 'loop\n}\n";
        let once = format_source(input);
        assert!(once.contains("// header"));
        assert!(once.contains("\"a = b { c }\""));
        assert!(once.contains("// keep me"));
        assert!(once.contains("'loop:"));
        assert_eq!(format_source(&once), once);
    }
}
