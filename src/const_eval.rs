// SPDX-License-Identifier: GPL-3.0-or-later

//! Compile-time expression evaluation matching spec §12.2.

use crate::ast::{BinaryOp, BuiltinArg, BuiltinCall, BuiltinName, Expr, Literal, PathStep, SectionKind, SlotPath, UnaryOp};
use crate::diag::{Diagnostic, DiagnosticBag};
use crate::model::{BoundExpr, ConstVal, LookupError, ModuleId, Program, SymbolRef, TypeInfo, ValWidth};
use crate::span::Span;
use crate::token::IntWidth;

/// Optional Pass-2 callbacks providing final addresses and section bounds.
pub trait AddressProvider {
    fn symbol_addr(&self, target: AddrTarget) -> Option<u16>;
    fn section_bounds(&self, section: SectionKind) -> Option<(u16, u16)>; // (start, end)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddrTarget {
    Proc(crate::model::ProcId),
    Vector(crate::model::VectorId),
    Slot(crate::model::SlotId, u16), // slot + constant byte offset
}

/// Evaluate an expression in pure Pass-1 context (no types, slots, or addresses).
/// Used for `when` conditions and `-d` defines.
pub fn eval_pure(
    expr: &Expr,
    defines: &std::collections::HashMap<String, ConstVal>,
    diags: &mut DiagnosticBag,
) -> Option<ConstVal> {
    match expr {
        Expr::Lit { lit, .. } => Some(eval_literal(*lit)),
        Expr::Ref { path, member, span } => {
            if path.qualifier.is_some() || member.is_some() {
                diags.push(
                    Diagnostic::error("`when` conditions may only use CLI defines and pure constant expressions")
                        .with_code("E0201")
                        .with_label(*span, "not allowed in `when`"),
                );
                return None;
            }
            if let Some(&v) = defines.get(&path.name.node) {
                Some(v)
            } else {
                // Undefined flag in `when DEBUG { ... }` evaluates to 0 (false).
                Some(ConstVal {
                    value: 0,
                    width: ValWidth::Unsized,
                })
            }
        }
        Expr::Unary { op, expr, span } => {
            let v = eval_pure(expr, defines, diags)?;
            eval_unary(*op, v, *span, diags)
        }
        Expr::Cast { expr, target, .. } => {
            let v = eval_pure(expr, defines, diags)?;
            Some(eval_cast(v, *target))
        }
        Expr::Binary { op, lhs, rhs, span } => {
            let l = eval_pure(lhs, defines, diags)?;
            let r = eval_pure(rhs, defines, diags)?;
            eval_binary(*op, l, r, *span, diags)
        }
        Expr::Builtin(b) => {
            diags.push(
                Diagnostic::error(format!(
                    "'@{}' cannot be used in `when` conditions",
                    b.name.node.as_str()
                ))
                .with_code("E0201")
                .with_label(b.span, "not allowed in Pass-1 `when`"),
            );
            None
        }
    }
}

/// Evaluate a compile-time expression against a [`Program`] (and optional Pass-2 addresses).
pub fn eval_expr(
    program: &Program,
    bound: &BoundExpr,
    addrs: Option<&dyn AddressProvider>,
    diags: &mut DiagnosticBag,
) -> Option<ConstVal> {
    eval_inner(program, bound.module, &bound.expr, bound, addrs, diags)
}

fn eval_inner(
    program: &Program,
    module: ModuleId,
    expr: &Expr,
    env: &BoundExpr,
    addrs: Option<&dyn AddressProvider>,
    diags: &mut DiagnosticBag,
) -> Option<ConstVal> {
    match expr {
        Expr::Lit { lit, .. } => Some(eval_literal(*lit)),
        Expr::Ref { path, member, span } => {
            // Check inline proc const parameters first (unqualified only).
            if path.qualifier.is_none()
                && member.is_none()
                && let Some(param) = env.const_env.get(&path.name.node)
            {
                let mut val = eval_expr(program, param, addrs, diags)?;
                if let Some(target) = param.expected_width {
                    val = coerce_to_width(val, target, param.expr.span(), diags)?;
                }
                return Some(val);
            }
            // Check proc-local constants next.
            if path.qualifier.is_none()
                && member.is_none()
                && let Some(&c) = env.local_consts.get(&path.name.node)
            {
                return Some(c);
            }

            let sym = match program.lookup_symbol(module, path.qualifier.as_ref().map(|q| q.node.as_str()), &path.name.node) {
                Ok(Some(s)) => s,
                Ok(None) => {
                    diags.push(
                        Diagnostic::error(format!("unknown symbol '{}'", path.name.node))
                            .with_code("E0202")
                            .with_label(path.span, "not found in scope"),
                    );
                    return None;
                }
                Err(LookupError::UnknownAlias(alias)) => {
                    diags.push(
                        Diagnostic::error(format!("unknown module alias '{alias}'"))
                            .with_code("E0203")
                            .with_label(path.span, "module not imported"),
                    );
                    return None;
                }
                Err(LookupError::PrivateSymbol { alias, name }) => {
                    diags.push(
                        Diagnostic::error(format!("symbol '{alias}::{name}' is private"))
                            .with_code("E0204")
                            .with_label(path.span, "not marked `pub`"),
                    );
                    return None;
                }
            };

            match (sym, member) {
                (SymbolRef::Const { module: cm, index }, None) => {
                    let c = program.get_const(cm, index);
                    Some(ConstVal {
                        value: c.value as i128,
                        width: ValWidth::from_int(c.ty),
                    })
                }
                (SymbolRef::Enum(eid), Some(variant)) => {
                    let info = &program.enums[eid.0 as usize];
                    match info.variants.get(&variant.node) {
                        Some(&val) => Some(ConstVal {
                            value: val as i128,
                            width: ValWidth::from_int(info.backing),
                        }),
                        None => {
                            diags.push(
                                Diagnostic::error(format!(
                                    "enum '{}' has no variant '{}'",
                                    info.name, variant.node
                                ))
                                .with_code("E0205")
                                .with_label(variant.span, "unknown variant"),
                            );
                            None
                        }
                    }
                }
                (SymbolRef::Enum(eid), None) => {
                    let info = &program.enums[eid.0 as usize];
                    diags.push(
                        Diagnostic::error(format!(
                            "enum '{}' cannot be used as a value without a variant",
                            info.name
                        ))
                        .with_code("E0205")
                        .with_label(*span, "expected `Enum.Variant`"),
                    );
                    None
                }
                _ => {
                    diags.push(
                        Diagnostic::error(format!("'{}' is not a compile-time constant", path.name.node))
                            .with_code("E0206")
                            .with_label(*span, "expected constant or enum variant"),
                    );
                    None
                }
            }
        }
        Expr::Unary { op, expr, span } => {
            let v = eval_inner(program, module, expr, env, addrs, diags)?;
            eval_unary(*op, v, *span, diags)
        }
        Expr::Cast { expr, target, .. } => {
            let v = eval_inner(program, module, expr, env, addrs, diags)?;
            Some(eval_cast(v, *target))
        }
        Expr::Binary { op, lhs, rhs, span } => {
            let l = eval_inner(program, module, lhs, env, addrs, diags)?;
            let r = eval_inner(program, module, rhs, env, addrs, diags)?;
            eval_binary(*op, l, r, *span, diags)
        }
        Expr::Builtin(b) => eval_value_builtin(program, module, b, env, addrs, diags),
    }
}

/// Evaluate a value built-in inside an expression context.
/// `@rel` and `@rel.2` are rejected here per spec §12.2 (valid only in direct emission positions).
pub fn eval_value_builtin(
    program: &Program,
    module: ModuleId,
    b: &BuiltinCall,
    env: &BoundExpr,
    addrs: Option<&dyn AddressProvider>,
    diags: &mut DiagnosticBag,
) -> Option<ConstVal> {
    match b.name.node {
        BuiltinName::Rel => {
            diags.push(
                Diagnostic::error("`@rel` and `@rel.2` are only valid in direct emission positions")
                    .with_code("E0210")
                    .with_label(b.span, "depends on instruction PC")
                    .with_help("use `@rel` directly in code, a raw branch operand, a `rom` initializer, or `@raw(...)`"),
            );
            None
        }
        BuiltinName::Port => {
            if !b.mode.is_empty() {
                diags.push(
                    Diagnostic::error("`@port` does not accept mode flags inside expressions")
                        .with_code("E0211")
                        .with_label(b.span, "remove mode flag"),
                );
                return None;
            }
            let Some(BuiltinArg::SlotPath(sp)) = b.args.first() else {
                diags.push(
                    Diagnostic::error("`@port` expects a device field (e.g. `Screen.x`)")
                        .with_code("E0212")
                        .with_label(b.span, "invalid argument"),
                );
                return None;
            };
            let (_, port) = resolve_device_field(program, module, sp, diags)?;
            Some(ConstVal {
                value: port as i128,
                width: ValWidth::U8,
            })
        }
        BuiltinName::Sizeof => {
            let Some(arg) = b.args.first() else {
                diags.push(
                    Diagnostic::error("`@sizeof` expects a type or slot path")
                        .with_code("E0212")
                        .with_label(b.span, "missing argument"),
                );
                return None;
            };
            let size = match arg {
                BuiltinArg::Type(ty) => {
                    let info = resolve_type_readonly(program, module, ty, env, diags)?;
                    info.byte_size(&program.structs)
                }
                BuiltinArg::SlotPath(sp) => {
                    if sp.steps.is_empty()
                        && let Ok(Some(sym)) = program.lookup_symbol(
                            module,
                            sp.root.qualifier.as_ref().map(|q| q.node.as_str()),
                            &sp.root.name.node,
                        )
                    {
                        match sym {
                            SymbolRef::Struct(sid) => program.structs[sid.0 as usize].size,
                            SymbolRef::Enum(eid) => program.enums[eid.0 as usize].backing.byte_size(),
                            SymbolRef::Slot(sid) => program.slots[sid.0 as usize].size,
                            _ => {
                                diags.push(
                                    Diagnostic::error("`@sizeof` expects a type or slot")
                                        .with_code("E0212")
                                        .with_label(sp.span, "not a type or slot"),
                                );
                                return None;
                            }
                        }
                    } else {
                        let (_, _, ty) = resolve_slot_path(program, module, sp, env, addrs, diags)?;
                        ty.byte_size(&program.structs)
                    }
                }
                _ => {
                    diags.push(
                        Diagnostic::error("`@sizeof` expects a type or slot path")
                            .with_code("E0212")
                            .with_label(b.span, "invalid argument"),
                    );
                    return None;
                }
            };
            Some(ConstVal {
                value: size as i128,
                width: ValWidth::U16,
            })
        }
        BuiltinName::Len => {
            let Some(BuiltinArg::SlotPath(sp)) = b.args.first() else {
                diags.push(
                    Diagnostic::error("`@len` expects an array slot or path")
                        .with_code("E0212")
                        .with_label(b.span, "invalid argument"),
                );
                return None;
            };
            let (_, _, ty) = resolve_slot_path(program, module, sp, env, addrs, diags)?;
            match ty {
                TypeInfo::Array { len, .. } => Some(ConstVal {
                    value: len as i128,
                    width: ValWidth::U16,
                }),
                _ => {
                    diags.push(
                        Diagnostic::error("`@len` requires an array slot or array field")
                            .with_code("E0213")
                            .with_label(sp.span, "not an array"),
                    );
                    None
                }
            }
        }
        BuiltinName::Offsetof => {
            if b.args.len() != 2 {
                diags.push(
                    Diagnostic::error("`@offsetof` expects two arguments: `(Struct, field)`")
                        .with_code("E0212")
                        .with_label(b.span, "expected 2 arguments"),
                );
                return None;
            }
            let BuiltinArg::Type(ty) = &b.args[0] else {
                diags.push(
                    Diagnostic::error("`@offsetof` first argument must be a struct type")
                        .with_code("E0212")
                        .with_label(b.span, "expected struct type"),
                );
                return None;
            };
            let BuiltinArg::SlotPath(field_sp) = &b.args[1] else {
                diags.push(
                    Diagnostic::error("`@offsetof` second argument must be a field name")
                        .with_code("E0212")
                        .with_label(b.span, "expected field name"),
                );
                return None;
            };
            let info = resolve_type_readonly(program, module, ty, env, diags)?;
            let TypeInfo::Struct(sid) = info else {
                diags.push(
                    Diagnostic::error("`@offsetof` requires a struct type")
                        .with_code("E0213")
                        .with_label(ty.span(), "not a struct"),
                );
                return None;
            };
            let sinfo = &program.structs[sid.0 as usize];
            match sinfo.find_field(&field_sp.root.name.node) {
                Some(f) => Some(ConstVal {
                    value: f.offset as i128,
                    width: ValWidth::U16,
                }),
                None => {
                    diags.push(
                        Diagnostic::error(format!(
                            "struct '{}' has no field '{}'",
                            sinfo.name, field_sp.root.name.node
                        ))
                        .with_code("E0205")
                        .with_label(field_sp.span, "unknown field"),
                    );
                    None
                }
            }
        }
        BuiltinName::Sft => {
            if b.args.len() != 2 {
                diags.push(
                    Diagnostic::error("`@sft` expects two arguments: `(left, right)`")
                        .with_code("E0212")
                        .with_label(b.span, "expected 2 arguments"),
                );
                return None;
            }
            let (BuiltinArg::Expr(le), BuiltinArg::Expr(re)) = (&b.args[0], &b.args[1]) else {
                diags.push(
                    Diagnostic::error("`@sft` arguments must be constant expressions")
                        .with_code("E0212")
                        .with_label(b.span, "invalid arguments"),
                );
                return None;
            };
            let l = eval_inner(program, module, le, env, addrs, diags)?;
            let r = eval_inner(program, module, re, env, addrs, diags)?;
            if !(0..=15).contains(&l.value) {
                diags.push(
                    Diagnostic::error(format!("`@sft` left shift {} out of range 0..=15", l.value))
                        .with_code("E0214")
                        .with_label(le.span(), "must be in 0..=15"),
                );
                return None;
            }
            if !(0..=15).contains(&r.value) {
                diags.push(
                    Diagnostic::error(format!("`@sft` right shift {} out of range 0..=15", r.value))
                        .with_code("E0214")
                        .with_label(re.span(), "must be in 0..=15"),
                );
                return None;
            }
            Some(ConstVal {
                value: (l.value << 4) | r.value,
                width: ValWidth::U8,
            })
        }
        BuiltinName::Hi | BuiltinName::Lo => {
            let Some(BuiltinArg::Expr(arg)) = b.args.first() else {
                diags.push(
                    Diagnostic::error(format!("`@{}` expects one constant expression", b.name.node.as_str()))
                        .with_code("E0212")
                        .with_label(b.span, "invalid argument"),
                );
                return None;
            };
            let v = eval_inner(program, module, arg, env, addrs, diags)?;
            if !(0..=0xFFFF).contains(&v.value) {
                diags.push(
                    Diagnostic::error(format!(
                        "`@{}` value {} out of range for u16",
                        b.name.node.as_str(),
                        v.value
                    ))
                    .with_code("E0214")
                    .with_label(arg.span(), "must be in 0..=65535"),
                );
                return None;
            }
            let out = if b.name.node == BuiltinName::Hi {
                (v.value >> 8) & 0xFF
            } else {
                v.value & 0xFF
            };
            Some(ConstVal {
                value: out,
                width: ValWidth::U8,
            })
        }
        BuiltinName::Addr => {
            let Some(addrs) = addrs else {
                diags.push(
                    Diagnostic::error("`@addr` is not available during Pass 1")
                        .with_code("E0215")
                        .with_label(b.span, "address not assigned yet"),
                );
                return None;
            };
            let Some(BuiltinArg::SlotPath(sp)) = b.args.first() else {
                diags.push(
                    Diagnostic::error("`@addr` in expressions expects a proc, vector, or slot path")
                        .with_code("E0212")
                        .with_label(b.span, "invalid argument"),
                );
                return None;
            };
            let target = resolve_addr_target(program, module, sp, env, addrs, diags)?;
            let Some(addr) = addrs.symbol_addr(target) else {
                diags.push(
                    Diagnostic::error(format!(
                        "unresolved address for '{}' (was it eliminated by --dce?)",
                        sp.root.name.node
                    ))
                    .with_code("E0603")
                    .with_label(b.span, "no address assigned"),
                );
                return None;
            };
            Some(ConstVal {
                value: addr as i128,
                width: ValWidth::U16,
            })
        }
        BuiltinName::Start | BuiltinName::End | BuiltinName::Size => {
            let Some(addrs) = addrs else {
                diags.push(
                    Diagnostic::error(format!(
                        "`@{}` is not available during Pass 1",
                        b.name.node.as_str()
                    ))
                    .with_code("E0215")
                    .with_label(b.span, "section layout not assigned yet"),
                );
                return None;
            };
            let Some(BuiltinArg::Section(sec, _)) = b.args.first() else {
                diags.push(
                    Diagnostic::error(format!(
                        "`@{}` expects a section name (`zp`, `rom`, or `bss`)",
                        b.name.node.as_str()
                    ))
                    .with_code("E0212")
                    .with_label(b.span, "invalid argument"),
                );
                return None;
            };
            let (start, end) = addrs.section_bounds(*sec)?;
            let value = match b.name.node {
                BuiltinName::Start => start,
                BuiltinName::End => end,
                BuiltinName::Size => end.wrapping_sub(start),
                _ => unreachable!(),
            };
            Some(ConstVal {
                value: value as i128,
                width: ValWidth::U16,
            })
        }
        other => {
            diags.push(
                Diagnostic::error(format!("`@{}` cannot be used as a constant expression", other.as_str()))
                    .with_code("E0216")
                    .with_label(b.span, "not a value built-in"),
            );
            None
        }
    }
}

/// Resolve a `Device.field` reference and return its [`TypeInfo`] and port number.
pub fn resolve_device_field(
    program: &Program,
    module: ModuleId,
    sp: &SlotPath,
    diags: &mut DiagnosticBag,
) -> Option<(TypeInfo, u8)> {
    let sym = match program.lookup_symbol(
        module,
        sp.root.qualifier.as_ref().map(|q| q.node.as_str()),
        &sp.root.name.node,
    ) {
        Ok(Some(s)) => s,
        Ok(None) => {
            diags.push(
                Diagnostic::error(format!("unknown device '{}'", sp.root.name.node))
                    .with_code("E0202")
                    .with_label(sp.root.span, "device not found"),
            );
            return None;
        }
        Err(LookupError::UnknownAlias(alias)) => {
            diags.push(
                Diagnostic::error(format!("unknown module alias '{alias}'"))
                    .with_code("E0203")
                    .with_label(sp.root.span, "module not imported"),
            );
            return None;
        }
        Err(LookupError::PrivateSymbol { alias, name }) => {
            diags.push(
                Diagnostic::error(format!("device '{alias}::{name}' is private"))
                    .with_code("E0204")
                    .with_label(sp.root.span, "not marked `pub`"),
            );
            return None;
        }
    };
    let SymbolRef::Device(did) = sym else {
        diags.push(
            Diagnostic::error(format!("'{}' is not a device", sp.root.name.node))
                .with_code("E0220")
                .with_label(sp.root.span, "expected device"),
        );
        return None;
    };
    let dev = &program.devices[did.0 as usize];
    let Some(PathStep::Field(field_name)) = sp.steps.first() else {
        diags.push(
            Diagnostic::error("expected device field access (`Device.field`)")
                .with_code("E0220")
                .with_label(sp.span, "missing field"),
        );
        return None;
    };
    match dev.find_field(&field_name.node) {
        Some(f) => Some((f.ty.clone(), f.port)),
        None => {
            diags.push(
                Diagnostic::error(format!(
                    "device '{}' has no field '{}'",
                    dev.name, field_name.node
                ))
                .with_code("E0205")
                .with_label(field_name.span, "unknown field"),
            );
            None
        }
    }
}

/// Resolve a slot path (`hero.hp`, `enemies[3].hp`) into `(SlotId, folded_offset, TypeInfo)`.
pub fn resolve_slot_path(
    program: &Program,
    module: ModuleId,
    sp: &SlotPath,
    env: &BoundExpr,
    addrs: Option<&dyn AddressProvider>,
    diags: &mut DiagnosticBag,
) -> Option<(crate::model::SlotId, usize, TypeInfo)> {
    let slot_id = resolve_root_slot(program, module, sp, env, diags)?;
    let slot = &program.slots[slot_id.0 as usize];
    let mut cur_ty = slot.ty.clone();
    let mut offset = 0usize;

    for step in &sp.steps {
        match step {
            PathStep::Field(fname) => {
                let TypeInfo::Struct(sid) = cur_ty else {
                    diags.push(
                        Diagnostic::error(format!("cannot access field '.{}' on non-struct type", fname.node))
                            .with_code("E0221")
                            .with_label(fname.span, "not a struct"),
                    );
                    return None;
                };
                let sinfo = &program.structs[sid.0 as usize];
                let Some(field) = sinfo.find_field(&fname.node) else {
                    diags.push(
                        Diagnostic::error(format!(
                            "struct '{}' has no field '{}'",
                            sinfo.name, fname.node
                        ))
                        .with_code("E0205")
                        .with_label(fname.span, "unknown field"),
                    );
                    return None;
                };
                offset += field.offset;
                cur_ty = field.ty.clone();
            }
            PathStep::Index(idx_expr) => {
                let TypeInfo::Array { elem, len } = cur_ty else {
                    diags.push(
                        Diagnostic::error("cannot index non-array type")
                            .with_code("E0221")
                            .with_label(idx_expr.span(), "not an array"),
                    );
                    return None;
                };
                let idx_val = eval_inner(program, module, idx_expr, env, addrs, diags)?;
                if idx_val.value < 0 || idx_val.value as usize >= len {
                    diags.push(
                        Diagnostic::error(format!(
                            "array index {} out of bounds for length {len}",
                            idx_val.value
                        ))
                        .with_code("E0222")
                        .with_label(idx_expr.span(), format!("must be in 0..{}", len)),
                    );
                    return None;
                }
                let stride = elem.byte_size(&program.structs);
                offset += idx_val.value as usize * stride;
                cur_ty = *elem;
            }
            PathStep::Hole(hspan) => {
                diags.push(
                    Diagnostic::error("`[_]` placeholder is only allowed inside `@elem(...)`")
                        .with_code("E0223")
                        .with_label(*hspan, "unexpected runtime index"),
                );
                return None;
            }
        }
    }

    Some((slot_id, offset, cur_ty))
}

/// Resolve an `@elem(...)` path into `(SlotId, folded_base_offset, stride, elem_ty)`.
pub fn resolve_elem_path(
    program: &Program,
    module: ModuleId,
    sp: &SlotPath,
    env: &BoundExpr,
    addrs: Option<&dyn AddressProvider>,
    diags: &mut DiagnosticBag,
) -> Option<(crate::model::SlotId, usize, usize, TypeInfo)> {
    let slot_id = resolve_root_slot(program, module, sp, env, diags)?;
    let slot = &program.slots[slot_id.0 as usize];
    let mut cur_ty = slot.ty.clone();
    let mut base_offset = 0usize;
    let mut hole_stride: Option<usize> = None;

    for step in &sp.steps {
        match step {
            PathStep::Field(fname) => {
                let TypeInfo::Struct(sid) = cur_ty else {
                    diags.push(
                        Diagnostic::error(format!("cannot access field '.{}' on non-struct type", fname.node))
                            .with_code("E0221")
                            .with_label(fname.span, "not a struct"),
                    );
                    return None;
                };
                let sinfo = &program.structs[sid.0 as usize];
                let Some(field) = sinfo.find_field(&fname.node) else {
                    diags.push(
                        Diagnostic::error(format!(
                            "struct '{}' has no field '{}'",
                            sinfo.name, fname.node
                        ))
                        .with_code("E0205")
                        .with_label(fname.span, "unknown field"),
                    );
                    return None;
                };
                base_offset += field.offset;
                cur_ty = field.ty.clone();
            }
            PathStep::Index(idx_expr) => {
                let TypeInfo::Array { elem, len } = cur_ty else {
                    diags.push(
                        Diagnostic::error("cannot index non-array type")
                            .with_code("E0221")
                            .with_label(idx_expr.span(), "not an array"),
                    );
                    return None;
                };
                let idx_val = eval_inner(program, module, idx_expr, env, addrs, diags)?;
                if idx_val.value < 0 || idx_val.value as usize >= len {
                    diags.push(
                        Diagnostic::error(format!(
                            "array index {} out of bounds for length {len}",
                            idx_val.value
                        ))
                        .with_code("E0222")
                        .with_label(idx_expr.span(), format!("must be in 0..{len}")),
                    );
                    return None;
                }
                base_offset += idx_val.value as usize * elem.byte_size(&program.structs);
                cur_ty = *elem;
            }
            PathStep::Hole(hspan) => {
                if hole_stride.is_some() {
                    diags.push(
                        Diagnostic::error("`@elem` path may contain only one `[_]` placeholder")
                            .with_code("E0223")
                            .with_label(*hspan, "duplicate `[_]`"),
                    );
                    return None;
                }
                let TypeInfo::Array { elem, .. } = cur_ty else {
                    diags.push(
                        Diagnostic::error("`[_]` can only index an array")
                            .with_code("E0221")
                            .with_label(*hspan, "not an array"),
                    );
                    return None;
                };
                hole_stride = Some(elem.byte_size(&program.structs));
                cur_ty = *elem;
            }
        }
    }

    let Some(stride) = hole_stride else {
        diags.push(
            Diagnostic::error("`@elem` path must contain exactly one `[_]` placeholder")
                .with_code("E0223")
                .with_label(sp.span, "missing `[_]`"),
        );
        return None;
    };

    Some((slot_id, base_offset, stride, cur_ty))
}

fn resolve_root_slot(
    program: &Program,
    module: ModuleId,
    sp: &SlotPath,
    env: &BoundExpr,
    diags: &mut DiagnosticBag,
) -> Option<crate::model::SlotId> {
    if sp.root.qualifier.is_none()
        && let Some(&sid) = env.local_slots.get(&sp.root.name.node)
    {
        return Some(sid);
    }
    let sym = match program.lookup_symbol(
        module,
        sp.root.qualifier.as_ref().map(|q| q.node.as_str()),
        &sp.root.name.node,
    ) {
        Ok(Some(s)) => s,
        Ok(None) => {
            diags.push(
                Diagnostic::error(format!("unknown slot '{}'", sp.root.name.node))
                    .with_code("E0202")
                    .with_label(sp.root.span, "not found in scope"),
            );
            return None;
        }
        Err(LookupError::UnknownAlias(alias)) => {
            diags.push(
                Diagnostic::error(format!("unknown module alias '{alias}'"))
                    .with_code("E0203")
                    .with_label(sp.root.span, "module not imported"),
            );
            return None;
        }
        Err(LookupError::PrivateSymbol { alias, name }) => {
            diags.push(
                Diagnostic::error(format!("slot '{alias}::{name}' is private"))
                    .with_code("E0204")
                    .with_label(sp.root.span, "not marked `pub`"),
            );
            return None;
        }
    };
    match sym {
        SymbolRef::Slot(sid) => Some(sid),
        _ => {
            diags.push(
                Diagnostic::error(format!("'{}' is not a memory slot", sp.root.name.node))
                    .with_code("E0220")
                    .with_label(sp.root.span, "expected zp/rom/bss slot"),
            );
            None
        }
    }
}

pub fn resolve_addr_target(
    program: &Program,
    module: ModuleId,
    sp: &SlotPath,
    env: &BoundExpr,
    addrs: &dyn AddressProvider,
    diags: &mut DiagnosticBag,
) -> Option<AddrTarget> {
    if sp.steps.is_empty() {
        if sp.root.qualifier.is_none()
            && let Some(&sid) = env.local_slots.get(&sp.root.name.node)
        {
            return Some(AddrTarget::Slot(sid, 0));
        }
        let sym = match program.lookup_symbol(
            module,
            sp.root.qualifier.as_ref().map(|q| q.node.as_str()),
            &sp.root.name.node,
        ) {
            Ok(Some(s)) => s,
            Ok(None) => {
                diags.push(
                    Diagnostic::error(format!("unknown symbol '{}'", sp.root.name.node))
                        .with_code("E0202")
                        .with_label(sp.root.span, "not found in scope"),
                );
                return None;
            }
            Err(LookupError::UnknownAlias(alias)) => {
                diags.push(
                    Diagnostic::error(format!("unknown module alias '{alias}'"))
                        .with_code("E0203")
                        .with_label(sp.root.span, "module not imported"),
                );
                return None;
            }
            Err(LookupError::PrivateSymbol { alias, name }) => {
                diags.push(
                    Diagnostic::error(format!("symbol '{alias}::{name}' is private"))
                        .with_code("E0204")
                        .with_label(sp.root.span, "not marked `pub`"),
                );
                return None;
            }
        };
        return match sym {
            SymbolRef::Proc(id) => Some(AddrTarget::Proc(id)),
            SymbolRef::Vector(id) => Some(AddrTarget::Vector(id)),
            SymbolRef::Slot(id) => Some(AddrTarget::Slot(id, 0)),
            _ => {
                diags.push(
                    Diagnostic::error(format!("'{}' does not have a memory address", sp.root.name.node))
                        .with_code("E0220")
                        .with_label(sp.root.span, "expected proc, vector, or slot"),
                );
                None
            }
        };
    }

    let (slot_id, offset, _) = resolve_slot_path(program, module, sp, env, Some(addrs), diags)?;
    Some(AddrTarget::Slot(slot_id, offset as u16))
}

fn resolve_type_readonly(
    program: &Program,
    module: ModuleId,
    ty: &crate::ast::TypeExpr,
    env: &BoundExpr,
    diags: &mut DiagnosticBag,
) -> Option<TypeInfo> {
    match ty {
        crate::ast::TypeExpr::Int(w, _) => Some(TypeInfo::Int(*w)),
        crate::ast::TypeExpr::Named(q) => {
            match program.lookup_symbol(
                module,
                q.qualifier.as_ref().map(|a| a.node.as_str()),
                &q.name.node,
            ) {
                Ok(Some(SymbolRef::Struct(sid))) => Some(TypeInfo::Struct(sid)),
                Ok(Some(SymbolRef::Enum(eid))) => {
                    let backing = program.enums[eid.0 as usize].backing;
                    Some(TypeInfo::Enum(eid, backing))
                }
                Ok(_) => {
                    diags.push(
                        Diagnostic::error(format!("'{}' is not a type", q.name.node))
                            .with_code("E0230")
                            .with_label(q.span, "expected struct or enum"),
                    );
                    None
                }
                Err(LookupError::UnknownAlias(alias)) => {
                    diags.push(
                        Diagnostic::error(format!("unknown module alias '{alias}'"))
                            .with_code("E0203")
                            .with_label(q.span, "module not imported"),
                    );
                    None
                }
                Err(LookupError::PrivateSymbol { alias, name }) => {
                    diags.push(
                        Diagnostic::error(format!("type '{alias}::{name}' is private"))
                            .with_code("E0204")
                            .with_label(q.span, "not marked `pub`"),
                    );
                    None
                }
            }
        }
        crate::ast::TypeExpr::Array { elem, len, .. } => {
            let elem_info = resolve_type_readonly(program, module, elem, env, diags)?;
            let len_val = eval_inner(program, module, len, env, None, diags)?;
            if len_val.value <= 0 {
                diags.push(
                    Diagnostic::error("array length must be greater than zero")
                        .with_code("E0231")
                        .with_label(len.span(), "zero-length arrays are disallowed"),
                );
                return None;
            }
            Some(TypeInfo::Array {
                elem: Box::new(elem_info),
                len: len_val.value as usize,
            })
        }
    }
}

fn eval_literal(lit: Literal) -> ConstVal {
    match lit {
        Literal::Int { value, width } => ConstVal {
            value: value as i128,
            width: match width {
                Some(w) => ValWidth::from_int(w),
                None => ValWidth::Unsized,
            },
        },
        Literal::Char(b) => ConstVal {
            value: b as i128,
            width: ValWidth::U8,
        },
    }
}

fn eval_unary(op: UnaryOp, v: ConstVal, span: Span, diags: &mut DiagnosticBag) -> Option<ConstVal> {
    match op {
        UnaryOp::Neg => {
            let val = (-v.value) as i64 as i128;
            if v.width == ValWidth::Unsized {
                Some(ConstVal {
                    value: val,
                    width: ValWidth::Unsized,
                })
            } else {
                let w = v.width.as_int().unwrap();
                diags.push(
                    Diagnostic::error(format!("cannot negate typed {} value without a cast", w.name()))
                        .with_code("E0240")
                        .with_label(span, "use an unsized literal or explicit `as u8`/`as u16`"),
                );
                None
            }
        }
        UnaryOp::BitNot => {
            let value = match v.width {
                ValWidth::U8 => (!v.value) & 0xFF,
                ValWidth::U16 => (!v.value) & 0xFFFF,
                ValWidth::Unsized => (!(v.value as i64)) as i128,
            };
            Some(ConstVal {
                value,
                width: v.width,
            })
        }
        UnaryOp::LogNot => Some(ConstVal {
            value: if v.value == 0 { 1 } else { 0 },
            width: ValWidth::U8,
        }),
    }
}

fn eval_cast(v: ConstVal, target: IntWidth) -> ConstVal {
    let masked = match target {
        IntWidth::U8 => (v.value as i64 as u8) as i128,
        IntWidth::U16 => (v.value as i64 as u16) as i128,
    };
    ConstVal {
        value: masked,
        width: ValWidth::from_int(target),
    }
}

fn eval_binary(
    op: BinaryOp,
    lhs: ConstVal,
    rhs: ConstVal,
    span: Span,
    diags: &mut DiagnosticBag,
) -> Option<ConstVal> {
    // Disallow mixing explicit u8 and u16 operands without a cast (spec §12.2).
    if let (Some(lw), Some(rw)) = (lhs.width.as_int(), rhs.width.as_int())
        && lw != rw
        && !matches!(op, BinaryOp::LogAnd | BinaryOp::LogOr | BinaryOp::Shl | BinaryOp::Shr)
    {
        diags.push(
            Diagnostic::error(format!(
                "cannot mix {} and {} operands in constant expression",
                lw.name(),
                rw.name()
            ))
            .with_code("E0241")
            .with_label(span, "add an explicit `as u8` or `as u16` cast"),
        );
        return None;
    }

    let width = match op {
        BinaryOp::Eq
        | BinaryOp::Neq
        | BinaryOp::Lt
        | BinaryOp::LtEq
        | BinaryOp::Gt
        | BinaryOp::GtEq
        | BinaryOp::LogAnd
        | BinaryOp::LogOr => ValWidth::U8,
        BinaryOp::Shl | BinaryOp::Shr => lhs.width,
        _ => match (lhs.width, rhs.width) {
            (ValWidth::Unsized, r) => r,
            (l, _) => l,
        },
    };

    let l = lhs.value as i64;
    let r = rhs.value as i64;

    let value = match op {
        BinaryOp::Add => l.wrapping_add(r) as i128,
        BinaryOp::Sub => l.wrapping_sub(r) as i128,
        BinaryOp::Mul => l.wrapping_mul(r) as i128,
        BinaryOp::Div => {
            if r == 0 {
                diags.push(
                    Diagnostic::error("division by zero in constant expression")
                        .with_code("E0242")
                        .with_label(span, "divisor is zero"),
                );
                return None;
            }
            l.wrapping_div(r) as i128
        }
        BinaryOp::Mod => {
            if r == 0 {
                diags.push(
                    Diagnostic::error("modulo by zero in constant expression")
                        .with_code("E0242")
                        .with_label(span, "divisor is zero"),
                );
                return None;
            }
            l.wrapping_rem(r) as i128
        }
        BinaryOp::Shl => {
            if !(0..64).contains(&r) {
                diags.push(
                    Diagnostic::error("shift amount out of range 0..64")
                        .with_code("E0242")
                        .with_label(span, "invalid shift count"),
                );
                return None;
            }
            l.wrapping_shl(r as u32) as i128
        }
        BinaryOp::Shr => {
            if !(0..64).contains(&r) {
                diags.push(
                    Diagnostic::error("shift amount out of range 0..64")
                        .with_code("E0242")
                        .with_label(span, "invalid shift count"),
                );
                return None;
            }
            l.wrapping_shr(r as u32) as i128
        }
        BinaryOp::Lt => (l < r) as i128,
        BinaryOp::LtEq => (l <= r) as i128,
        BinaryOp::Gt => (l > r) as i128,
        BinaryOp::GtEq => (l >= r) as i128,
        BinaryOp::Eq => (l == r) as i128,
        BinaryOp::Neq => (l != r) as i128,
        BinaryOp::BitAnd => (l & r) as i128,
        BinaryOp::BitXor => (l ^ r) as i128,
        BinaryOp::BitOr => (l | r) as i128,
        BinaryOp::LogAnd => ((l != 0) && (r != 0)) as i128,
        BinaryOp::LogOr => ((l != 0) || (r != 0)) as i128,
    };

    Some(ConstVal { value, width })
}

/// Check that `val` fits in `target` width (and does not conflict with an explicit mismatched width).
pub fn coerce_to_width(
    val: ConstVal,
    target: IntWidth,
    span: Span,
    diags: &mut DiagnosticBag,
) -> Option<ConstVal> {
    if let Some(actual) = val.width.as_int()
        && actual != target
    {
        diags.push(
            Diagnostic::error(format!(
                "expected {}, found {}",
                target.name(),
                actual.name()
            ))
            .with_code("E0243")
            .with_label(span, format!("use `as {}` if intentional", target.name())),
        );
        return None;
    }
    if val.value < 0 || val.value > target.max_value() as i128 {
        diags.push(
            Diagnostic::error(format!(
                "value {} out of range for {}",
                val.value,
                target.name()
            ))
            .with_code("E0244")
            .with_label(span, format!("must be in 0..={}", target.max_value())),
        );
        return None;
    }
    Some(ConstVal {
        value: val.value,
        width: ValWidth::from_int(target),
    })
}
