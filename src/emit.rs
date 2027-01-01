// SPDX-License-Identifier: GPL-3.0-or-later

//! Pass-2 `@assert` evaluation, backpatching, `.rom`/`.rom.sym` emission, and `--map`.

use crate::ast::SectionKind;
use crate::const_eval::{self, AddrTarget, AddressProvider};
use crate::diag::{Diagnostic, DiagnosticBag};
use crate::ir::{CodeBlockIr, CodeOwner, IrItem, IrTarget};
use crate::layout::{CodeOwnerKey, Layout};
use crate::model::{BoundExpr, Program, RomAtom};
use crate::token::IntWidth;
use crate::uxn::{self, Opcode};

struct LayoutAddrProvider<'a> {
    layout: &'a Layout,
}

impl<'a> AddressProvider for LayoutAddrProvider<'a> {
    fn symbol_addr(&self, target: AddrTarget) -> Option<u16> {
        match target {
            AddrTarget::Proc(id) => self.layout.proc_addrs.get(&id).copied(),
            AddrTarget::Vector(id) => self.layout.vector_addrs.get(&id).copied(),
            AddrTarget::Slot(id, off) => self
                .layout
                .slot_addrs
                .get(&id)
                .map(|a| a.wrapping_add(off)),
        }
    }

    fn section_bounds(&self, section: SectionKind) -> Option<(u16, u16)> {
        Some(match section {
            SectionKind::Zp => (self.layout.zp_start, self.layout.zp_end as u16),
            SectionKind::Rom => (self.layout.rom_start, self.layout.rom_end as u16),
            SectionKind::Bss => (self.layout.bss_start as u16, self.layout.bss_end as u16),
        })
    }
}

/// Final binary outputs produced by [`emit`].
#[derive(Debug, Clone)]
pub struct EmitOutput {
    pub rom: Vec<u8>,
    pub sym: Vec<u8>,
}

/// Evaluate Pass-2 `@assert`s, backpatch all instructions, and emit `.rom` and `.rom.sym`.
pub fn emit(
    program: &Program,
    blocks: &[CodeBlockIr],
    layout: &Layout,
    diags: &mut DiagnosticBag,
) -> Option<EmitOutput> {
    let provider = LayoutAddrProvider { layout };

    // 1. Evaluate top-level `@assert`s.
    for (module, assert) in &program.top_asserts {
        let bound = BoundExpr::simple(*module, assert.cond.clone());
        if let Some(cv) = const_eval::eval_expr(program, &bound, Some(&provider), diags)
            && cv.value == 0
        {
            diags.push(
                Diagnostic::error(format!("assertion failed: {}", assert.message))
                    .with_code("E0600")
                    .with_label(assert.span, "assertion evaluated to 0"),
            );
        }
    }

    let rom_len = layout.rom_end - layout.rom_start as usize;
    let mut rom = vec![0u8; rom_len];

    // 2. Emit code blocks.
    for &(blk_idx, start_addr) in &layout.code_order {
        let blk = &blocks[blk_idx];
        let owner_key: CodeOwnerKey = blk.owner.into();
        let mut pc = start_addr as usize;

        for item in &blk.items {
            match item {
                IrItem::Label { .. } => {}
                IrItem::Assert { bound_env, assert } => {
                    if let Some(cv) =
                        const_eval::eval_expr(program, bound_env, Some(&provider), diags)
                        && cv.value == 0
                    {
                        diags.push(
                            Diagnostic::error(format!("assertion failed: {}", assert.message))
                                .with_code("E0600")
                                .with_label(assert.span, "assertion evaluated to 0"),
                        );
                    }
                }
                IrItem::Byte(b) => {
                    write_byte(&mut rom, pc, *b);
                    pc += 1;
                }
                IrItem::Opcode { op, mode, span } => match op.encode(*mode) {
                    Some(b) => {
                        write_byte(&mut rom, pc, b);
                        pc += 1;
                    }
                    None => {
                        diags.push(
                            Diagnostic::error(format!(
                                "invalid mode '.{}' on '{}'",
                                mode.as_suffix(),
                                op.mnemonic()
                            ))
                            .with_code("E0601")
                            .with_label(*span, "invalid opcode mode"),
                        );
                        pc += 1;
                    }
                },
                IrItem::PushBytes { bytes, ret } => {
                    let short = bytes.len() == 2;
                    write_byte(&mut rom, pc, Opcode::encode_lit(short, *ret));
                    pc += 1;
                    for &b in bytes {
                        write_byte(&mut rom, pc, b);
                        pc += 1;
                    }
                }
                IrItem::PushExpr {
                    expr,
                    width,
                    ret,
                    span,
                } => {
                    let lit = Opcode::encode_lit(*width == IntWidth::U16, *ret);
                    write_byte(&mut rom, pc, lit);
                    pc += 1;
                    if let Some(cv) = const_eval::eval_expr(program, expr, Some(&provider), diags)
                        && let Some(checked) =
                            const_eval::coerce_to_width(cv, *width, *span, diags)
                    {
                        match width {
                            IntWidth::U8 => {
                                write_byte(&mut rom, pc, checked.value as u8);
                            }
                            IntWidth::U16 => {
                                let bytes = (checked.value as u16).to_be_bytes();
                                write_byte(&mut rom, pc, bytes[0]);
                                write_byte(&mut rom, pc + 1, bytes[1]);
                            }
                        }
                    }
                    pc += width.byte_size();
                }
                IrItem::PushZpAddr {
                    slot,
                    offset,
                    ret,
                    span,
                } => {
                    write_byte(&mut rom, pc, Opcode::encode_lit(false, *ret));
                    pc += 1;
                    if let Some(&base) = layout.slot_addrs.get(slot) {
                        let addr = base as usize + *offset as usize;
                        if addr > uxn::ZP_END_INCLUSIVE as usize {
                            diags.push(
                                Diagnostic::error(format!(
                                    "zero-page slot path resolves to 0x{addr:04X} (exceeds 0xFF)"
                                ))
                                .with_code("E0602")
                                .with_label(*span, "outside zero page"),
                            );
                        } else {
                            write_byte(&mut rom, pc, addr as u8);
                        }
                    }
                    pc += 1;
                }
                IrItem::PushAddr { target, ret, span } => {
                    write_byte(&mut rom, pc, Opcode::encode_lit(true, *ret));
                    pc += 1;
                    if let Some(addr) = resolve_ir_target(target, owner_key, layout) {
                        let bytes = addr.to_be_bytes();
                        write_byte(&mut rom, pc, bytes[0]);
                        write_byte(&mut rom, pc + 1, bytes[1]);
                    } else {
                        diags.push(
                            Diagnostic::error("unresolved address target (was it eliminated by --dce?)")
                                .with_code("E0603")
                                .with_label(*span, "unresolved target"),
                        );
                    }
                    pc += 2;
                }
                IrItem::PushRel8 { target, ret, span } => {
                    write_byte(&mut rom, pc, Opcode::encode_lit(false, *ret));
                    pc += 1;
                    // Spec §12.2: base is `addr_after_LIT + 1` (for the following 1-byte opcode).
                    let base = (pc + 1 + 1) as i32;
                    if let Some(addr) = resolve_ir_target(target, owner_key, layout) {
                        let delta = addr as i32 - base;
                        if !(-128..=127).contains(&delta) {
                            diags.push(
                                Diagnostic::error(format!(
                                    "`@rel` offset {delta} out of signed 8-bit range (-128..=127)"
                                ))
                                .with_code("E0604")
                                .with_label(*span, "target too far for 8-bit relative offset")
                                .with_help("use `@rel.2` or `@addr` instead"),
                            );
                        } else {
                            write_byte(&mut rom, pc, (delta as i8) as u8);
                        }
                    }
                    pc += 1;
                }
                IrItem::PushRel16 { target, ret, span } => {
                    write_byte(&mut rom, pc, Opcode::encode_lit(true, *ret));
                    pc += 1;
                    // Spec §12.2: base is `addr_after_LIT2`.
                    let base = (pc + 2) as i32;
                    if let Some(addr) = resolve_ir_target(target, owner_key, layout) {
                        let delta = (addr as i32 - base) as u16;
                        let bytes = delta.to_be_bytes();
                        write_byte(&mut rom, pc, bytes[0]);
                        write_byte(&mut rom, pc + 1, bytes[1]);
                    } else {
                        diags.push(
                            Diagnostic::error("unresolved `@rel.2` target")
                                .with_code("E0603")
                                .with_label(*span, "unresolved target"),
                        );
                    }
                    pc += 2;
                }
                IrItem::RawRel8 { target, span } => {
                    let base = (pc + 1) as i32;
                    if let Some(addr) = resolve_ir_target(target, owner_key, layout) {
                        let delta = addr as i32 - base;
                        if !(-128..=127).contains(&delta) {
                            diags.push(
                                Diagnostic::error(format!(
                                    "`@rel` offset {delta} out of signed 8-bit range (-128..=127)"
                                ))
                                .with_code("E0604")
                                .with_label(*span, "target too far"),
                            );
                        } else {
                            write_byte(&mut rom, pc, (delta as i8) as u8);
                        }
                    }
                    pc += 1;
                }
                IrItem::RawRel16 { target, span } => {
                    let base = (pc + 2) as i32;
                    if let Some(addr) = resolve_ir_target(target, owner_key, layout) {
                        let delta = (addr as i32 - base) as u16;
                        let bytes = delta.to_be_bytes();
                        write_byte(&mut rom, pc, bytes[0]);
                        write_byte(&mut rom, pc + 1, bytes[1]);
                    } else {
                        diags.push(
                            Diagnostic::error("unresolved `@rel.2` target")
                                .with_code("E0603")
                                .with_label(*span, "unresolved target"),
                        );
                    }
                    pc += 2;
                }
                IrItem::ImmBranch { kind, target, span } => {
                    write_byte(&mut rom, pc, kind.opcode_byte());
                    let base = (pc + 3) as i32;
                    if let Some(addr) = resolve_ir_target(target, owner_key, layout) {
                        let delta = (addr as i32 - base) as u16;
                        let bytes = delta.to_be_bytes();
                        write_byte(&mut rom, pc + 1, bytes[0]);
                        write_byte(&mut rom, pc + 2, bytes[1]);
                    } else {
                        diags.push(
                            Diagnostic::error(format!(
                                "unresolved branch target for '{}'",
                                kind.mnemonic()
                            ))
                            .with_code("E0603")
                            .with_label(*span, "unresolved target"),
                        );
                    }
                    pc += 3;
                }
                IrItem::ImmBranchRaw { kind, expr, span } => {
                    write_byte(&mut rom, pc, kind.opcode_byte());
                    if let Some(cv) = const_eval::eval_expr(program, expr, Some(&provider), diags)
                        && let Some(checked) =
                            const_eval::coerce_to_width(cv, IntWidth::U16, *span, diags)
                    {
                        let bytes = (checked.value as u16).to_be_bytes();
                        write_byte(&mut rom, pc + 1, bytes[0]);
                        write_byte(&mut rom, pc + 2, bytes[1]);
                    }
                    pc += 3;
                }
                IrItem::RawExpr { expr, span } => {
                    if let Some(cv) = const_eval::eval_expr(program, expr, Some(&provider), diags) {
                        match cv.width.as_int() {
                            Some(IntWidth::U16) => {
                                let bytes = (cv.value as u16).to_be_bytes();
                                write_byte(&mut rom, pc, bytes[0]);
                                write_byte(&mut rom, pc + 1, bytes[1]);
                                pc += 2;
                            }
                            _ => {
                                if cv.value < 0 || cv.value > 0xFF {
                                    diags.push(
                                        Diagnostic::error(format!(
                                            "`@raw` expression {} out of u8 range",
                                            cv.value
                                        ))
                                        .with_code("E0605")
                                        .with_label(*span, "add explicit `u8` or `u16` suffix"),
                                    );
                                } else {
                                    write_byte(&mut rom, pc, cv.value as u8);
                                }
                                pc += 1;
                            }
                        }
                    } else {
                        pc += 1;
                    }
                }
            }
        }
    }

    // 3. Emit `rom` data slots.
    for &(slot_id, start_addr) in &layout.rom_slot_order {
        let slot = &program.slots[slot_id.0 as usize];
        let mut pc = start_addr as usize;
        if let Some(atoms) = &slot.rom_init {
            for atom in atoms {
                match atom {
                    RomAtom::Bytes(bytes) => {
                        for &b in bytes {
                            write_byte(&mut rom, pc, b);
                            pc += 1;
                        }
                    }
                    RomAtom::Expr { expr, width, span } => {
                        if let Some(cv) =
                            const_eval::eval_expr(program, expr, Some(&provider), diags)
                            && let Some(checked) =
                                const_eval::coerce_to_width(cv, *width, *span, diags)
                        {
                            match width {
                                IntWidth::U8 => {
                                    write_byte(&mut rom, pc, checked.value as u8);
                                }
                                IntWidth::U16 => {
                                    let bytes = (checked.value as u16).to_be_bytes();
                                    write_byte(&mut rom, pc, bytes[0]);
                                    write_byte(&mut rom, pc + 1, bytes[1]);
                                }
                            }
                        }
                        pc += width.byte_size();
                    }
                    RomAtom::Rel {
                        module,
                        builtin,
                        short,
                        span,
                    } => {
                        let target_addr = match builtin.args.first() {
                            Some(crate::ast::BuiltinArg::SlotPath(sp)) => {
                                let env = BoundExpr::simple(*module, crate::ast::Expr::Lit {
                                    lit: crate::ast::Literal::Char(0),
                                    span: *span,
                                });
                                const_eval::resolve_addr_target(program, *module, sp, &env, &provider, diags)
                                    .and_then(|t| provider.symbol_addr(t))
                            }
                            _ => {
                                diags.push(
                                    Diagnostic::error("`@rel` in `rom` expects a proc, vector, or slot path")
                                        .with_code("E0212")
                                        .with_label(*span, "invalid `@rel` target"),
                                );
                                None
                            }
                        };
                        let width = if *short { 2usize } else { 1usize };
                        let base = (pc + width) as i32;
                        if let Some(addr) = target_addr {
                            let delta = addr as i32 - base;
                            if *short {
                                let bytes = (delta as u16).to_be_bytes();
                                write_byte(&mut rom, pc, bytes[0]);
                                write_byte(&mut rom, pc + 1, bytes[1]);
                            } else if !(-128..=127).contains(&delta) {
                                diags.push(
                                    Diagnostic::error(format!(
                                        "`@rel` offset {delta} out of signed 8-bit range (-128..=127)"
                                    ))
                                    .with_code("E0604")
                                    .with_label(*span, "target too far"),
                                );
                            } else {
                                write_byte(&mut rom, pc, (delta as i8) as u8);
                            }
                        }
                        pc += width;
                    }
                    RomAtom::RawItem { expr, span } => {
                        if let Some(cv) =
                            const_eval::eval_expr(program, expr, Some(&provider), diags)
                        {
                            match cv.width.as_int() {
                                Some(IntWidth::U16) => {
                                    let bytes = (cv.value as u16).to_be_bytes();
                                    write_byte(&mut rom, pc, bytes[0]);
                                    write_byte(&mut rom, pc + 1, bytes[1]);
                                    pc += 2;
                                }
                                _ => {
                                    if cv.value < 0 || cv.value > 0xFF {
                                        diags.push(
                                            Diagnostic::error(format!(
                                                "`@raw` value {} out of u8 range",
                                                cv.value
                                            ))
                                            .with_code("E0605")
                                            .with_label(*span, "expected u8 or u16"),
                                        );
                                    } else {
                                        write_byte(&mut rom, pc, cv.value as u8);
                                    }
                                    pc += 1;
                                }
                            }
                        } else {
                            pc += 1;
                        }
                    }
                }
            }
        }
    }

    if diags.has_errors() {
        return None;
    }

    // 4. Build Beetbug/`uxndis`-compatible `.rom.sym` file: [addr_hi, addr_lo, utf8..., 0x00].
    let mut sym_records: Vec<(u16, String)> = Vec::new();
    for slot in &program.slots {
        if let Some(&addr) = layout.slot_addrs.get(&slot.id) {
            sym_records.push((addr, slot.sym_name.clone()));
        }
    }
    for &(blk_idx, start_addr) in &layout.code_order {
        let blk = &blocks[blk_idx];
        sym_records.push((start_addr, blk.sym_name.clone()));
        let owner_key: CodeOwnerKey = blk.owner.into();
        for item in &blk.items {
            if let IrItem::Label {
                id,
                sym_name: Some(name),
                ..
            } = item
                && let Some(&addr) = layout.local_labels.get(&(owner_key, *id))
            {
                sym_records.push((addr, name.clone()));
            }
        }
    }
    sym_records.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut sym = Vec::new();
    for (addr, name) in sym_records {
        sym.extend_from_slice(&addr.to_be_bytes());
        sym.extend_from_slice(name.as_bytes());
        sym.push(0);
    }

    Some(EmitOutput { rom, sym })
}

fn write_byte(rom: &mut [u8], addr: usize, byte: u8) {
    let idx = addr - uxn::ROM_BASE as usize;
    if idx < rom.len() {
        rom[idx] = byte;
    }
}

fn resolve_ir_target(target: &IrTarget, owner: CodeOwnerKey, layout: &Layout) -> Option<u16> {
    match target {
        IrTarget::LocalLabel(id) => layout.local_labels.get(&(owner, *id)).copied(),
        IrTarget::Proc(id) => layout.proc_addrs.get(id).copied(),
        IrTarget::Vector(id) => layout.vector_addrs.get(id).copied(),
        IrTarget::Slot(id, off) => layout.slot_addrs.get(id).map(|a| a.wrapping_add(*off)),
    }
}

/// Format the `--map` memory report for stdout.
pub fn format_map(layout: &Layout) -> String {
    let zp_size = layout.zp_end.saturating_sub(layout.zp_start as usize);
    let rom_size = layout.rom_end.saturating_sub(layout.rom_start as usize);
    let bss_size = layout.bss_end.saturating_sub(layout.bss_start);
    let zp_free = 256usize.saturating_sub(zp_size);
    let ram_free = uxn::RAM_SIZE.saturating_sub(layout.bss_end);

    let mut out = String::new();
    out.push_str("section  start   end     size    free\n");
    out.push_str(&format!(
        "zp       0x{:04X}  0x{:04X}  {:>6}  {:>6}\n",
        layout.zp_start, layout.zp_end, zp_size, zp_free
    ));
    out.push_str(&format!(
        "rom      0x{:04X}  0x{:04X}  {:>6}  {:>6}\n",
        layout.rom_start,
        layout.rom_end,
        rom_size,
        uxn::MAX_ROM_SIZE.saturating_sub(rom_size)
    ));
    out.push_str(&format!(
        "bss      0x{:04X}  0x{:04X}  {:>6}  {:>6}\n",
        layout.bss_start, layout.bss_end, bss_size, ram_free
    ));
    for &(sec, start, end, _) in &layout.pinned_ranges {
        out.push_str(&format!(
            "pin:{:<4} 0x{:04X}  0x{:04X}  {:>6}       -\n",
            sec.name(),
            start,
            end,
            end.wrapping_sub(start)
        ));
    }
    out
}

/// Return a short debug label for code owner (unused in production, kept clean).
#[allow(dead_code)]
pub fn owner_kind(owner: CodeOwner) -> &'static str {
    match owner {
        CodeOwner::Proc(_) => "proc",
        CodeOwner::Vector(_) => "vector",
    }
}
