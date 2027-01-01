// SPDX-License-Identifier: GPL-3.0-or-later

//! Abstract Syntax Tree definitions for Tulip.

use crate::span::{Span, Spanned};
use crate::token::IntWidth;
use crate::uxn::{Mode, Opcode};

/// A parsed `.tul` module.
#[derive(Debug, Clone)]
pub struct Module {
    pub imports: Vec<Import>,
    pub decls: Vec<TopDecl>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Import {
    pub path: String,
    pub path_span: Span,
    pub alias: Option<Spanned<String>>,
    pub span: Span,
}

/// Top-level declaration.
#[derive(Debug, Clone)]
pub enum TopDecl {
    When(TopWhenBlock),
    Assert(AssertCall),
    Const {
        is_pub: bool,
        decl: ConstDecl,
        span: Span,
    },
    Struct {
        is_pub: bool,
        decl: StructDecl,
        span: Span,
    },
    Enum {
        is_pub: bool,
        decl: EnumDecl,
        span: Span,
    },
    Device {
        is_pub: bool,
        decl: DeviceDecl,
        span: Span,
    },
    Section {
        is_pub: bool,
        decl: SectionDecl,
        span: Span,
    },
    Proc {
        is_pub: bool,
        decl: ProcDecl,
        span: Span,
    },
    InlineProc {
        is_pub: bool,
        decl: InlineProcDecl,
        span: Span,
    },
    Vector {
        is_pub: bool,
        decl: VectorDecl,
        span: Span,
    },
}

#[derive(Debug, Clone)]
pub struct TopWhenBlock {
    pub cond: Expr,
    pub then_decls: Vec<TopDecl>,
    pub else_decls: Vec<TopDecl>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ConstDecl {
    pub name: Spanned<String>,
    pub ty: TypeExpr,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct StructDecl {
    pub name: Spanned<String>,
    pub fields: Vec<StructField>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct StructField {
    pub name: Spanned<String>,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EnumDecl {
    pub name: Spanned<String>,
    pub backing: IntWidth,
    pub backing_span: Span,
    pub items: Vec<EnumItem>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EnumItem {
    pub name: Spanned<String>,
    pub value: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct DeviceDecl {
    pub name: Spanned<String>,
    pub base: Expr,
    pub fields: Vec<StructField>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SectionKind {
    Zp,
    Rom,
    Bss,
}

impl SectionKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Zp => "zp",
            Self::Rom => "rom",
            Self::Bss => "bss",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SectionDecl {
    pub kind: SectionKind,
    pub pinned_base: Option<Expr>,
    pub items: Vec<SectionItem>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct SectionItem {
    pub align: Option<Expr>,
    pub is_pub: bool,
    pub name: Spanned<String>,
    pub ty: RomTypeExpr,
    pub init: Option<RomValue>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct RomTypeExpr {
    pub base: TypeExpr,
    pub inferred_len: bool,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum RomValue {
    Str(Vec<u8>, Span),
    Embed {
        path: String,
        path_span: Span,
        span: Span,
    },
    Pstr {
        short: bool,
        bytes: Vec<u8>,
        span: Span,
    },
    Icn {
        rows: Vec<Spanned<Vec<u8>>>,
        span: Span,
    },
    Chr {
        rows: Vec<Spanned<Vec<u8>>>,
        span: Span,
    },
    Raw(RawCall),
    Expr(Expr),
    Repeat {
        value: Box<RomValue>,
        count: Expr,
        span: Span,
    },
    List {
        items: Vec<RomValue>,
        span: Span,
    },
    Struct {
        fields: Vec<RomFieldInit>,
        span: Span,
    },
}

#[derive(Debug, Clone)]
pub struct RomFieldInit {
    pub name: Spanned<String>,
    pub value: RomValue,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ProcDecl {
    pub name: Spanned<String>,
    pub sig: StackSig,
    pub body: Block,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct InlineProcDecl {
    pub name: Spanned<String>,
    pub const_params: Vec<ConstParam>,
    pub sig: StackSig,
    pub body: Block,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ConstParam {
    pub name: Spanned<String>,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct StackSig {
    pub inputs: StackSide,
    pub outputs: StackSide,
    pub span: Span,
}

#[derive(Debug, Clone, Default)]
pub struct StackSide {
    pub wst: Vec<SigItem>,
    pub rst: Vec<SigItem>,
}

#[derive(Debug, Clone)]
pub struct SigItem {
    pub name: Spanned<String>,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct VectorDecl {
    pub name: Spanned<String>,
    pub body: Block,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    LocalSection(SectionDecl),
    Const(ConstDecl),
    When {
        cond: Expr,
        then_block: Block,
        else_block: Option<Block>,
        span: Span,
    },
    LocalLabel(Spanned<String>),
    If {
        then_block: Block,
        elifs: Vec<(Block, Block)>,
        else_block: Option<Block>,
        span: Span,
    },
    Unless {
        then_block: Block,
        else_block: Option<Block>,
        span: Span,
    },
    Loop {
        body: Block,
        span: Span,
    },
    While {
        cond: Block,
        body: Block,
        span: Span,
    },
    Until {
        cond: Block,
        body: Block,
        span: Span,
    },
    Match {
        short: bool,
        arms: Vec<MatchArm>,
        span: Span,
    },
    Break(Span),
    Continue(Span),
    Return(Span),
    Call {
        target: QualIdent,
        const_args: Vec<Expr>,
        span: Span,
    },
    Tail {
        target: QualIdent,
        span: Span,
    },
    Perm(PermStmt),
    Raw(RawCall),
    Assert(AssertCall),
    Builtin(BuiltinCall),
    RawOpcode {
        op: RawOpcode,
        span: Span,
    },
    PushLit {
        lit: Literal,
        ret: bool,
        span: Span,
    },
    PushExpr {
        expr: Expr,
        ret: bool,
        span: Span,
    },
    PushConstRef {
        path: QualIdent,
        member: Option<Spanned<String>>,
        ret: bool,
        span: Span,
    },
}

#[derive(Debug, Clone)]
pub struct MatchArm {
    pub patterns: Option<Vec<Expr>>, // None for wildcard `_`
    pub body: Block,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct PermStmt {
    pub in_wst: Vec<SigItem>,
    pub in_rst: Vec<SigItem>,
    pub out_wst: Vec<Spanned<String>>,
    pub out_rst: Vec<Spanned<String>>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct RawCall {
    pub items: Vec<RawItem>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum RawItem {
    OpcodeByte(u8, Span),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub struct AssertCall {
    pub cond: Expr,
    pub message: String,
    pub msg_span: Span,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct BuiltinCall {
    pub name: Spanned<BuiltinName>,
    pub mode: Mode,
    pub args: Vec<BuiltinArg>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltinName {
    Load,
    Store,
    Elem,
    In,
    Out,
    Addr,
    Rel,
    Port,
    Sizeof,
    Len,
    Offsetof,
    Start,
    End,
    Size,
    Sft,
    Hi,
    Lo,
}

impl BuiltinName {
    pub fn from_name(s: &str) -> Option<Self> {
        Some(match s {
            "load" => Self::Load,
            "store" => Self::Store,
            "elem" => Self::Elem,
            "in" => Self::In,
            "out" => Self::Out,
            "addr" => Self::Addr,
            "rel" => Self::Rel,
            "port" => Self::Port,
            "sizeof" => Self::Sizeof,
            "len" => Self::Len,
            "offsetof" => Self::Offsetof,
            "start" => Self::Start,
            "end" => Self::End,
            "size" => Self::Size,
            "sft" => Self::Sft,
            "hi" => Self::Hi,
            "lo" => Self::Lo,
            _ => return None,
        })
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Load => "load",
            Self::Store => "store",
            Self::Elem => "elem",
            Self::In => "in",
            Self::Out => "out",
            Self::Addr => "addr",
            Self::Rel => "rel",
            Self::Port => "port",
            Self::Sizeof => "sizeof",
            Self::Len => "len",
            Self::Offsetof => "offsetof",
            Self::Start => "start",
            Self::End => "end",
            Self::Size => "size",
            Self::Sft => "sft",
            Self::Hi => "hi",
            Self::Lo => "lo",
        }
    }

    pub const fn is_value_builtin(self) -> bool {
        !matches!(
            self,
            Self::Load | Self::Store | Self::Elem | Self::In | Self::Out
        )
    }
}

#[derive(Debug, Clone)]
pub enum BuiltinArg {
    Section(SectionKind, Span),
    LocalRef(String, Span),
    SlotPath(SlotPath),
    Type(TypeExpr),
    Expr(Expr),
    Str(Vec<u8>, Span),
}

#[derive(Debug, Clone)]
pub enum RawOpcode {
    Brk,
    Stack { op: Opcode, mode: Mode },
    ImmBranch { kind: ImmBranchKind, target: ImmBranchTarget },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImmBranchKind {
    Jci,
    Jmi,
    Jsi,
}

impl ImmBranchKind {
    pub const fn opcode_byte(self) -> u8 {
        match self {
            Self::Jci => crate::uxn::imm::JCI,
            Self::Jmi => crate::uxn::imm::JMI,
            Self::Jsi => crate::uxn::imm::JSI,
        }
    }

    pub const fn mnemonic(self) -> &'static str {
        match self {
            Self::Jci => "jci",
            Self::Jmi => "jmi",
            Self::Jsi => "jsi",
        }
    }
}

#[derive(Debug, Clone)]
pub enum ImmBranchTarget {
    Label(Spanned<String>),
    Symbol(QualIdent),
    Immediate(Expr),
}

/// Optional `module_alias::` (or `self::`) qualified identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualIdent {
    pub qualifier: Option<Spanned<String>>, // "self" or module alias
    pub name: Spanned<String>,
    pub span: Span,
}

impl QualIdent {
    pub fn simple(name: Spanned<String>) -> Self {
        let span = name.span;
        Self {
            qualifier: None,
            name,
            span,
        }
    }

    pub fn is_simple(&self) -> bool {
        self.qualifier.is_none()
    }
}

#[derive(Debug, Clone)]
pub enum TypeExpr {
    Int(IntWidth, Span),
    Named(QualIdent),
    Array {
        elem: Box<TypeExpr>,
        len: Expr,
        span: Span,
    },
}

impl TypeExpr {
    pub fn span(&self) -> Span {
        match self {
            Self::Int(_, s) => *s,
            Self::Named(q) => q.span,
            Self::Array { span, .. } => *span,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SlotPath {
    pub root: QualIdent,
    pub steps: Vec<PathStep>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum PathStep {
    Field(Spanned<String>),
    Index(Expr),
    Hole(Span), // `[_]` for `@elem`
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Literal {
    Int { value: u64, width: Option<IntWidth> },
    Char(u8),
}

#[derive(Debug, Clone)]
pub enum Expr {
    Lit {
        lit: Literal,
        span: Span,
    },
    Builtin(Box<BuiltinCall>),
    Ref {
        path: QualIdent,
        member: Option<Spanned<String>>,
        span: Span,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
        span: Span,
    },
    Cast {
        expr: Box<Expr>,
        target: IntWidth,
        span: Span,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
        span: Span,
    },
}

impl Expr {
    pub fn span(&self) -> Span {
        match self {
            Self::Lit { span, .. }
            | Self::Ref { span, .. }
            | Self::Unary { span, .. }
            | Self::Cast { span, .. }
            | Self::Binary { span, .. } => *span,
            Self::Builtin(b) => b.span,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    BitNot,
    LogNot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Mul,
    Div,
    Mod,
    Add,
    Sub,
    Shl,
    Shr,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Eq,
    Neq,
    BitAnd,
    BitXor,
    BitOr,
    LogAnd,
    LogOr,
}
