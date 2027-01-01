// SPDX-License-Identifier: GPL-3.0-or-later

//! Token types and keyword classification for Tulip source files.

use crate::span::Span;

/// A single lexed token with its source [`Span`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

impl Token {
    pub const fn new(kind: TokenKind, span: Span) -> Self {
        Self { kind, span }
    }
}

/// Explicit width suffix on a numeric literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntWidth {
    U8,
    U16,
}

impl IntWidth {
    pub const fn byte_size(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::U16 => 2,
        }
    }

    pub const fn max_value(self) -> u64 {
        match self {
            Self::U8 => 0xFF,
            Self::U16 => 0xFFFF,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::U8 => "u8",
            Self::U16 => "u16",
        }
    }
}

/// Lexical token kinds produced by [`crate::lexer::Lexer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    // Identifiers & labels
    Ident(String),
    LocalRef(String),

    // Literals
    Int { value: u64, width: Option<IntWidth> },
    Char(u8),
    Str(Vec<u8>),

    // Keywords
    As,
    Break,
    Bss,
    Call,
    Const,
    Continue,
    Device,
    Elif,
    Else,
    Enum,
    If,
    Import,
    Inline,
    Loop,
    Match,
    Perm,
    Proc,
    Pub,
    Return,
    Rom,
    SelfKw,
    Struct,
    Tail,
    U8,
    U16,
    Unless,
    Until,
    Vector,
    When,
    While,
    Zp,

    // Delimiters & punctuation
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Semicolon,
    Colon,
    ColonColon,
    Dot,
    At,
    Arrow,
    FatArrow,

    // Operators
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Tilde,
    Bang,
    Eq,
    EqEq,
    BangEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Shl,
    Shr,
    Amp,
    AmpAmp,
    Pipe,
    PipePipe,
    Caret,

    Eof,
}

impl TokenKind {
    /// Map a reserved keyword string to its token kind, if any.
    pub fn keyword(s: &str) -> Option<Self> {
        Some(match s {
            "as" => Self::As,
            "break" => Self::Break,
            "bss" => Self::Bss,
            "call" => Self::Call,
            "const" => Self::Const,
            "continue" => Self::Continue,
            "device" => Self::Device,
            "elif" => Self::Elif,
            "else" => Self::Else,
            "enum" => Self::Enum,
            "if" => Self::If,
            "import" => Self::Import,
            "inline" => Self::Inline,
            "loop" => Self::Loop,
            "match" => Self::Match,
            "perm" => Self::Perm,
            "proc" => Self::Proc,
            "pub" => Self::Pub,
            "return" => Self::Return,
            "rom" => Self::Rom,
            "self" => Self::SelfKw,
            "struct" => Self::Struct,
            "tail" => Self::Tail,
            "u8" => Self::U8,
            "u16" => Self::U16,
            "unless" => Self::Unless,
            "until" => Self::Until,
            "vector" => Self::Vector,
            "when" => Self::When,
            "while" => Self::While,
            "zp" => Self::Zp,
            _ => return None,
        })
    }

    /// Short human-readable description used in parser diagnostics.
    pub fn describe(&self) -> &'static str {
        match self {
            Self::Ident(_) => "identifier",
            Self::LocalRef(_) => "local label",
            Self::Int { .. } => "integer literal",
            Self::Char(_) => "character literal",
            Self::Str(_) => "string literal",
            Self::As => "'as'",
            Self::Break => "'break'",
            Self::Bss => "'bss'",
            Self::Call => "'call'",
            Self::Const => "'const'",
            Self::Continue => "'continue'",
            Self::Device => "'device'",
            Self::Elif => "'elif'",
            Self::Else => "'else'",
            Self::Enum => "'enum'",
            Self::If => "'if'",
            Self::Import => "'import'",
            Self::Inline => "'inline'",
            Self::Loop => "'loop'",
            Self::Match => "'match'",
            Self::Perm => "'perm'",
            Self::Proc => "'proc'",
            Self::Pub => "'pub'",
            Self::Return => "'return'",
            Self::Rom => "'rom'",
            Self::SelfKw => "'self'",
            Self::Struct => "'struct'",
            Self::Tail => "'tail'",
            Self::U8 => "'u8'",
            Self::U16 => "'u16'",
            Self::Unless => "'unless'",
            Self::Until => "'until'",
            Self::Vector => "'vector'",
            Self::When => "'when'",
            Self::While => "'while'",
            Self::Zp => "'zp'",
            Self::LParen => "'('",
            Self::RParen => "')'",
            Self::LBracket => "'['",
            Self::RBracket => "']'",
            Self::LBrace => "'{'",
            Self::RBrace => "'}'",
            Self::Comma => "','",
            Self::Semicolon => "';'",
            Self::Colon => "':'",
            Self::ColonColon => "'::'",
            Self::Dot => "'.'",
            Self::At => "'@'",
            Self::Arrow => "'->'",
            Self::FatArrow => "'=>'",
            Self::Plus => "'+'",
            Self::Minus => "'-'",
            Self::Star => "'*'",
            Self::Slash => "'/'",
            Self::Percent => "'%'",
            Self::Tilde => "'~'",
            Self::Bang => "'!'",
            Self::Eq => "'='",
            Self::EqEq => "'=='",
            Self::BangEq => "'!='",
            Self::Lt => "'<'",
            Self::LtEq => "'<='",
            Self::Gt => "'>'",
            Self::GtEq => "'>='",
            Self::Shl => "'<<'",
            Self::Shr => "'>>'",
            Self::Amp => "'&'",
            Self::AmpAmp => "'&&'",
            Self::Pipe => "'|'",
            Self::PipePipe => "'||'",
            Self::Caret => "'^'",
            Self::Eof => "end of file",
        }
    }
}
