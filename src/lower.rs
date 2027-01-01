// SPDX-License-Identifier: GPL-3.0-or-later

//! Pass 2 lowering: hygienic `inline proc` expansion, statement `when` pruning,
//! `perm` solving, structured control-flow lowering, and build-time peepholes.

use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::const_eval;
use crate::diag::{Diagnostic, DiagnosticBag};
use crate::ir::{CodeBlockIr, CodeOwner, IrItem, IrTarget, LabelId, PeepholeEvent};
use crate::model::*;
use crate::pass1;
use crate::perm::{self, PermQuery};
use crate::source::SourceMap;
use crate::span::Span;
use crate::token::IntWidth;
use crate::uxn::{Mode, Opcode};

/// Lower all procedures and vectors in `program` into flat [`CodeBlockIr`] units.
pub fn lower_program(
    program: &mut Program,
    sources: &SourceMap,
    opt_epilogue: bool,
    diags: &mut DiagnosticBag,
) -> (Vec<CodeBlockIr>, Vec<PeepholeEvent>) {
    let mut blocks = Vec::new();
    let mut peepholes = Vec::new();

    let proc_count = program.procs.len();
    for i in 0..proc_count {
        let info = program.procs[i].clone();
        let mut ctx = LowerCtx::new(
            program,
            sources,
            diags,
            &mut peepholes,
            info.sym_name.clone(),
            false,
            opt_epilogue,
        );
        ctx.lower_root_block(info.module, &info.body);
        ctx.append_epilogue(info.span);
        let ir = ctx.finish(CodeOwner::Proc(info.id), info.sym_name, false, info.span);
        blocks.push(ir);
    }

    let vec_count = program.vectors.len();
    for i in 0..vec_count {
        let info = program.vectors[i].clone();
        let mut ctx = LowerCtx::new(
            program,
            sources,
            diags,
            &mut peepholes,
            info.sym_name.clone(),
            true,
            opt_epilogue,
        );
        ctx.lower_root_block(info.module, &info.body);
        ctx.append_epilogue(info.span);
        let ir = ctx.finish(
            CodeOwner::Vector(info.id),
            info.sym_name,
            info.is_reset,
            info.span,
        );
        blocks.push(ir);
    }

    (blocks, peepholes)
}

#[derive(Debug, Clone)]
struct Scope {
    module: ModuleId,
    label_prefix: String,
    labels: HashMap<String, LabelId>,
    local_slots: HashMap<String, SlotId>,
    local_consts: HashMap<String, ConstVal>,
    const_params: HashMap<String, BoundExpr>,
}

#[derive(Debug, Clone, Copy)]
struct LoopTargets {
    start: LabelId,
    end: LabelId,
}

struct LowerCtx<'a> {
    program: &'a mut Program,
    sources: &'a SourceMap,
    diags: &'a mut DiagnosticBag,
    peepholes: &'a mut Vec<PeepholeEvent>,
    owner_sym: String,
    is_vector: bool,
    opt_epilogue: bool,
    items: Vec<IrItem>,
    next_label: u32,
    next_inline_site: u32,
    inline_stack: Vec<InlineProcId>,
    loops: Vec<LoopTargets>,
    ref_procs: Vec<ProcId>,
    ref_vectors: Vec<VectorId>,
    ref_slots: Vec<SlotId>,
    /// Tracks whether the most recent lowered statement was an unconditional exit
    /// (`return`, `tail`, `brk`, or `jmi`) with no following label.
    ends_unconditionally: bool,
}

impl<'a> LowerCtx<'a> {
    fn new(
        program: &'a mut Program,
        sources: &'a SourceMap,
        diags: &'a mut DiagnosticBag,
        peepholes: &'a mut Vec<PeepholeEvent>,
        owner_sym: String,
        is_vector: bool,
        opt_epilogue: bool,
    ) -> Self {
        Self {
            program,
            sources,
            diags,
            peepholes,
            owner_sym,
            is_vector,
            opt_epilogue,
            items: Vec::new(),
            next_label: 0,
            next_inline_site: 0,
            inline_stack: Vec::new(),
            loops: Vec::new(),
            ref_procs: Vec::new(),
            ref_vectors: Vec::new(),
            ref_slots: Vec::new(),
            ends_unconditionally: false,
        }
    }

    fn finish(
        self,
        owner: CodeOwner,
        sym_name: String,
        is_reset: bool,
        span: Span,
    ) -> CodeBlockIr {
        CodeBlockIr {
            owner,
            sym_name,
            items: self.items,
            referenced_procs: self.ref_procs,
            referenced_vectors: self.ref_vectors,
            referenced_slots: self.ref_slots,
            is_reset,
            span,
        }
    }

    fn fresh_label(&mut self) -> LabelId {
        let id = LabelId(self.next_label);
        self.next_label += 1;
        id
    }

    fn emit_label(&mut self, id: LabelId, sym_name: Option<String>, user_visible: bool) {
        self.items.push(IrItem::Label {
            id,
            sym_name,
            user_visible,
        });
        if user_visible {
            self.ends_unconditionally = false;
        }
    }

    fn emit_op(&mut self, op: Opcode, mode: Mode, span: Span) {
        self.items.push(IrItem::Opcode { op, mode, span });
        self.ends_unconditionally = matches!(op, Opcode::Brk);
    }

    fn emit_branch(&mut self, kind: ImmBranchKind, target: IrTarget, span: Span) {
        self.items.push(IrItem::ImmBranch { kind, target, span });
        self.ends_unconditionally = matches!(kind, ImmBranchKind::Jmi);
    }

    fn emit_return_instr(&mut self, span: Span) {
        if self.is_vector {
            self.emit_op(Opcode::Brk, Mode::NONE, span);
        } else {
            self.emit_op(
                Opcode::Jmp,
                Mode {
                    short: true,
                    keep: false,
                    ret: true,
                },
                span,
            );
            self.ends_unconditionally = true;
        }
    }

    fn append_epilogue(&mut self, span: Span) {
        if self.opt_epilogue && self.ends_unconditionally {
            self.peepholes.push(PeepholeEvent {
                span,
                kind: "opt-epilogue",
                detail: format!(
                    "elided unreachable trailing {} in {}",
                    if self.is_vector { "brk" } else { "jmp.2r" },
                    self.owner_sym
                ),
            });
            return;
        }
        self.emit_return_instr(span);
    }

    fn lower_root_block(&mut self, module: ModuleId, block: &Block) {
        let mut scope = Scope {
            module,
            label_prefix: String::new(),
            labels: HashMap::new(),
            local_slots: HashMap::new(),
            local_consts: HashMap::new(),
            const_params: HashMap::new(),
        };
        // Pre-scan proc-wide declarations (labels, local slots, local consts)
        // respecting active `when` branches.
        self.prescan_scope_decls(block, &mut scope);
        self.lower_stmts(&block.stmts, &mut scope);
    }

    fn prescan_scope_decls(&mut self, block: &Block, scope: &mut Scope) {
        let mut seen_labels: HashSet<String> = HashSet::new();
        let mut stmts_queue: Vec<&Stmt> = block.stmts.iter().collect();

        while let Some(stmt) = stmts_queue.first().copied() {
            stmts_queue.remove(0);
            match stmt {
                Stmt::When {
                    cond,
                    then_block,
                    else_block,
                    ..
                } => {
                    if let Some(val) = const_eval::eval_pure(cond, &self.program.defines, self.diags) {
                        if val.value != 0 {
                            for s in then_block.stmts.iter().rev() {
                                stmts_queue.insert(0, s);
                            }
                        } else if let Some(eb) = else_block {
                            for s in eb.stmts.iter().rev() {
                                stmts_queue.insert(0, s);
                            }
                        }
                    }
                }
                Stmt::LocalLabel(lbl) => {
                    if !seen_labels.insert(lbl.node.clone()) {
                        self.diags.push(
                            Diagnostic::error(format!("duplicate local label '{}'", lbl.node))
                                .with_code("E0401")
                                .with_label(lbl.span, "redefined in same scope"),
                        );
                        continue;
                    }
                    let id = self.fresh_label();
                    scope.labels.insert(lbl.node.clone(), id);
                }
                Stmt::LocalSection(sec) => {
                    self.register_local_section(sec, scope);
                }
                Stmt::Const(c) => {
                    if scope.local_consts.contains_key(&c.name.node) {
                        self.diags.push(
                            Diagnostic::error(format!("duplicate local const '{}'", c.name.node))
                                .with_code("E0402")
                                .with_label(c.name.span, "redefined in same scope"),
                        );
                        continue;
                    }
                    let ty_info = self.resolve_type_in_scope(&c.ty, scope);
                    let Some(width) = ty_info.and_then(|t| t.scalar_width()) else {
                        self.diags.push(
                            Diagnostic::error("local `const` type must be scalar (`u8`, `u16`, or `enum`)")
                                .with_code("E0313")
                                .with_label(c.ty.span(), "non-scalar type"),
                        );
                        continue;
                    };
                    let bound = self.make_bound(scope, c.value.clone(), Some(width));
                    if let Some(cv) = const_eval::eval_expr(self.program, &bound, None, self.diags)
                        && let Some(checked) = const_eval::coerce_to_width(cv, width, c.value.span(), self.diags)
                    {
                        scope.local_consts.insert(c.name.node.clone(), checked);
                    }
                }
                Stmt::If {
                    then_block,
                    elifs,
                    else_block,
                    ..
                } => {
                    for s in then_block.stmts.iter().rev() {
                        stmts_queue.insert(0, s);
                    }
                    for (cond, body) in elifs {
                        for s in cond.stmts.iter().rev() {
                            stmts_queue.insert(0, s);
                        }
                        for s in body.stmts.iter().rev() {
                            stmts_queue.insert(0, s);
                        }
                    }
                    if let Some(eb) = else_block {
                        for s in eb.stmts.iter().rev() {
                            stmts_queue.insert(0, s);
                        }
                    }
                }
                Stmt::Unless {
                    then_block,
                    else_block,
                    ..
                } => {
                    for s in then_block.stmts.iter().rev() {
                        stmts_queue.insert(0, s);
                    }
                    if let Some(eb) = else_block {
                        for s in eb.stmts.iter().rev() {
                            stmts_queue.insert(0, s);
                        }
                    }
                }
                Stmt::Loop { body, .. } => {
                    for s in body.stmts.iter().rev() {
                        stmts_queue.insert(0, s);
                    }
                }
                Stmt::While { cond, body, .. } | Stmt::Until { cond, body, .. } => {
                    for s in cond.stmts.iter().rev() {
                        stmts_queue.insert(0, s);
                    }
                    for s in body.stmts.iter().rev() {
                        stmts_queue.insert(0, s);
                    }
                }
                Stmt::Match { arms, .. } => {
                    for arm in arms {
                        for s in arm.body.stmts.iter().rev() {
                            stmts_queue.insert(0, s);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn register_local_section(&mut self, sec: &SectionDecl, scope: &mut Scope) {
        for item in &sec.items {
            if scope.local_slots.contains_key(&item.name.node) {
                self.diags.push(
                    Diagnostic::error(format!("duplicate local slot '{}'", item.name.node))
                        .with_code("E0403")
                        .with_label(item.name.span, "redefined in same scope"),
                );
                continue;
            }
            let align = if let Some(ae) = &item.align {
                let bound = self.make_bound(scope, ae.clone(), None);
                match const_eval::eval_expr(self.program, &bound, None, self.diags) {
                    Some(v) if v.value > 0 && (v.value as u64).is_power_of_two() && v.value <= 0x8000 => {
                        v.value as usize
                    }
                    Some(v) => {
                        self.diags.push(
                            Diagnostic::error(format!("`@align({})` must be a positive power of two", v.value))
                                .with_code("E0330")
                                .with_label(ae.span(), "invalid alignment"),
                        );
                        1
                    }
                    None => 1,
                }
            } else {
                1
            };

            let (ty, rom_init) = if item.ty.inferred_len {
                let Some(elem_ty) = self.resolve_type_in_scope(&item.ty.base, scope) else {
                    continue;
                };
                let Some(init) = &item.init else {
                    continue;
                };
                let (atoms, len) = self.lower_local_rom_inferred(&elem_ty, init, scope);
                (
                    TypeInfo::Array {
                        elem: Box::new(elem_ty),
                        len: len.max(1),
                    },
                    Some(atoms),
                )
            } else {
                let Some(ty) = self.resolve_type_in_scope(&item.ty.base, scope) else {
                    continue;
                };
                let init = item
                    .init
                    .as_ref()
                    .map(|val| self.lower_local_rom(&ty, val, scope));
                (ty, init)
            };

            let size = ty.byte_size(&self.program.structs);
            let id = SlotId(self.program.slots.len() as u32);
            let sym_name = format!(
                "{}::{}{}",
                self.owner_sym, scope.label_prefix, item.name.node
            );
            self.program.slots.push(SlotInfo {
                id,
                module: scope.module,
                section: sec.kind,
                pinned_group: None,
                sym_name,
                name: item.name.node.clone(),
                is_pub: false,
                is_local: true,
                align,
                ty,
                size,
                rom_init,
                span: item.span,
            });
            scope.local_slots.insert(item.name.node.clone(), id);
        }
    }

    fn make_bound(&self, scope: &Scope, expr: Expr, expected_width: Option<IntWidth>) -> BoundExpr {
        BoundExpr {
            module: scope.module,
            expr,
            expected_width,
            const_env: scope.const_params.clone(),
            local_consts: scope.local_consts.clone(),
            local_slots: scope.local_slots.clone(),
        }
    }

    fn lower_stmts(&mut self, stmts: &[Stmt], scope: &mut Scope) {
        for stmt in stmts {
            self.lower_stmt(stmt, scope);
        }
    }

    fn lower_stmt(&mut self, stmt: &Stmt, scope: &mut Scope) {
        match stmt {
            Stmt::LocalSection(_) | Stmt::Const(_) => {}
            Stmt::When {
                cond,
                then_block,
                else_block,
                ..
            } => {
                if let Some(val) = const_eval::eval_pure(cond, &self.program.defines, self.diags) {
                    if val.value != 0 {
                        self.lower_stmts(&then_block.stmts, scope);
                    } else if let Some(eb) = else_block {
                        self.lower_stmts(&eb.stmts, scope);
                    }
                }
            }
            Stmt::LocalLabel(lbl) => {
                if let Some(&id) = scope.labels.get(&lbl.node) {
                    let sym = format!("{}::'{}{}", self.owner_sym, scope.label_prefix, lbl.node);
                    self.emit_label(id, Some(sym), true);
                }
            }
            Stmt::If {
                then_block,
                elifs,
                else_block,
                span,
            } => {
                self.lower_if(then_block, elifs, else_block.as_ref(), *span, scope);
            }
            Stmt::Unless {
                then_block,
                else_block,
                span,
            } => {
                let next = self.fresh_label();
                self.emit_branch(ImmBranchKind::Jci, IrTarget::LocalLabel(next), *span);
                self.lower_stmts(&then_block.stmts, scope);
                if let Some(eb) = else_block {
                    let end = self.fresh_label();
                    self.emit_branch(ImmBranchKind::Jmi, IrTarget::LocalLabel(end), eb.span);
                    self.emit_label(next, None, false);
                    self.lower_stmts(&eb.stmts, scope);
                    self.emit_label(end, None, false);
                } else {
                    self.emit_label(next, None, false);
                }
                self.ends_unconditionally = false;
            }
            Stmt::Loop { body, span } => {
                let start = self.fresh_label();
                let end = self.fresh_label();
                self.emit_label(start, None, false);
                self.loops.push(LoopTargets { start, end });
                self.lower_stmts(&body.stmts, scope);
                self.loops.pop();
                self.emit_branch(ImmBranchKind::Jmi, IrTarget::LocalLabel(start), *span);
                self.emit_label(end, None, false);
                self.ends_unconditionally = false;
            }
            Stmt::While { cond, body, span } => {
                let start = self.fresh_label();
                let end = self.fresh_label();
                self.emit_label(start, None, false);
                self.lower_stmts(&cond.stmts, scope);
                self.emit_false_branch(IrTarget::LocalLabel(end), *span, "while");
                self.loops.push(LoopTargets { start, end });
                self.lower_stmts(&body.stmts, scope);
                self.loops.pop();
                self.emit_branch(ImmBranchKind::Jmi, IrTarget::LocalLabel(start), *span);
                self.emit_label(end, None, false);
                self.ends_unconditionally = false;
            }
            Stmt::Until { cond, body, span } => {
                let start = self.fresh_label();
                let end = self.fresh_label();
                self.emit_label(start, None, false);
                self.lower_stmts(&cond.stmts, scope);
                self.emit_branch(ImmBranchKind::Jci, IrTarget::LocalLabel(end), *span);
                self.loops.push(LoopTargets { start, end });
                self.lower_stmts(&body.stmts, scope);
                self.loops.pop();
                self.emit_branch(ImmBranchKind::Jmi, IrTarget::LocalLabel(start), *span);
                self.emit_label(end, None, false);
                self.ends_unconditionally = false;
            }
            Stmt::Match { short, arms, span } => {
                self.lower_match(*short, arms, *span, scope);
            }
            Stmt::Break(span) => {
                if let Some(lp) = self.loops.last().copied() {
                    self.emit_branch(ImmBranchKind::Jmi, IrTarget::LocalLabel(lp.end), *span);
                } else {
                    self.diags.push(
                        Diagnostic::error("`break` used outside of a loop")
                            .with_code("E0410")
                            .with_label(*span, "no enclosing `loop`, `while`, or `until`"),
                    );
                }
            }
            Stmt::Continue(span) => {
                if let Some(lp) = self.loops.last().copied() {
                    self.emit_branch(ImmBranchKind::Jmi, IrTarget::LocalLabel(lp.start), *span);
                } else {
                    self.diags.push(
                        Diagnostic::error("`continue` used outside of a loop")
                            .with_code("E0410")
                            .with_label(*span, "no enclosing `loop`, `while`, or `until`"),
                    );
                }
            }
            Stmt::Return(span) => {
                self.emit_return_instr(*span);
            }
            Stmt::Call {
                target,
                const_args,
                span,
            } => {
                self.lower_call(target, const_args, *span, false, scope);
            }
            Stmt::Tail { target, span } => {
                self.lower_call(target, &[], *span, true, scope);
            }
            Stmt::Perm(p) => {
                self.lower_perm(p, scope);
            }
            Stmt::Raw(raw) => {
                for item in &raw.items {
                    match item {
                        RawItem::OpcodeByte(b, _) => {
                            self.items.push(IrItem::Byte(*b));
                            self.ends_unconditionally = *b == crate::uxn::imm::BRK;
                        }
                        RawItem::Expr(e) => {
                            if let Expr::Builtin(b) = e
                                && b.name.node == BuiltinName::Rel
                            {
                                self.lower_rel_builtin(b, false, true, scope);
                            } else {
                                let bound = self.make_bound(scope, e.clone(), None);
                                self.items.push(IrItem::RawExpr {
                                    expr: bound,
                                    span: e.span(),
                                });
                            }
                            self.ends_unconditionally = false;
                        }
                    }
                }
            }
            Stmt::Assert(a) => {
                let bound_env = Box::new(self.make_bound(scope, a.cond.clone(), None));
                self.items.push(IrItem::Assert {
                    bound_env,
                    assert: a.clone(),
                });
            }
            Stmt::Builtin(b) => {
                self.lower_stmt_builtin(b, scope);
            }
            Stmt::RawOpcode { op, span } => {
                self.lower_raw_opcode(op, *span, scope);
            }
            Stmt::PushLit { lit, ret, span } => match lit {
                Literal::Char(b) => {
                    self.items.push(IrItem::PushBytes {
                        bytes: vec![*b],
                        ret: *ret,
                    });
                    self.ends_unconditionally = false;
                }
                Literal::Int { value, width } => match width {
                    Some(IntWidth::U8) => {
                        self.items.push(IrItem::PushBytes {
                            bytes: vec![*value as u8],
                            ret: *ret,
                        });
                    }
                    Some(IntWidth::U16) => {
                        self.items.push(IrItem::PushBytes {
                            bytes: (*value as u16).to_be_bytes().to_vec(),
                            ret: *ret,
                        });
                    }
                    None => {
                        self.diags.push(
                            Diagnostic::error("numeric literals in code blocks require a `u8` or `u16` suffix")
                                .with_code("E0420")
                                .with_label(*span, "add `u8` or `u16` suffix"),
                        );
                    }
                },
            },
            Stmt::PushExpr { expr, ret, span } => {
                let bound = self.make_bound(scope, expr.clone(), None);
                let width = self
                    .infer_expr_width(&bound)
                    .unwrap_or(IntWidth::U8);
                self.items.push(IrItem::PushExpr {
                    expr: bound,
                    width,
                    ret: *ret,
                    span: *span,
                });
                self.ends_unconditionally = false;
            }
            Stmt::PushConstRef {
                path,
                member,
                ret,
                span,
            } => {
                self.lower_push_const_ref(path, member.as_ref(), *ret, *span, scope);
            }
        }
    }

    fn lower_if(
        &mut self,
        then_block: &Block,
        elifs: &[(Block, Block)],
        else_block: Option<&Block>,
        span: Span,
        scope: &mut Scope,
    ) {
        // Peephole: `if { break }` or `if { continue }` with no elif/else (spec §10.1).
        if elifs.is_empty()
            && else_block.is_none()
            && then_block.stmts.len() == 1
            && let Some(lp) = self.loops.last().copied()
        {
            match &then_block.stmts[0] {
                Stmt::Break(bspan) => {
                    self.peepholes.push(PeepholeEvent {
                        span,
                        kind: "if-break",
                        detail: "lowered `if { break }` to bare 3-byte `jci`".into(),
                    });
                    self.emit_branch(ImmBranchKind::Jci, IrTarget::LocalLabel(lp.end), *bspan);
                    self.ends_unconditionally = false;
                    return;
                }
                Stmt::Continue(cspan) => {
                    self.peepholes.push(PeepholeEvent {
                        span,
                        kind: "if-continue",
                        detail: "lowered `if { continue }` to bare 3-byte `jci`".into(),
                    });
                    self.emit_branch(ImmBranchKind::Jci, IrTarget::LocalLabel(lp.start), *cspan);
                    self.ends_unconditionally = false;
                    return;
                }
                _ => {}
            }
        }

        let has_more = !elifs.is_empty() || else_block.is_some();
        let end = self.fresh_label();
        let mut next_arm = self.fresh_label();

        self.emit_false_branch(IrTarget::LocalLabel(next_arm), span, "if");
        self.lower_stmts(&then_block.stmts, scope);
        if has_more {
            self.emit_branch(ImmBranchKind::Jmi, IrTarget::LocalLabel(end), span);
        }

        for (i, (cond, body)) in elifs.iter().enumerate() {
            self.emit_label(next_arm, None, false);
            next_arm = self.fresh_label();
            self.lower_stmts(&cond.stmts, scope);
            self.emit_false_branch(IrTarget::LocalLabel(next_arm), cond.span, "elif");
            self.lower_stmts(&body.stmts, scope);
            let more_after = i + 1 < elifs.len() || else_block.is_some();
            if more_after {
                self.emit_branch(ImmBranchKind::Jmi, IrTarget::LocalLabel(end), body.span);
            }
        }

        self.emit_label(next_arm, None, false);
        if let Some(eb) = else_block {
            self.lower_stmts(&eb.stmts, scope);
        }
        if has_more {
            self.emit_label(end, None, false);
        }
        self.ends_unconditionally = false;
    }

    /// Emit a false-branch for `if`/`elif`/`while`, applying comparison-inversion
    /// peephole when safe (spec §10.1).
    fn emit_false_branch(&mut self, target: IrTarget, span: Span, ctx: &str) {
        if let Some(IrItem::Opcode { op, mode, .. }) = self.items.last_mut()
            && !mode.ret
            && matches!(*op, Opcode::Equ | Opcode::Neq)
        {
            let before = op.format_with_mode(*mode);
            *op = match *op {
                Opcode::Equ => Opcode::Neq,
                Opcode::Neq => Opcode::Equ,
                _ => unreachable!(),
            };
            let after = op.format_with_mode(*mode);
            self.peepholes.push(PeepholeEvent {
                span,
                kind: "cmp-invert",
                detail: format!("{ctx}: inverted `{before}` to `{after}` and emitted bare 3-byte `jci`"),
            });
            self.emit_branch(ImmBranchKind::Jci, target, span);
            self.ends_unconditionally = false;
            return;
        }
        // General 6-byte lowering: LIT 0x00 EQU JCI <target>
        self.items.push(IrItem::PushBytes {
            bytes: vec![0x00],
            ret: false,
        });
        self.emit_op(Opcode::Equ, Mode::NONE, span);
        self.emit_branch(ImmBranchKind::Jci, target, span);
        self.ends_unconditionally = false;
    }

    fn lower_match(&mut self, short: bool, arms: &[MatchArm], span: Span, scope: &mut Scope) {
        let mode = if short { Mode::SHORT } else { Mode::NONE };
        let width = if short { IntWidth::U16 } else { IntWidth::U8 };
        let end = self.fresh_label();
        let has_wildcard = arms.iter().any(|a| a.patterns.is_none());
        let mut seen_patterns: HashSet<u16> = HashSet::new();
        let mut saw_wildcard = false;

        for (i, arm) in arms.iter().enumerate() {
            if saw_wildcard {
                self.diags.push(
                    Diagnostic::error("wildcard `_` arm must be last in `match`")
                        .with_code("E0430")
                        .with_label(arm.span, "unreachable arm"),
                );
                continue;
            }
            let is_last = i + 1 == arms.len();
            let needs_jump_end = !is_last || !has_wildcard;

            let Some(patterns) = &arm.patterns else {
                saw_wildcard = true;
                self.emit_op(Opcode::Pop, mode, arm.span);
                self.lower_stmts(&arm.body.stmts, scope);
                continue;
            };

            let next_arm = self.fresh_label();
            let mut evaluated = Vec::new();
            for pat in patterns {
                let bound = self.make_bound(scope, pat.clone(), Some(width));
                if let Some(cv) = const_eval::eval_expr(self.program, &bound, None, self.diags)
                    && let Some(checked) = const_eval::coerce_to_width(cv, width, pat.span(), self.diags)
                {
                    let val = checked.value as u16;
                    if !seen_patterns.insert(val) {
                        self.diags.push(
                            Diagnostic::error(format!("duplicate pattern value {val} in `match`"))
                                .with_code("E0431")
                                .with_label(pat.span(), "pattern already matched"),
                        );
                    }
                    evaluated.push(val);
                }
            }

            if evaluated.len() == 1 {
                let p = evaluated[0];
                self.emit_op(Opcode::Dup, mode, arm.span);
                let bytes = if short {
                    p.to_be_bytes().to_vec()
                } else {
                    vec![p as u8]
                };
                self.items.push(IrItem::PushBytes { bytes, ret: false });
                self.emit_op(Opcode::Neq, mode, arm.span);
                self.emit_branch(ImmBranchKind::Jci, IrTarget::LocalLabel(next_arm), arm.span);
                self.emit_op(Opcode::Pop, mode, arm.span);
                self.lower_stmts(&arm.body.stmts, scope);
                if needs_jump_end {
                    self.emit_branch(ImmBranchKind::Jmi, IrTarget::LocalLabel(end), arm.span);
                }
            } else {
                let body_lbl = self.fresh_label();
                for p in evaluated {
                    self.emit_op(Opcode::Dup, mode, arm.span);
                    let bytes = if short {
                        p.to_be_bytes().to_vec()
                    } else {
                        vec![p as u8]
                    };
                    self.items.push(IrItem::PushBytes { bytes, ret: false });
                    self.emit_op(Opcode::Equ, mode, arm.span);
                    self.emit_branch(ImmBranchKind::Jci, IrTarget::LocalLabel(body_lbl), arm.span);
                }
                self.emit_branch(ImmBranchKind::Jmi, IrTarget::LocalLabel(next_arm), arm.span);
                self.emit_label(body_lbl, None, false);
                self.emit_op(Opcode::Pop, mode, arm.span);
                self.lower_stmts(&arm.body.stmts, scope);
                if needs_jump_end {
                    self.emit_branch(ImmBranchKind::Jmi, IrTarget::LocalLabel(end), arm.span);
                }
            }

            self.emit_label(next_arm, None, false);
        }

        if !saw_wildcard {
            self.emit_op(Opcode::Pop, mode, span);
        }
        self.emit_label(end, None, false);
        self.ends_unconditionally = false;
    }

    fn lower_call(
        &mut self,
        target: &QualIdent,
        const_args: &[Expr],
        span: Span,
        is_tail: bool,
        scope: &mut Scope,
    ) {
        let sym = match self.program.lookup_symbol(
            scope.module,
            target.qualifier.as_ref().map(|q| q.node.as_str()),
            &target.name.node,
        ) {
            Ok(Some(s)) => s,
            Ok(None) => {
                self.diags.push(
                    Diagnostic::error(format!("unknown procedure '{}'", target.name.node))
                        .with_code("E0440")
                        .with_label(target.span, "not found in scope"),
                );
                return;
            }
            Err(LookupError::UnknownAlias(alias)) => {
                self.diags.push(
                    Diagnostic::error(format!("unknown module alias '{alias}'"))
                        .with_code("E0203")
                        .with_label(target.span, "module not imported"),
                );
                return;
            }
            Err(LookupError::PrivateSymbol { alias, name }) => {
                self.diags.push(
                    Diagnostic::error(format!("procedure '{alias}::{name}' is private"))
                        .with_code("E0204")
                        .with_label(target.span, "not marked `pub`"),
                );
                return;
            }
        };

        match sym {
            SymbolRef::Proc(pid) => {
                if !const_args.is_empty() {
                    self.diags.push(
                        Diagnostic::error("non-inline procedures do not accept `[...]` const arguments")
                            .with_code("E0441")
                            .with_label(span, "remove const arguments"),
                    );
                }
                if !self.ref_procs.contains(&pid) {
                    self.ref_procs.push(pid);
                }
                let kind = if is_tail {
                    ImmBranchKind::Jmi
                } else {
                    ImmBranchKind::Jsi
                };
                self.emit_branch(kind, IrTarget::Proc(pid), span);
            }
            SymbolRef::InlineProc(iid) => {
                if is_tail {
                    self.diags.push(
                        Diagnostic::error("cannot `tail`-call an `inline proc`")
                            .with_code("E0442")
                            .with_label(span, "use `call` instead"),
                    );
                    return;
                }
                if self.inline_stack.contains(&iid) {
                    self.diags.push(
                        Diagnostic::error("recursive `inline proc` expansion is disallowed")
                            .with_code("E0443")
                            .with_label(span, "cycle detected"),
                    );
                    return;
                }
                let info = self.program.inline_procs[iid.0 as usize].clone();
                if const_args.len() != info.decl.const_params.len() {
                    self.diags.push(
                        Diagnostic::error(format!(
                            "`inline proc {}` expects {} const argument(s), found {}",
                            info.name,
                            info.decl.const_params.len(),
                            const_args.len()
                        ))
                        .with_code("E0444")
                        .with_label(span, "wrong number of const arguments"),
                    );
                    return;
                }
                let mut child_const_params = HashMap::new();
                for (param, arg_expr) in info.decl.const_params.iter().zip(const_args.iter()) {
                    let expected_width = self
                        .resolve_type_in_module(info.module, &param.ty, None)
                        .and_then(|t| t.scalar_width());
                    let bound = self.make_bound(scope, arg_expr.clone(), expected_width);
                    child_const_params.insert(param.name.node.clone(), bound);
                }

                let site = self.next_inline_site;
                self.next_inline_site += 1;
                let mut child_scope = Scope {
                    module: info.module,
                    label_prefix: format!("__inline_{site}::"),
                    labels: HashMap::new(),
                    local_slots: HashMap::new(),
                    local_consts: HashMap::new(),
                    const_params: child_const_params,
                };
                self.inline_stack.push(iid);
                self.prescan_scope_decls(&info.decl.body, &mut child_scope);
                self.lower_stmts(&info.decl.body.stmts, &mut child_scope);
                self.inline_stack.pop();
            }
            _ => {
                self.diags.push(
                    Diagnostic::error(format!("'{}' is not a procedure", target.name.node))
                        .with_code("E0440")
                        .with_label(target.span, "expected `proc` or `inline proc`"),
                );
            }
        }
    }

    fn lower_perm(&mut self, p: &PermStmt, scope: &Scope) {
        let mut names: HashMap<String, Vec<u8>> = HashMap::new();
        let mut next_byte = 0u8;
        let mut in_wst = Vec::new();
        let mut in_rst = Vec::new();

        for (is_rst, list) in [(false, &p.in_wst), (true, &p.in_rst)] {
            for item in list {
                if names.contains_key(&item.name.node) {
                    self.diags.push(
                        Diagnostic::error(format!("duplicate input name '{}' in `perm`", item.name.node))
                            .with_code("E0450")
                            .with_label(item.name.span, "duplicate item"),
                    );
                    return;
                }
                let Some(ty) = self.resolve_type_in_scope(&item.ty, scope) else {
                    return;
                };
                let Some(w) = ty.scalar_width() else {
                    self.diags.push(
                        Diagnostic::error("`perm` items must be scalar (`u8`, `u16`, or `enum`)")
                            .with_code("E0451")
                            .with_label(item.ty.span(), "non-scalar type"),
                    );
                    return;
                };
                let mut bytes = Vec::with_capacity(w.byte_size());
                for _ in 0..w.byte_size() {
                    bytes.push(next_byte);
                    next_byte = next_byte.wrapping_add(1);
                }
                if is_rst {
                    in_rst.extend_from_slice(&bytes);
                } else {
                    in_wst.extend_from_slice(&bytes);
                }
                names.insert(item.name.node.clone(), bytes);
            }
        }

        let mut out_wst = Vec::new();
        let mut out_rst = Vec::new();
        for (is_rst, list) in [(false, &p.out_wst), (true, &p.out_rst)] {
            for item in list {
                let Some(bytes) = names.get(&item.node) else {
                    self.diags.push(
                        Diagnostic::error(format!("unknown output name '{}' in `perm`", item.node))
                            .with_code("E0452")
                            .with_label(item.span, "not declared in `perm` input list"),
                    );
                    return;
                };
                if is_rst {
                    out_rst.extend_from_slice(bytes);
                } else {
                    out_wst.extend_from_slice(bytes);
                }
            }
        }

        let query = PermQuery {
            in_wst,
            in_rst,
            out_wst,
            out_rst,
        };
        match perm::solve(&query) {
            Ok(seq) => {
                let formatted = perm::format_sequence(&seq);
                self.program.perm_explains.push(PermExplain {
                    span: p.span,
                    description: format!(
                        "perm [{} | {}] -> [{} | {}]",
                        join_sig(&p.in_wst),
                        join_sig(&p.in_rst),
                        join_names(&p.out_wst),
                        join_names(&p.out_rst),
                    ),
                    opcodes: formatted,
                    byte_count: seq.len(),
                });
                for instr in seq {
                    self.emit_op(instr.op, instr.mode, p.span);
                }
            }
            Err(perm::PermError::SearchLimitExceeded {
                max_depth,
                max_states,
            }) => {
                self.diags.push(
                    Diagnostic::error(format!(
                        "could not synthesize `perm` within search bounds (depth {max_depth}, states {max_states})"
                    ))
                    .with_code("E0453")
                    .with_label(p.span, "permutation too complex")
                    .with_help("split this `perm` into two smaller consecutive permutations"),
                );
            }
        }
    }

    fn lower_stmt_builtin(&mut self, b: &BuiltinCall, scope: &Scope) {
        let name = b.name.node;
        let mode = b.mode;
        match name {
            BuiltinName::Load => {
                if mode.short || mode.keep {
                    self.diags.push(
                        Diagnostic::error("`@load` only supports the `.r` mode flag")
                            .with_code("E0460")
                            .with_label(b.span, "invalid mode flag"),
                    );
                    return;
                }
                let Some(BuiltinArg::SlotPath(sp)) = b.args.first() else {
                    self.diags.push(
                        Diagnostic::error("`@load` expects a slot path")
                            .with_code("E0212")
                            .with_label(b.span, "missing slot path"),
                    );
                    return;
                };
                let env = self.make_bound(scope, Expr::Lit { lit: Literal::Char(0), span: b.span }, None);
                let Some((sid, offset, ty)) =
                    const_eval::resolve_slot_path(self.program, scope.module, sp, &env, None, self.diags)
                else {
                    return;
                };
                let Some(width) = ty.scalar_width() else {
                    self.diags.push(
                        Diagnostic::error("`@load` requires a scalar slot or field (`u8`, `u16`, or `enum`)")
                            .with_code("E0461")
                            .with_label(sp.span, "not scalar"),
                    );
                    return;
                };
                self.record_slot_ref(sid);
                let slot = &self.program.slots[sid.0 as usize];
                let short = width == IntWidth::U16;
                if slot.section == SectionKind::Zp {
                    self.emit_zp_load_store(
                        sid,
                        offset as u16,
                        Opcode::Ldz,
                        Mode {
                            short,
                            keep: false,
                            ret: mode.ret,
                        },
                        b.span,
                    );
                } else {
                    self.items.push(IrItem::PushAddr {
                        target: IrTarget::Slot(sid, offset as u16),
                        ret: mode.ret,
                        span: b.span,
                    });
                    self.emit_op(
                        Opcode::Lda,
                        Mode {
                            short,
                            keep: false,
                            ret: mode.ret,
                        },
                        b.span,
                    );
                }
            }
            BuiltinName::Store => {
                if mode.short {
                    self.diags.push(
                        Diagnostic::error("`@store` infers width from the slot type and does not accept `.2`")
                            .with_code("E0460")
                            .with_label(b.span, "remove `.2` flag"),
                    );
                    return;
                }
                let Some(BuiltinArg::SlotPath(sp)) = b.args.first() else {
                    self.diags.push(
                        Diagnostic::error("`@store` expects a slot path")
                            .with_code("E0212")
                            .with_label(b.span, "missing slot path"),
                    );
                    return;
                };
                let env = self.make_bound(scope, Expr::Lit { lit: Literal::Char(0), span: b.span }, None);
                let Some((sid, offset, ty)) =
                    const_eval::resolve_slot_path(self.program, scope.module, sp, &env, None, self.diags)
                else {
                    return;
                };
                if self.program.slots[sid.0 as usize].section == SectionKind::Rom {
                    self.diags.push(
                        Diagnostic::error("cannot use `@store` on a `rom` slot")
                            .with_code("E0462")
                            .with_label(sp.span, "use `@addr(slot) sta` for intentional ROM-RAM writes"),
                    );
                    return;
                }
                let Some(width) = ty.scalar_width() else {
                    self.diags.push(
                        Diagnostic::error("`@store` requires a scalar slot or field")
                            .with_code("E0461")
                            .with_label(sp.span, "not scalar"),
                    );
                    return;
                };
                self.record_slot_ref(sid);
                let short = width == IntWidth::U16;
                if self.program.slots[sid.0 as usize].section == SectionKind::Zp {
                    self.emit_zp_load_store(
                        sid,
                        offset as u16,
                        Opcode::Stz,
                        Mode {
                            short,
                            keep: mode.keep,
                            ret: mode.ret,
                        },
                        b.span,
                    );
                    if mode.keep {
                        self.emit_op(
                            Opcode::Pop,
                            Mode {
                                short: false,
                                keep: false,
                                ret: mode.ret,
                            },
                            b.span,
                        );
                    }
                } else {
                    self.items.push(IrItem::PushAddr {
                        target: IrTarget::Slot(sid, offset as u16),
                        ret: mode.ret,
                        span: b.span,
                    });
                    self.emit_op(
                        Opcode::Sta,
                        Mode {
                            short,
                            keep: mode.keep,
                            ret: mode.ret,
                        },
                        b.span,
                    );
                    if mode.keep {
                        self.emit_op(
                            Opcode::Pop,
                            Mode {
                                short: true,
                                keep: false,
                                ret: mode.ret,
                            },
                            b.span,
                        );
                    }
                }
            }
            BuiltinName::Elem => {
                if mode.short {
                    self.diags.push(
                        Diagnostic::error("`@elem` always yields a `u16` address and does not accept `.2`")
                            .with_code("E0460")
                            .with_label(b.span, "remove `.2` flag"),
                    );
                    return;
                }
                let Some(BuiltinArg::SlotPath(sp)) = b.args.first() else {
                    self.diags.push(
                        Diagnostic::error("`@elem` expects an element path containing `[_]`")
                            .with_code("E0212")
                            .with_label(b.span, "missing path"),
                    );
                    return;
                };
                let env = self.make_bound(scope, Expr::Lit { lit: Literal::Char(0), span: b.span }, None);
                let Some((sid, base_offset, stride, _)) =
                    const_eval::resolve_elem_path(self.program, scope.module, sp, &env, None, self.diags)
                else {
                    return;
                };
                self.record_slot_ref(sid);
                let rmode = Mode {
                    short: true,
                    keep: false,
                    ret: mode.ret,
                };
                if mode.keep {
                    self.emit_op(Opcode::Dup, rmode, b.span);
                }
                if stride == 1 {
                    self.peepholes.push(PeepholeEvent {
                        span: b.span,
                        kind: "elem-stride-1",
                        detail: "omitted `lit.2 0x0001 mul.2` for stride-1 `@elem`".into(),
                    });
                } else {
                    self.items.push(IrItem::PushBytes {
                        bytes: (stride as u16).to_be_bytes().to_vec(),
                        ret: mode.ret,
                    });
                    self.emit_op(Opcode::Mul, rmode, b.span);
                }
                self.items.push(IrItem::PushAddr {
                    target: IrTarget::Slot(sid, base_offset as u16),
                    ret: mode.ret,
                    span: b.span,
                });
                self.emit_op(Opcode::Add, rmode, b.span);
            }
            BuiltinName::In => {
                if mode.short || mode.keep {
                    self.diags.push(
                        Diagnostic::error("`@in` only supports the `.r` mode flag")
                            .with_code("E0460")
                            .with_label(b.span, "invalid mode flag"),
                    );
                    return;
                }
                let Some(BuiltinArg::SlotPath(sp)) = b.args.first() else {
                    self.diags.push(
                        Diagnostic::error("`@in` expects a device field (`Device.field`)")
                            .with_code("E0212")
                            .with_label(b.span, "missing device field"),
                    );
                    return;
                };
                let Some((ty, port)) =
                    const_eval::resolve_device_field(self.program, scope.module, sp, self.diags)
                else {
                    return;
                };
                let Some(width) = ty.scalar_width() else {
                    self.diags.push(
                        Diagnostic::error("`@in` requires a scalar device field")
                            .with_code("E0461")
                            .with_label(sp.span, "padding array fields cannot be read with `@in`"),
                    );
                    return;
                };
                self.items.push(IrItem::PushBytes {
                    bytes: vec![port],
                    ret: mode.ret,
                });
                self.emit_op(
                    Opcode::Dei,
                    Mode {
                        short: width == IntWidth::U16,
                        keep: false,
                        ret: mode.ret,
                    },
                    b.span,
                );
            }
            BuiltinName::Out => {
                if mode.short {
                    self.diags.push(
                        Diagnostic::error("`@out` infers width from the device field and does not accept `.2`")
                            .with_code("E0460")
                            .with_label(b.span, "remove `.2` flag"),
                    );
                    return;
                }
                let Some(BuiltinArg::SlotPath(sp)) = b.args.first() else {
                    self.diags.push(
                        Diagnostic::error("`@out` expects a device field (`Device.field`)")
                            .with_code("E0212")
                            .with_label(b.span, "missing device field"),
                    );
                    return;
                };
                let Some((ty, port)) =
                    const_eval::resolve_device_field(self.program, scope.module, sp, self.diags)
                else {
                    return;
                };
                let Some(width) = ty.scalar_width() else {
                    self.diags.push(
                        Diagnostic::error("`@out` requires a scalar device field")
                            .with_code("E0461")
                            .with_label(sp.span, "padding array fields cannot be written with `@out`"),
                    );
                    return;
                };
                self.items.push(IrItem::PushBytes {
                    bytes: vec![port],
                    ret: mode.ret,
                });
                self.emit_op(
                    Opcode::Deo,
                    Mode {
                        short: width == IntWidth::U16,
                        keep: mode.keep,
                        ret: mode.ret,
                    },
                    b.span,
                );
                if mode.keep {
                    self.emit_op(
                        Opcode::Pop,
                        Mode {
                            short: false,
                            keep: false,
                            ret: mode.ret,
                        },
                        b.span,
                    );
                }
            }
            BuiltinName::Addr => {
                if mode.short || mode.keep {
                    self.diags.push(
                        Diagnostic::error("`@addr` only supports `.r` in code blocks")
                            .with_code("E0460")
                            .with_label(b.span, "invalid mode flag"),
                    );
                    return;
                }
                if let Some(target) = self.resolve_ir_target_arg(b, scope) {
                    self.items.push(IrItem::PushAddr {
                        target,
                        ret: mode.ret,
                        span: b.span,
                    });
                }
            }
            BuiltinName::Rel => {
                self.lower_rel_builtin(b, mode.ret, false, scope);
            }
            _ => {
                if mode.short || mode.keep {
                    self.diags.push(
                        Diagnostic::error(format!("`@{}` only supports `.r` in code blocks", name.as_str()))
                            .with_code("E0460")
                            .with_label(b.span, "invalid mode flag"),
                    );
                    return;
                }
                let expr = Expr::Builtin(Box::new(BuiltinCall {
                    name: b.name.clone(),
                    mode: Mode::NONE,
                    args: b.args.clone(),
                    span: b.span,
                }));
                let bound = self.make_bound(scope, expr, None);
                let width = self.infer_expr_width(&bound).unwrap_or(IntWidth::U16);
                self.items.push(IrItem::PushExpr {
                    expr: bound,
                    width,
                    ret: mode.ret,
                    span: b.span,
                });
            }
        }
        self.ends_unconditionally = false;
    }

    fn emit_zp_load_store(
        &mut self,
        sid: SlotId,
        offset: u16,
        op: Opcode,
        mode: Mode,
        span: Span,
    ) {
        self.items.push(IrItem::PushZpAddr {
            slot: sid,
            offset,
            ret: mode.ret,
            span,
        });
        self.emit_op(op, mode, span);
    }

    fn lower_rel_builtin(&mut self, b: &BuiltinCall, ret: bool, raw_mode: bool, scope: &Scope) {
        if b.mode.keep {
            self.diags.push(
                Diagnostic::error("`@rel` does not support `.k` mode")
                    .with_code("E0460")
                    .with_label(b.span, "invalid mode flag"),
            );
            return;
        }
        let Some(target) = self.resolve_ir_target_arg(b, scope) else {
            return;
        };
        if raw_mode {
            if b.mode.short {
                self.items.push(IrItem::RawRel16 { target, span: b.span });
            } else {
                self.items.push(IrItem::RawRel8 { target, span: b.span });
            }
            return;
        }
        if b.mode.short {
            self.items.push(IrItem::PushRel16 {
                target,
                ret,
                span: b.span,
            });
        } else {
            self.items.push(IrItem::PushRel8 {
                target,
                ret,
                span: b.span,
            });
        }
    }

    fn resolve_ir_target_arg(&mut self, b: &BuiltinCall, scope: &Scope) -> Option<IrTarget> {
        match b.args.first()? {
            BuiltinArg::LocalRef(name, span) => {
                let Some(&lbl) = scope.labels.get(name) else {
                    self.diags.push(
                        Diagnostic::error(format!("unknown local label '{name}'"))
                            .with_code("E0404")
                            .with_label(*span, "label not defined in enclosing proc/vector"),
                    );
                    return None;
                };
                Some(IrTarget::LocalLabel(lbl))
            }
            BuiltinArg::SlotPath(sp) => {
                if sp.steps.is_empty() {
                    if sp.root.qualifier.is_none()
                        && let Some(&sid) = scope.local_slots.get(&sp.root.name.node)
                    {
                        self.record_slot_ref(sid);
                        return Some(IrTarget::Slot(sid, 0));
                    }
                    let sym = match self.program.lookup_symbol(
                        scope.module,
                        sp.root.qualifier.as_ref().map(|q| q.node.as_str()),
                        &sp.root.name.node,
                    ) {
                        Ok(Some(s)) => s,
                        Ok(None) => {
                            self.diags.push(
                                Diagnostic::error(format!("unknown symbol '{}'", sp.root.name.node))
                                    .with_code("E0202")
                                    .with_label(sp.root.span, "not found in scope"),
                            );
                            return None;
                        }
                        Err(LookupError::UnknownAlias(a)) => {
                            self.diags.push(
                                Diagnostic::error(format!("unknown module alias '{a}'"))
                                    .with_code("E0203")
                                    .with_label(sp.root.span, "module not imported"),
                            );
                            return None;
                        }
                        Err(LookupError::PrivateSymbol { alias, name }) => {
                            self.diags.push(
                                Diagnostic::error(format!("symbol '{alias}::{name}' is private"))
                                    .with_code("E0204")
                                    .with_label(sp.root.span, "not marked `pub`"),
                            );
                            return None;
                        }
                    };
                    match sym {
                        SymbolRef::Proc(id) => {
                            if !self.ref_procs.contains(&id) {
                                self.ref_procs.push(id);
                            }
                            Some(IrTarget::Proc(id))
                        }
                        SymbolRef::Vector(id) => {
                            if !self.ref_vectors.contains(&id) {
                                self.ref_vectors.push(id);
                            }
                            Some(IrTarget::Vector(id))
                        }
                        SymbolRef::Slot(id) => {
                            self.record_slot_ref(id);
                            Some(IrTarget::Slot(id, 0))
                        }
                        _ => {
                            self.diags.push(
                                Diagnostic::error(format!("'{}' does not have an address", sp.root.name.node))
                                    .with_code("E0220")
                                    .with_label(sp.root.span, "expected proc, vector, or slot"),
                            );
                            None
                        }
                    }
                } else {
                    let env = self.make_bound(scope, Expr::Lit { lit: Literal::Char(0), span: sp.span }, None);
                    let (sid, offset, _) = const_eval::resolve_slot_path(
                        self.program,
                        scope.module,
                        sp,
                        &env,
                        None,
                        self.diags,
                    )?;
                    self.record_slot_ref(sid);
                    Some(IrTarget::Slot(sid, offset as u16))
                }
            }
            _ => None,
        }
    }

    fn lower_raw_opcode(&mut self, op: &RawOpcode, span: Span, scope: &Scope) {
        match op {
            RawOpcode::Brk => self.emit_op(Opcode::Brk, Mode::NONE, span),
            RawOpcode::Stack { op, mode } => self.emit_op(*op, *mode, span),
            RawOpcode::ImmBranch { kind, target } => match target {
                ImmBranchTarget::Label(lbl) => {
                    if let Some(&id) = scope.labels.get(&lbl.node) {
                        self.emit_branch(*kind, IrTarget::LocalLabel(id), span);
                    } else {
                        self.diags.push(
                            Diagnostic::error(format!("unknown local label '{}'", lbl.node))
                                .with_code("E0404")
                                .with_label(lbl.span, "not defined in enclosing proc/vector"),
                        );
                    }
                }
                ImmBranchTarget::Symbol(q) => {
                    let sym = match self.program.lookup_symbol(
                        scope.module,
                        q.qualifier.as_ref().map(|a| a.node.as_str()),
                        &q.name.node,
                    ) {
                        Ok(Some(s)) => s,
                        Ok(None) => {
                            self.diags.push(
                                Diagnostic::error(format!("unknown branch target '{}'", q.name.node))
                                    .with_code("E0404")
                                    .with_label(q.span, "not found in scope"),
                            );
                            return;
                        }
                        Err(LookupError::UnknownAlias(a)) => {
                            self.diags.push(
                                Diagnostic::error(format!("unknown module alias '{a}'"))
                                    .with_code("E0203")
                                    .with_label(q.span, "module not imported"),
                            );
                            return;
                        }
                        Err(LookupError::PrivateSymbol { alias, name }) => {
                            self.diags.push(
                                Diagnostic::error(format!("symbol '{alias}::{name}' is private"))
                                    .with_code("E0204")
                                    .with_label(q.span, "not marked `pub`"),
                            );
                            return;
                        }
                    };
                    let ir_target = match sym {
                        SymbolRef::Proc(id) => {
                            if !self.ref_procs.contains(&id) {
                                self.ref_procs.push(id);
                            }
                            IrTarget::Proc(id)
                        }
                        SymbolRef::Vector(id) => {
                            if !self.ref_vectors.contains(&id) {
                                self.ref_vectors.push(id);
                            }
                            IrTarget::Vector(id)
                        }
                        _ => {
                            self.diags.push(
                                Diagnostic::error("branch target must be a proc, vector, or local label")
                                    .with_code("E0405")
                                    .with_label(q.span, "invalid branch target"),
                            );
                            return;
                        }
                    };
                    self.emit_branch(*kind, ir_target, span);
                }
                ImmBranchTarget::Immediate(expr) => {
                    if let Expr::Builtin(b) = expr
                        && b.name.node == BuiltinName::Rel
                        && b.mode.short
                    {
                        if let Some(ir_target) = self.resolve_ir_target_arg(b, scope) {
                            self.emit_branch(*kind, ir_target, span);
                        }
                        return;
                    }
                    let bound = self.make_bound(scope, expr.clone(), Some(IntWidth::U16));
                    self.items.push(IrItem::ImmBranchRaw {
                        kind: *kind,
                        expr: bound,
                        span,
                    });
                    self.ends_unconditionally = matches!(kind, ImmBranchKind::Jmi);
                }
            },
        }
    }

    fn lower_push_const_ref(
        &mut self,
        path: &QualIdent,
        member: Option<&crate::span::Spanned<String>>,
        ret: bool,
        span: Span,
        scope: &Scope,
    ) {
        // Resolve ambiguity for `CONST_NAME.r` vs `Enum.r` (spec §2.3 / §14).
        let (eff_member, eff_ret) = if !ret
            && let Some(m) = member
            && m.node == "r"
            && path.qualifier.is_none()
            && (scope.const_params.contains_key(&path.name.node)
                || scope.local_consts.contains_key(&path.name.node))
        {
            (None, true)
        } else if !ret
            && let Some(m) = member
            && m.node == "r"
            && let Ok(Some(SymbolRef::Const { .. })) = self.program.lookup_symbol(
                scope.module,
                path.qualifier.as_ref().map(|q| q.node.as_str()),
                &path.name.node,
            )
        {
            (None, true)
        } else {
            (member.cloned(), ret)
        };

        let expr = Expr::Ref {
            path: path.clone(),
            member: eff_member,
            span,
        };
        let bound = self.make_bound(scope, expr, None);
        let width = self.infer_expr_width(&bound).unwrap_or(IntWidth::U8);
        self.items.push(IrItem::PushExpr {
            expr: bound,
            width,
            ret: eff_ret,
            span,
        });
        self.ends_unconditionally = false;
    }

    fn infer_expr_width(&self, bound: &BoundExpr) -> Option<IntWidth> {
        if let Some(w) = bound.expected_width {
            return Some(w);
        }
        self.infer_expr_inner(bound.module, &bound.expr, bound)
    }

    fn infer_expr_inner(&self, module: ModuleId, expr: &Expr, env: &BoundExpr) -> Option<IntWidth> {
        match expr {
            Expr::Lit {
                lit: Literal::Int { width, .. },
                ..
            } => *width,
            Expr::Lit {
                lit: Literal::Char(_),
                ..
            } => Some(IntWidth::U8),
            Expr::Cast { target, .. } => Some(*target),
            Expr::Ref { path, member, .. } => {
                if path.qualifier.is_none() && member.is_none() {
                    if let Some(param) = env.const_env.get(&path.name.node) {
                        return self.infer_expr_width(param);
                    }
                    if let Some(c) = env.local_consts.get(&path.name.node) {
                        return c.width.as_int();
                    }
                }
                let sym = self
                    .program
                    .lookup_symbol(
                        module,
                        path.qualifier.as_ref().map(|q| q.node.as_str()),
                        &path.name.node,
                    )
                    .ok()??;
                match sym {
                    SymbolRef::Const { module: cm, index } => {
                        Some(self.program.get_const(cm, index).ty)
                    }
                    SymbolRef::Enum(eid) => Some(self.program.enums[eid.0 as usize].backing),
                    _ => None,
                }
            }
            Expr::Builtin(b) => match b.name.node {
                BuiltinName::Port | BuiltinName::Sft | BuiltinName::Hi | BuiltinName::Lo => {
                    Some(IntWidth::U8)
                }
                BuiltinName::Addr
                | BuiltinName::Sizeof
                | BuiltinName::Len
                | BuiltinName::Offsetof
                | BuiltinName::Start
                | BuiltinName::End
                | BuiltinName::Size => Some(IntWidth::U16),
                BuiltinName::Rel => Some(if b.mode.short {
                    IntWidth::U16
                } else {
                    IntWidth::U8
                }),
                _ => None,
            },
            Expr::Unary { op, expr, .. } => match op {
                UnaryOp::LogNot => Some(IntWidth::U8),
                _ => self.infer_expr_inner(module, expr, env),
            },
            Expr::Binary { op, lhs, rhs, .. } => match op {
                BinaryOp::Eq
                | BinaryOp::Neq
                | BinaryOp::Lt
                | BinaryOp::LtEq
                | BinaryOp::Gt
                | BinaryOp::GtEq
                | BinaryOp::LogAnd
                | BinaryOp::LogOr => Some(IntWidth::U8),
                BinaryOp::Shl | BinaryOp::Shr => self.infer_expr_inner(module, lhs, env),
                _ => self
                    .infer_expr_inner(module, lhs, env)
                    .or_else(|| self.infer_expr_inner(module, rhs, env)),
            },
        }
    }

    fn resolve_type_in_scope(&mut self, ty: &TypeExpr, scope: &Scope) -> Option<TypeInfo> {
        self.resolve_type_in_module(scope.module, ty, Some(scope))
    }

    fn resolve_type_in_module(
        &mut self,
        module: ModuleId,
        ty: &TypeExpr,
        scope: Option<&Scope>,
    ) -> Option<TypeInfo> {
        match ty {
            TypeExpr::Int(w, _) => Some(TypeInfo::Int(*w)),
            TypeExpr::Named(q) => match self.program.lookup_symbol(
                module,
                q.qualifier.as_ref().map(|a| a.node.as_str()),
                &q.name.node,
            ) {
                Ok(Some(SymbolRef::Struct(sid))) => Some(TypeInfo::Struct(sid)),
                Ok(Some(SymbolRef::Enum(eid))) => {
                    let backing = self.program.enums[eid.0 as usize].backing;
                    Some(TypeInfo::Enum(eid, backing))
                }
                _ => {
                    self.diags.push(
                        Diagnostic::error(format!("unknown type '{}'", q.name.node))
                            .with_code("E0230")
                            .with_label(q.span, "expected struct or enum"),
                    );
                    None
                }
            },
            TypeExpr::Array { elem, len, .. } => {
                let elem_ty = self.resolve_type_in_module(module, elem, scope)?;
                let bound = match scope {
                    Some(sc) => self.make_bound(sc, len.clone(), None),
                    None => BoundExpr::simple(module, len.clone()),
                };
                let val = const_eval::eval_expr(self.program, &bound, None, self.diags)?;
                if val.value <= 0 {
                    self.diags.push(
                        Diagnostic::error("array length must be greater than zero")
                            .with_code("E0231")
                            .with_label(len.span(), "zero-length arrays are disallowed"),
                    );
                    return None;
                }
                Some(TypeInfo::Array {
                    elem: Box::new(elem_ty),
                    len: val.value as usize,
                })
            }
        }
    }

    fn lower_local_rom_inferred(
        &mut self,
        elem_ty: &TypeInfo,
        val: &RomValue,
        scope: &Scope,
    ) -> (Vec<RomAtom>, usize) {
        let elem_size = elem_ty.byte_size(&self.program.structs);
        match val {
            RomValue::Str(bytes, _) => (vec![RomAtom::Bytes(bytes.clone())], bytes.len()),
            RomValue::Pstr { short, bytes, span } => {
                let Some(enc) = pass1::encode_pstr(*short, bytes, *span, self.diags) else {
                    return (Vec::new(), 1);
                };
                let len = enc.len();
                (vec![RomAtom::Bytes(enc)], len)
            }
            RomValue::Embed { path, path_span, .. } => {
                let Some(bytes) = pass1::load_embed(self.sources, scope.module, self.program, path, *path_span, self.diags) else {
                    return (Vec::new(), 1);
                };
                let len = bytes.len() / elem_size.max(1);
                (vec![RomAtom::Bytes(bytes)], len.max(1))
            }
            RomValue::Icn { rows, span } => {
                let Some(bytes) = pass1::encode_icn(rows, *span, self.diags) else {
                    return (Vec::new(), 1);
                };
                let len = bytes.len() / elem_size.max(1);
                (vec![RomAtom::Bytes(bytes)], len.max(1))
            }
            RomValue::Chr { rows, span } => {
                let Some(bytes) = pass1::encode_chr(rows, *span, self.diags) else {
                    return (Vec::new(), 1);
                };
                let len = bytes.len() / elem_size.max(1);
                (vec![RomAtom::Bytes(bytes)], len.max(1))
            }
            RomValue::List { items, .. } => {
                let mut out = Vec::new();
                for item in items {
                    out.extend(self.lower_local_rom(elem_ty, item, scope));
                }
                (out, items.len())
            }
            RomValue::Repeat { value, count, .. } => {
                let bound = self.make_bound(scope, count.clone(), None);
                let Some(cv) = const_eval::eval_expr(self.program, &bound, None, self.diags) else {
                    return (Vec::new(), 1);
                };
                let one = self.lower_local_rom(elem_ty, value, scope);
                let mut out = Vec::new();
                for _ in 0..cv.value.max(0) as usize {
                    out.extend(one.clone());
                }
                (out, cv.value.max(1) as usize)
            }
            _ => (Vec::new(), 1),
        }
    }

    fn lower_local_rom(&mut self, ty: &TypeInfo, val: &RomValue, scope: &Scope) -> Vec<RomAtom> {
        let expected_size = ty.byte_size(&self.program.structs);
        match val {
            RomValue::Str(bytes, span) => {
                if bytes.len() != expected_size {
                    self.diags.push(
                        Diagnostic::error(format!(
                            "string literal has {} byte(s), expected {expected_size}",
                            bytes.len()
                        ))
                        .with_code("E0342")
                        .with_label(*span, "length mismatch"),
                    );
                }
                vec![RomAtom::Bytes(bytes.clone())]
            }
            RomValue::Pstr { short, bytes, span } => {
                let Some(enc) = pass1::encode_pstr(*short, bytes, *span, self.diags) else {
                    return Vec::new();
                };
                if enc.len() != expected_size {
                    self.diags.push(
                        Diagnostic::error(format!(
                            "`@pstr` produces {} byte(s), expected {expected_size}",
                            enc.len()
                        ))
                        .with_code("E0342")
                        .with_label(*span, "length mismatch"),
                    );
                }
                vec![RomAtom::Bytes(enc)]
            }
            RomValue::Embed {
                path,
                path_span,
                span,
            } => {
                let Some(bytes) = pass1::load_embed(self.sources, scope.module, self.program, path, *path_span, self.diags) else {
                    return Vec::new();
                };
                if bytes.len() != expected_size {
                    self.diags.push(
                        Diagnostic::error(format!(
                            "embedded file '{path}' has {} byte(s), expected {expected_size}",
                            bytes.len()
                        ))
                        .with_code("E0342")
                        .with_label(*span, "length mismatch"),
                    );
                }
                vec![RomAtom::Bytes(bytes)]
            }
            RomValue::Icn { rows, span } => {
                let Some(bytes) = pass1::encode_icn(rows, *span, self.diags) else {
                    return Vec::new();
                };
                if bytes.len() != expected_size {
                    self.diags.push(
                        Diagnostic::error(format!("`@icn` produces 8 bytes, expected {expected_size}"))
                            .with_code("E0342")
                            .with_label(*span, "length mismatch"),
                    );
                }
                vec![RomAtom::Bytes(bytes)]
            }
            RomValue::Chr { rows, span } => {
                let Some(bytes) = pass1::encode_chr(rows, *span, self.diags) else {
                    return Vec::new();
                };
                if bytes.len() != expected_size {
                    self.diags.push(
                        Diagnostic::error(format!("`@chr` produces 16 bytes, expected {expected_size}"))
                            .with_code("E0342")
                            .with_label(*span, "length mismatch"),
                    );
                }
                vec![RomAtom::Bytes(bytes)]
            }
            RomValue::Raw(raw) => {
                let mut out = Vec::new();
                for item in &raw.items {
                    match item {
                        RawItem::OpcodeByte(b, _) => out.push(RomAtom::Bytes(vec![*b])),
                        RawItem::Expr(e) => out.push(RomAtom::RawItem {
                            expr: self.make_bound(scope, e.clone(), None),
                            span: e.span(),
                        }),
                    }
                }
                out
            }
            RomValue::Expr(e) => {
                let Some(width) = ty.scalar_width() else {
                    self.diags.push(
                        Diagnostic::error("scalar expression cannot initialize a composite type")
                            .with_code("E0344")
                            .with_label(e.span(), "expected array or struct initializer"),
                    );
                    return Vec::new();
                };
                let bound = self.make_bound(scope, e.clone(), Some(width));
                vec![RomAtom::Expr {
                    expr: bound,
                    width,
                    span: e.span(),
                }]
            }
            RomValue::List { items, span } => {
                let TypeInfo::Array { elem, len } = ty else {
                    self.diags.push(
                        Diagnostic::error("array list initializer requires an array type")
                            .with_code("E0344")
                            .with_label(*span, "not an array"),
                    );
                    return Vec::new();
                };
                if items.len() != *len {
                    self.diags.push(
                        Diagnostic::error(format!(
                            "array initializer has {} item(s), expected {len}",
                            items.len()
                        ))
                        .with_code("E0342")
                        .with_label(*span, "length mismatch"),
                    );
                }
                let mut out = Vec::new();
                for item in items {
                    out.extend(self.lower_local_rom(elem, item, scope));
                }
                out
            }
            RomValue::Repeat { value, count, span } => {
                let TypeInfo::Array { elem, len } = ty else {
                    self.diags.push(
                        Diagnostic::error("array repeat initializer requires an array type")
                            .with_code("E0344")
                            .with_label(*span, "not an array"),
                    );
                    return Vec::new();
                };
                let bound = self.make_bound(scope, count.clone(), None);
                let Some(cv) = const_eval::eval_expr(self.program, &bound, None, self.diags) else {
                    return Vec::new();
                };
                if cv.value as usize != *len {
                    self.diags.push(
                        Diagnostic::error(format!(
                            "repeat count {} does not match array length {len}",
                            cv.value
                        ))
                        .with_code("E0342")
                        .with_label(*span, "length mismatch"),
                    );
                }
                let one = self.lower_local_rom(elem, value, scope);
                let mut out = Vec::new();
                for _ in 0..*len {
                    out.extend(one.clone());
                }
                out
            }
            RomValue::Struct { fields, span } => {
                let TypeInfo::Struct(sid) = ty else {
                    self.diags.push(
                        Diagnostic::error("struct literal initializer requires a struct type")
                            .with_code("E0344")
                            .with_label(*span, "not a struct"),
                    );
                    return Vec::new();
                };
                let sinfo = self.program.structs[sid.0 as usize].clone();
                let mut by_name: HashMap<String, &RomFieldInit> = HashMap::new();
                for f in fields {
                    if !sinfo.fields.iter().any(|sf| sf.name == f.name.node) {
                        self.diags.push(
                            Diagnostic::error(format!(
                                "struct '{}' has no field '{}'",
                                sinfo.name, f.name.node
                            ))
                            .with_code("E0345")
                            .with_label(f.name.span, "unknown field"),
                        );
                        continue;
                    }
                    if by_name.insert(f.name.node.clone(), f).is_some() {
                        self.diags.push(
                            Diagnostic::error(format!(
                                "duplicate initializer for field '{}'",
                                f.name.node
                            ))
                            .with_code("E0346")
                            .with_label(f.name.span, "already initialized"),
                        );
                    }
                }
                let mut out = Vec::new();
                for sf in &sinfo.fields {
                    if let Some(fi) = by_name.get(&sf.name) {
                        out.extend(self.lower_local_rom(&sf.ty, &fi.value, scope));
                    } else if sf.name.starts_with('_') {
                        out.push(RomAtom::Bytes(vec![0u8; sf.ty.byte_size(&self.program.structs)]));
                    } else {
                        self.diags.push(
                            Diagnostic::error(format!(
                                "missing initializer for field '{}' of struct '{}'",
                                sf.name, sinfo.name
                            ))
                            .with_code("E0347")
                            .with_label(*span, "field not initialized"),
                        );
                    }
                }
                out
            }
        }
    }

    fn record_slot_ref(&mut self, sid: SlotId) {
        if !self.ref_slots.contains(&sid) {
            self.ref_slots.push(sid);
        }
    }
}

fn join_sig(items: &[SigItem]) -> String {
    items
        .iter()
        .map(|i| i.name.node.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn join_names(items: &[crate::span::Spanned<String>]) -> String {
    items
        .iter()
        .map(|i| i.node.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}
