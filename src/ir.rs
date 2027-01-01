// SPDX-License-Identifier: GPL-3.0-or-later

//! Flat lowered IR items, fixups, and peephole audit records.

use crate::ast::{AssertCall, ImmBranchKind};
use crate::model::{BoundExpr, ProcId, SlotId, VectorId};
use crate::span::Span;
use crate::token::IntWidth;
use crate::uxn::{Mode, Opcode};

/// Internal synthetic label ID within a single lowered code block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LabelId(pub u32);

/// Target of a branch or relative/absolute fixup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IrTarget {
    LocalLabel(LabelId),
    Proc(ProcId),
    Vector(VectorId),
    Slot(SlotId, u16), // slot + constant byte offset
}

/// An atomic item inside a lowered procedure or vector.
#[derive(Debug, Clone)]
pub enum IrItem {
    /// Zero-byte label anchor. `user_visible` is `true` for user-written `'label:` markers
    /// (which inhibit peepholes across them).
    Label {
        id: LabelId,
        sym_name: Option<String>,
        user_visible: bool,
    },
    /// Raw single byte (e.g., from `@raw`).
    Byte(u8),
    /// Standard 1-byte Uxn opcode with mode flags (including `brk`).
    Opcode {
        op: Opcode,
        mode: Mode,
        span: Span,
    },
    /// 2-byte `LIT <val>` / `LITr <val>` or 3-byte `LIT2 <val>` / `LIT2r <val>` from a deferred expression.
    PushExpr {
        expr: BoundExpr,
        width: IntWidth,
        ret: bool,
        span: Span,
    },
    /// 2-byte `LIT <u8>` / `LITr <u8>` or 3-byte `LIT2 <u16>` / `LIT2r <u16>` with a known literal.
    PushBytes {
        bytes: Vec<u8>, // len 1 or 2
        ret: bool,
    },
    /// 2-byte `LIT <zp_addr>` / `LITr <zp_addr>` for zero-page `@load`/`@store`.
    PushZpAddr {
        slot: SlotId,
        offset: u16,
        ret: bool,
        span: Span,
    },
    /// 2-byte `LIT <off>` / `LITr <off>` for `@rel(sym)` (base = addr_after_LIT + 1).
    PushRel8 {
        target: IrTarget,
        ret: bool,
        span: Span,
    },
    /// 3-byte `LIT2 <off>` / `LIT2r <off>` for `@rel.2(sym)` (base = addr_after_LIT2).
    PushRel16 {
        target: IrTarget,
        ret: bool,
        span: Span,
    },
    /// 1-byte raw `@rel(sym)` inside `@raw(...)` (base = addr_after_byte).
    RawRel8 {
        target: IrTarget,
        span: Span,
    },
    /// 2-byte raw `@rel.2(sym)` inside `@raw(...)` (base = addr_after_operand).
    RawRel16 {
        target: IrTarget,
        span: Span,
    },
    /// 3-byte `LIT2 <addr>` / `LIT2r <addr>` for `@addr(sym)`.
    PushAddr {
        target: IrTarget,
        ret: bool,
        span: Span,
    },
    /// 3-byte immediate branch (`jci`, `jmi`, `jsi`) to a symbolic target.
    ImmBranch {
        kind: ImmBranchKind,
        target: IrTarget,
        span: Span,
    },
    /// 3-byte immediate branch (`jci`, `jmi`, `jsi`) with an explicit `u16` displacement expression.
    ImmBranchRaw {
        kind: ImmBranchKind,
        expr: BoundExpr,
        span: Span,
    },
    /// Deferred raw bytes emitted from `@raw(...)` expression items.
    RawExpr {
        expr: BoundExpr,
        span: Span,
    },
    /// Pass-2 assertion anchored inside a code block (zero bytes).
    Assert {
        bound_env: Box<BoundExpr>,
        assert: AssertCall,
    },
}

impl IrItem {
    /// Fixed byte size of this item in the emitted ROM, or `None` if an expression
    /// has an unknown width until evaluation (only `RawExpr`).
    pub fn fixed_size(&self) -> Option<usize> {
        Some(match self {
            Self::Label { .. } | Self::Assert { .. } => 0,
            Self::Byte(_) | Self::Opcode { .. } => 1,
            Self::PushBytes { bytes, .. } => 1 + bytes.len(),
            Self::PushExpr { width, .. } => 1 + width.byte_size(),
            Self::PushZpAddr { .. } | Self::PushRel8 { .. } => 2,
            Self::PushRel16 { .. } | Self::PushAddr { .. } => 3,
            Self::RawRel8 { .. } => 1,
            Self::RawRel16 { .. } => 2,
            Self::ImmBranch { .. } | Self::ImmBranchRaw { .. } => 3,
            Self::RawExpr { .. } => return None,
        })
    }
}

/// What top-level code entity owns a [`CodeBlockIr`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeOwner {
    Proc(ProcId),
    Vector(VectorId),
}

/// All lowered IR items and referenced symbols for a single `proc` or `vector`.
#[derive(Debug, Clone)]
pub struct CodeBlockIr {
    pub owner: CodeOwner,
    pub sym_name: String,
    pub items: Vec<IrItem>,
    pub referenced_procs: Vec<ProcId>,
    pub referenced_vectors: Vec<VectorId>,
    pub referenced_slots: Vec<SlotId>,
    pub is_reset: bool,
    pub span: Span,
}

/// Audit record emitted for `--explain-peephole`.
#[derive(Debug, Clone)]
pub struct PeepholeEvent {
    pub span: Span,
    pub kind: &'static str,
    pub detail: String,
}
