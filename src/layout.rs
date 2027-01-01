// SPDX-License-Identifier: GPL-3.0-or-later

//! Optional dead-code elimination and memory layout (`zp`, `rom`, `bss`, pinned overlays).

use std::collections::{HashMap, HashSet, VecDeque};

use crate::ast::SectionKind;
use crate::diag::{Diagnostic, DiagnosticBag};
use crate::ir::{CodeBlockIr, CodeOwner, IrItem, LabelId};
use crate::model::{PinnedGroupId, ProcId, Program, RomAtom, SlotId, VectorId};
use crate::span::Span;
use crate::uxn;

/// Resolved addresses and section boundaries produced by [`assign_layout`].
#[derive(Debug, Clone)]
pub struct Layout {
    pub proc_addrs: HashMap<ProcId, u16>,
    pub vector_addrs: HashMap<VectorId, u16>,
    pub slot_addrs: HashMap<SlotId, u16>,
    pub local_labels: HashMap<(CodeOwnerKey, LabelId), u16>,
    pub zp_start: u16,
    pub zp_end: usize,
    pub rom_start: u16,
    pub rom_end: usize,
    pub bss_start: usize,
    pub bss_end: usize,
    /// Ordered list of active code blocks and ROM slots as placed in memory.
    pub code_order: Vec<(usize, u16)>, // (index into blocks slice, start addr)
    pub rom_slot_order: Vec<(SlotId, u16)>,
    pub pinned_ranges: Vec<(SectionKind, u16, u16, Span)>, // (sec, start, end, span)
    pub live_procs: HashSet<ProcId>,
    pub live_vectors: HashSet<VectorId>,
    pub live_slots: HashSet<SlotId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodeOwnerKey {
    Proc(ProcId),
    Vector(VectorId),
}

impl From<CodeOwner> for CodeOwnerKey {
    fn from(o: CodeOwner) -> Self {
        match o {
            CodeOwner::Proc(id) => Self::Proc(id),
            CodeOwner::Vector(id) => Self::Vector(id),
        }
    }
}

/// Optional DCE reachability walk starting from all `vector` declarations.
fn compute_live_set(
    program: &Program,
    blocks: &[CodeBlockIr],
    dce: bool,
) -> (HashSet<ProcId>, HashSet<VectorId>, HashSet<SlotId>) {
    if !dce {
        let procs = program.procs.iter().map(|p| p.id).collect();
        let vecs = program.vectors.iter().map(|v| v.id).collect();
        let slots = program.slots.iter().map(|s| s.id).collect();
        return (procs, vecs, slots);
    }

    let mut live_procs = HashSet::new();
    let mut live_vectors = HashSet::new();
    let mut live_slots = HashSet::new();
    let mut proc_queue: VecDeque<usize> = VecDeque::new();
    let mut slot_queue: VecDeque<SlotId> = VecDeque::new();

    for (idx, blk) in blocks.iter().enumerate() {
        if let CodeOwner::Vector(vid) = blk.owner {
            live_vectors.insert(vid);
            proc_queue.push_back(idx);
        }
    }

    while !proc_queue.is_empty() || !slot_queue.is_empty() {
        while let Some(idx) = proc_queue.pop_front() {
            let blk = &blocks[idx];
            for &pid in &blk.referenced_procs {
                if live_procs.insert(pid)
                    && let Some(pidx) = blocks
                        .iter()
                        .position(|b| matches!(b.owner, CodeOwner::Proc(id) if id == pid))
                {
                    proc_queue.push_back(pidx);
                }
            }
            for &vid in &blk.referenced_vectors {
                if live_vectors.insert(vid)
                    && let Some(vidx) = blocks
                        .iter()
                        .position(|b| matches!(b.owner, CodeOwner::Vector(id) if id == vid))
                {
                    proc_queue.push_back(vidx);
                }
            }
            for &sid in &blk.referenced_slots {
                if live_slots.insert(sid) {
                    slot_queue.push_back(sid);
                }
            }
        }

        while let Some(sid) = slot_queue.pop_front() {
            let slot = &program.slots[sid.0 as usize];
            let Some(atoms) = &slot.rom_init else {
                continue;
            };
            let mut r_procs = Vec::new();
            let mut r_vecs = Vec::new();
            let mut r_slots = Vec::new();
            for atom in atoms {
                match atom {
                    RomAtom::Bytes(_) => {}
                    RomAtom::Expr { expr, .. } | RomAtom::RawItem { expr, .. } => {
                        collect_expr_refs(
                            program,
                            expr.module,
                            &expr.expr,
                            &mut r_procs,
                            &mut r_vecs,
                            &mut r_slots,
                        );
                    }
                    RomAtom::Rel {
                        module, builtin, ..
                    } => {
                        collect_builtin_refs(
                            program,
                            *module,
                            builtin,
                            &mut r_procs,
                            &mut r_vecs,
                            &mut r_slots,
                        );
                    }
                }
            }
            for pid in r_procs {
                if live_procs.insert(pid)
                    && let Some(pidx) = blocks
                        .iter()
                        .position(|b| matches!(b.owner, CodeOwner::Proc(id) if id == pid))
                {
                    proc_queue.push_back(pidx);
                }
            }
            for vid in r_vecs {
                if live_vectors.insert(vid)
                    && let Some(vidx) = blocks
                        .iter()
                        .position(|b| matches!(b.owner, CodeOwner::Vector(id) if id == vid))
                {
                    proc_queue.push_back(vidx);
                }
            }
            for target_sid in r_slots {
                if live_slots.insert(target_sid) {
                    slot_queue.push_back(target_sid);
                }
            }
        }
    }

    // Also keep all zp/bss slots (spec Section 13: --dce targets unused procs and rom slots).
    for slot in &program.slots {
        if slot.section != SectionKind::Rom {
            live_slots.insert(slot.id);
        }
    }

    (live_procs, live_vectors, live_slots)
}

fn collect_expr_refs(
    program: &Program,
    module: crate::model::ModuleId,
    expr: &crate::ast::Expr,
    procs: &mut Vec<ProcId>,
    vecs: &mut Vec<VectorId>,
    slots: &mut Vec<SlotId>,
) {
    match expr {
        crate::ast::Expr::Builtin(b) => {
            collect_builtin_refs(program, module, b, procs, vecs, slots);
        }
        crate::ast::Expr::Unary { expr, .. } | crate::ast::Expr::Cast { expr, .. } => {
            collect_expr_refs(program, module, expr, procs, vecs, slots);
        }
        crate::ast::Expr::Binary { lhs, rhs, .. } => {
            collect_expr_refs(program, module, lhs, procs, vecs, slots);
            collect_expr_refs(program, module, rhs, procs, vecs, slots);
        }
        crate::ast::Expr::Lit { .. } | crate::ast::Expr::Ref { .. } => {}
    }
}

fn collect_builtin_refs(
    program: &Program,
    module: crate::model::ModuleId,
    b: &crate::ast::BuiltinCall,
    procs: &mut Vec<ProcId>,
    vecs: &mut Vec<VectorId>,
    slots: &mut Vec<SlotId>,
) {
    if matches!(
        b.name.node,
        crate::ast::BuiltinName::Addr | crate::ast::BuiltinName::Rel
    ) {
        if let Some(crate::ast::BuiltinArg::SlotPath(sp)) = b.args.first()
            && let Ok(Some(sym)) = program.lookup_symbol(
                module,
                sp.root.qualifier.as_ref().map(|q| q.node.as_str()),
                &sp.root.name.node,
            )
        {
            match sym {
                crate::model::SymbolRef::Proc(id) => procs.push(id),
                crate::model::SymbolRef::Vector(id) => vecs.push(id),
                crate::model::SymbolRef::Slot(id) => slots.push(id),
                _ => {}
            }
        }
        return;
    }
    for arg in &b.args {
        if let crate::ast::BuiltinArg::Expr(e) = arg {
            collect_expr_refs(program, module, e, procs, vecs, slots);
        }
    }
}

fn align_up(addr: usize, align: usize) -> usize {
    if align <= 1 {
        addr
    } else {
        (addr + align - 1) & !(align - 1)
    }
}

/// Estimate the byte size of a `rom` slot's initializer.
pub fn rom_slot_size(slot: &crate::model::SlotInfo) -> usize {
    if let Some(atoms) = &slot.rom_init {
        let mut total = 0usize;
        for atom in atoms {
            total += match atom {
                RomAtom::Bytes(b) => b.len(),
                RomAtom::Expr { width, .. } => width.byte_size(),
                RomAtom::RawItem { .. } => 1, // conservative default; exact width enforced in emit
                RomAtom::Rel { short, .. } => if *short { 2 } else { 1 },
            };
        }
        total.max(slot.size)
    } else {
        slot.size
    }
}

/// Assign memory addresses for `zp`, `rom`, `bss`, and pinned overlays.
pub fn assign_layout(
    program: &Program,
    blocks: &[CodeBlockIr],
    dce: bool,
    diags: &mut DiagnosticBag,
) -> Option<Layout> {
    let (live_procs, live_vectors, live_slots) = compute_live_set(program, blocks, dce);

    let mut proc_addrs = HashMap::new();
    let mut vector_addrs = HashMap::new();
    let mut slot_addrs = HashMap::new();
    let mut local_labels = HashMap::new();
    let mut code_order = Vec::new();
    let mut rom_slot_order = Vec::new();

    // 1. Auto-allocated `zp` (0x00..=0xFF).
    let zp_start = uxn::ZP_START as usize;
    let mut zp_cursor = zp_start;
    for slot in &program.slots {
        if slot.section == SectionKind::Zp && slot.pinned_group.is_none() {
            zp_cursor = align_up(zp_cursor, slot.align);
            if zp_cursor + slot.size > uxn::ZP_END_INCLUSIVE as usize + 1 {
                diags.push(
                    Diagnostic::error(format!(
                        "zero-page overflow placing '{}' ({} bytes at 0x{zp_cursor:02X})",
                        slot.name, slot.size
                    ))
                    .with_code("E0501")
                    .with_label(slot.span, "exceeds 0x00..=0xFF"),
                );
                return None;
            }
            slot_addrs.insert(slot.id, zp_cursor as u16);
            zp_cursor += slot.size;
        }
    }
    let zp_end = zp_cursor;

    // 2. Pinned `zp @ ADDR` overlays.
    let mut pinned_ranges: Vec<(SectionKind, u16, u16, Span)> = Vec::new();
    let mut by_group: HashMap<PinnedGroupId, Vec<&crate::model::SlotInfo>> = HashMap::new();
    for slot in &program.slots {
        if let Some(gid) = slot.pinned_group {
            by_group.entry(gid).or_default().push(slot);
        }
    }

    for group in &program.pinned_groups {
        if group.section != SectionKind::Zp {
            continue;
        }
        let start = group.base_addr as usize;
        let mut cursor = start;
        if let Some(slots) = by_group.get(&group.id) {
            for slot in slots {
                cursor = align_up(cursor, slot.align);
                if cursor + slot.size > uxn::ZP_END_INCLUSIVE as usize + 1 {
                    diags.push(
                        Diagnostic::error(format!(
                            "pinned `zp` slot '{}' overflows 0x00..=0xFF",
                            slot.name
                        ))
                        .with_code("E0502")
                        .with_label(slot.span, "exceeds zero-page limit"),
                    );
                    return None;
                }
                slot_addrs.insert(slot.id, cursor as u16);
                cursor += slot.size;
            }
        }
        if start < zp_end && zp_start < cursor {
            diags.push(
                Diagnostic::error(format!(
                    "pinned `zp` block at 0x{start:02X}..0x{cursor:02X} collides with auto-allocated `zp` (0x{zp_start:02X}..0x{zp_end:02X})"
                ))
                .with_code("E0503")
                .with_label(group.span, "overlapping zero-page region"),
            );
        }
        pinned_ranges.push((SectionKind::Zp, start as u16, cursor as u16, group.span));
    }

    // 3. `rom` layout starting at 0x0100 with `vector reset` first.
    let rom_start = uxn::ROM_BASE as usize;
    let mut rom_cursor = rom_start;

    // Place `vector reset` first if present.
    for (idx, blk) in blocks.iter().enumerate() {
        if !blk.is_reset {
            continue;
        }
        if let Some(next) = place_code_block(
            idx,
            blk,
            rom_cursor,
            &mut proc_addrs,
            &mut vector_addrs,
            &mut local_labels,
            &mut code_order,
            diags,
        ) {
            rom_cursor = next;
        }
    }

    // Remaining live vectors and procedures.
    for (idx, blk) in blocks.iter().enumerate() {
        if blk.is_reset {
            continue;
        }
        let is_live = match blk.owner {
            CodeOwner::Proc(id) => live_procs.contains(&id),
            CodeOwner::Vector(id) => live_vectors.contains(&id),
        };
        if !is_live {
            continue;
        }
        if let Some(next) = place_code_block(
            idx,
            blk,
            rom_cursor,
            &mut proc_addrs,
            &mut vector_addrs,
            &mut local_labels,
            &mut code_order,
            diags,
        ) {
            rom_cursor = next;
        }
    }

    // `rom` data slots (live only when `--dce` is enabled).
    for slot in &program.slots {
        if slot.section != SectionKind::Rom || !live_slots.contains(&slot.id) {
            continue;
        }
        rom_cursor = align_up(rom_cursor, slot.align);
        let sz = rom_slot_size(slot);
        if rom_cursor + sz > uxn::RAM_SIZE {
            diags.push(
                Diagnostic::error(format!(
                    "ROM overflow placing '{}' ({sz} bytes at 0x{rom_cursor:04X}; max .rom size is {} bytes)",
                    slot.name,
                    uxn::MAX_ROM_SIZE
                ))
                .with_code("E0504")
                .with_label(slot.span, "exceeds 0xFFFF"),
            );
            return None;
        }
        slot_addrs.insert(slot.id, rom_cursor as u16);
        rom_slot_order.push((slot.id, rom_cursor as u16));
        rom_cursor += sz;
    }
    let rom_end = rom_cursor;

    if rom_end > uxn::RAM_SIZE {
        diags.push(
            Diagnostic::error(format!(
                "ROM size {} bytes exceeds maximum {} bytes",
                rom_end - rom_start,
                uxn::MAX_ROM_SIZE
            ))
            .with_code("E0504"),
        );
        return None;
    }

    // 4. Auto-allocated `bss` immediately after `@end(rom)`.
    let bss_start = rom_end;
    let mut bss_cursor = bss_start;
    for slot in &program.slots {
        if slot.section == SectionKind::Bss && slot.pinned_group.is_none() {
            bss_cursor = align_up(bss_cursor, slot.align);
            if bss_cursor + slot.size > uxn::RAM_SIZE {
                diags.push(
                    Diagnostic::error(format!(
                        "RAM overflow placing `bss` slot '{}' ({} bytes at 0x{bss_cursor:04X})",
                        slot.name, slot.size
                    ))
                    .with_code("E0505")
                    .with_label(slot.span, "exceeds 0xFFFF"),
                );
                return None;
            }
            slot_addrs.insert(slot.id, bss_cursor as u16);
            bss_cursor += slot.size;
        }
    }
    let bss_end = bss_cursor;

    // 5. Pinned `bss @ ADDR` overlays + collision checking.
    for group in &program.pinned_groups {
        if group.section != SectionKind::Bss {
            continue;
        }
        let start = group.base_addr as usize;
        let mut cursor = start;
        if let Some(slots) = by_group.get(&group.id) {
            for slot in slots {
                cursor = align_up(cursor, slot.align);
                if cursor + slot.size > uxn::RAM_SIZE {
                    diags.push(
                        Diagnostic::error(format!(
                            "pinned `bss` slot '{}' overflows 0xFFFF",
                            slot.name
                        ))
                        .with_code("E0506")
                        .with_label(slot.span, "exceeds RAM limit"),
                    );
                    return None;
                }
                slot_addrs.insert(slot.id, cursor as u16);
                cursor += slot.size;
            }
        }
        if start < rom_end && rom_start < cursor {
            diags.push(
                Diagnostic::error(format!(
                    "pinned `bss` block at 0x{start:04X}..0x{cursor:04X} collides with `rom` (0x{rom_start:04X}..0x{rom_end:04X})"
                ))
                .with_code("E0507")
                .with_label(group.span, "overlaps ROM"),
            );
        }
        if start < bss_end && bss_start < cursor {
            diags.push(
                Diagnostic::error(format!(
                    "pinned `bss` block at 0x{start:04X}..0x{cursor:04X} collides with auto-allocated `bss` (0x{bss_start:04X}..0x{bss_end:04X})"
                ))
                .with_code("E0507")
                .with_label(group.span, "overlaps auto-allocated bss"),
            );
        }
        pinned_ranges.push((SectionKind::Bss, start as u16, cursor as u16, group.span));
    }

    // Check pairwise collisions between pinned blocks of the same section.
    for i in 0..pinned_ranges.len() {
        let (sa, a0, a1, spa) = pinned_ranges[i];
        for &(sb, b0, b1, spb) in pinned_ranges.iter().skip(i + 1) {
            if sa == sb && a0 < b1 && b0 < a1 {
                diags.push(
                    Diagnostic::error(format!(
                        "pinned `{}` blocks overlap (0x{a0:04X}..0x{a1:04X} and 0x{b0:04X}..0x{b1:04X})",
                        sa.name()
                    ))
                    .with_code("E0508")
                    .with_label(spb, "overlapping pinned block")
                    .with_secondary_label(spa, "conflicts with this block"),
                );
            }
        }
    }

    if diags.has_errors() {
        return None;
    }

    Some(Layout {
        proc_addrs,
        vector_addrs,
        slot_addrs,
        local_labels,
        zp_start: zp_start as u16,
        zp_end,
        rom_start: rom_start as u16,
        rom_end,
        bss_start,
        bss_end,
        code_order,
        rom_slot_order,
        pinned_ranges,
        live_procs,
        live_vectors,
        live_slots,
    })
}

#[allow(clippy::too_many_arguments)]
fn place_code_block(
    idx: usize,
    blk: &CodeBlockIr,
    start: usize,
    proc_addrs: &mut HashMap<ProcId, u16>,
    vector_addrs: &mut HashMap<VectorId, u16>,
    local_labels: &mut HashMap<(CodeOwnerKey, LabelId), u16>,
    code_order: &mut Vec<(usize, u16)>,
    diags: &mut DiagnosticBag,
) -> Option<usize> {
    let key: CodeOwnerKey = blk.owner.into();
    match blk.owner {
        CodeOwner::Proc(id) => {
            proc_addrs.insert(id, start as u16);
        }
        CodeOwner::Vector(id) => {
            vector_addrs.insert(id, start as u16);
        }
    }
    code_order.push((idx, start as u16));

    let mut pc = start;
    for item in &blk.items {
        if let IrItem::Label { id, .. } = item {
            local_labels.insert((key, *id), pc as u16);
            continue;
        }
        let sz = item.fixed_size().unwrap_or(1);
        pc += sz;
    }

    if pc > uxn::RAM_SIZE {
        diags.push(
            Diagnostic::error(format!(
                "ROM overflow while placing '{}' (ends at 0x{pc:04X})",
                blk.sym_name
            ))
            .with_code("E0504")
            .with_label(blk.span, "exceeds 0xFFFF"),
        );
        return None;
    }

    Some(pc)
}
