// SPDX-License-Identifier: GPL-3.0-or-later

//! Pass 1: module loading, `when` pruning, dependency-ordered type/const/slot resolution.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::ast::*;
use crate::cli::DefineArg;
use crate::const_eval;
use crate::diag::{Diagnostic, DiagnosticBag, WarningKind};
use crate::lexer::lex;
use crate::model::*;
use crate::parser::parse_module;
use crate::source::SourceMap;
use crate::span::{FileId, Span};
use crate::token::IntWidth;
use crate::uxn;

/// Options controlling Pass 1.
pub struct Pass1Options<'a> {
    pub root_path: &'a Path,
    pub include_dirs: &'a [PathBuf],
    pub defines: &'a [DefineArg],
    pub require_reset: bool,
    pub verbose: bool,
}

/// Raw parsed module alongside its import edges prior to resolution.
struct ParsedModule {
    id: ModuleId,
    file: FileId,
    name: String,
    ast: Module,
    import_edges: Vec<(String, ModuleId, Span)>, // (alias, target, span)
}

/// Pending top-level declarations collected after `when` pruning.
struct PendingDecls {
    consts: HashMap<(ModuleId, String), PendingConst>,
    structs: HashMap<(ModuleId, String), PendingStruct>,
    enums: HashMap<(ModuleId, String), PendingEnum>,
    devices: HashMap<(ModuleId, String), PendingDevice>,
    slots: Vec<PendingSlot>,
    pinned_bases: Vec<(PinnedGroupId, ModuleId, Expr)>,
}

struct PendingConst {
    is_pub: bool,
    decl: ConstDecl,
    module_const_index: usize,
}

struct PendingStruct {
    id: StructId,
    is_pub: bool,
    decl: StructDecl,
}

struct PendingEnum {
    id: EnumId,
    is_pub: bool,
    decl: EnumDecl,
}

struct PendingDevice {
    id: DeviceId,
    is_pub: bool,
    decl: DeviceDecl,
}

struct PendingSlot {
    id: SlotId,
    module: ModuleId,
    section: SectionKind,
    pinned_group: Option<PinnedGroupId>,
    is_pub: bool,
    item: SectionItem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolveState {
    Visiting,
    Done,
}

/// Run Pass 1 starting from `opts.root_path`, returning the resolved [`Program`].
pub fn run(
    sources: &mut SourceMap,
    opts: &Pass1Options<'_>,
    diags: &mut DiagnosticBag,
) -> Option<Program> {
    // 1. Parse CLI `-d` defines.
    let defines = parse_defines(opts.defines, diags);
    if diags.has_errors() {
        return None;
    }

    // 2. Load module DAG in topological order.
    let mut loader = Loader {
        sources,
        include_dirs: opts.include_dirs,
        diags,
        parsed: Vec::new(),
        by_file: HashMap::new(),
        visiting: Vec::new(),
        verbose: opts.verbose,
    };
    let root_file = match loader.sources.load_file(opts.root_path) {
        Ok(id) => id,
        Err(err) => {
            loader.diags.push(
                Diagnostic::error(format!(
                    "failed to read '{}': {err}",
                    opts.root_path.display()
                ))
                .with_code("E0010"),
            );
            return None;
        }
    };
    let root_id = loader.load_module(root_file, None)?;
    if loader.diags.has_errors() {
        return None;
    }
    let parsed_modules = loader.parsed;

    // 3. Build skeleton Program + prune top-level `when` blocks.
    let mut program = Program {
        root_module: root_id,
        modules: Vec::with_capacity(parsed_modules.len()),
        structs: Vec::new(),
        enums: Vec::new(),
        devices: Vec::new(),
        pinned_groups: Vec::new(),
        slots: Vec::new(),
        procs: Vec::new(),
        vectors: Vec::new(),
        inline_procs: Vec::new(),
        top_asserts: Vec::new(),
        perm_explains: Vec::new(),
        defines: defines.clone(),
    };

    for pm in &parsed_modules {
        let mut imports = HashMap::new();
        for (alias, target, _) in &pm.import_edges {
            imports.insert(alias.clone(), *target);
        }
        program.modules.push(ModuleInfo {
            id: pm.id,
            file: pm.file,
            name: pm.name.clone(),
            imports,
            symbols: HashMap::new(),
            consts: Vec::new(),
        });
    }

    let mut pending = PendingDecls {
        consts: HashMap::new(),
        structs: HashMap::new(),
        enums: HashMap::new(),
        devices: HashMap::new(),
        slots: Vec::new(),
        pinned_bases: Vec::new(),
    };

    for pm in parsed_modules {
        let mut active = Vec::new();
        prune_top_when(pm.ast.decls, &defines, diags, &mut active);
        register_module_decls(pm.id, &pm.name, active, &mut program, &mut pending, diags);
    }

    // Reserve placeholder slots so IDs stay dense and stable during recursive resolution.
    let placeholder_span = Span::new(root_file, 0, 0);
    program.structs = vec![
        StructInfo {
            module: root_id,
            name: String::new(),
            is_pub: false,
            fields: Vec::new(),
            size: 0,
            span: placeholder_span,
        };
        pending.structs.len()
    ];
    program.enums = vec![
        EnumInfo {
            module: root_id,
            name: String::new(),
            is_pub: false,
            backing: IntWidth::U8,
            variants: BTreeMap::new(),
            span: placeholder_span,
        };
        pending.enums.len()
    ];
    program.devices = vec![
        DeviceInfo {
            module: root_id,
            name: String::new(),
            is_pub: false,
            base_port: 0,
            size: 0,
            fields: Vec::new(),
            span: placeholder_span,
        };
        pending.devices.len()
    ];
    program.slots = vec![
        SlotInfo {
            id: SlotId(0),
            module: root_id,
            section: SectionKind::Zp,
            pinned_group: None,
            sym_name: String::new(),
            name: String::new(),
            is_pub: false,
            is_local: false,
            align: 1,
            ty: TypeInfo::Int(IntWidth::U8),
            size: 0,
            rom_init: None,
            span: placeholder_span,
        };
        pending.slots.len()
    ];

    // 4. Dependency-ordered resolution of enums, structs, devices, consts, and slots.
    let mut resolver = Resolver {
        program: &mut program,
        pending: &pending,
        sources,
        diags,
        enum_state: HashMap::new(),
        struct_state: HashMap::new(),
        device_state: HashMap::new(),
        const_state: HashMap::new(),
        slot_state: HashMap::new(),
    };

    let enum_keys: Vec<_> = pending.enums.keys().cloned().collect();
    for key in enum_keys {
        resolver.resolve_enum(key);
    }
    let const_keys: Vec<_> = pending.consts.keys().cloned().collect();
    for key in const_keys {
        resolver.resolve_const(key);
    }
    for (gid, module, base_expr) in &pending.pinned_bases {
        resolver.ensure_expr_deps(*module, base_expr);
        let bound = BoundExpr::simple(*module, base_expr.clone());
        let Some(cv) = const_eval::eval_expr(resolver.program, &bound, None, resolver.diags) else {
            continue;
        };
        let sec = resolver.program.pinned_groups[gid.0 as usize].section;
        let (min, max) = match sec {
            SectionKind::Zp => (uxn::ZP_START as i128, uxn::ZP_END_INCLUSIVE as i128),
            SectionKind::Bss => (uxn::ROM_BASE as i128, 0xFFFFi128),
            SectionKind::Rom => continue,
        };
        if cv.value < min || cv.value > max {
            resolver.diags.push(
                Diagnostic::error(format!(
                    "pinned `{}` base address 0x{:X} out of range 0x{min:02X}..=0x{max:04X}",
                    sec.name(),
                    cv.value
                ))
                .with_code("E0325")
                .with_label(base_expr.span(), "address out of section bounds"),
            );
            continue;
        }
        resolver.program.pinned_groups[gid.0 as usize].base_addr = cv.value as u16;
    }
    let struct_keys: Vec<_> = pending.structs.keys().cloned().collect();
    for key in struct_keys {
        resolver.resolve_struct(key);
    }
    let device_keys: Vec<_> = pending.devices.keys().cloned().collect();
    for key in device_keys {
        resolver.resolve_device(key);
    }
    for idx in 0..pending.slots.len() {
        resolver.resolve_slot(idx);
    }

    // 5. Device size & overlap warnings.
    check_device_warnings(&program, diags);

    // 6. Validate `vector reset` uniqueness and presence (when assembling a ROM).
    let reset_count = program.vectors.iter().filter(|v| v.is_reset).count();
    if reset_count > 1 {
        for v in program.vectors.iter().filter(|v| v.is_reset).skip(1) {
            diags.push(
                Diagnostic::error("duplicate `vector reset` declaration")
                    .with_code("E0305")
                    .with_label(v.span, "only one `vector reset` is allowed"),
            );
        }
    } else if opts.require_reset && reset_count == 0 {
        diags.push(
            Diagnostic::error("missing `vector reset` entry point")
                .with_code("E0306")
                .with_help("define `vector reset { ... }` in the root module, or use `tulip check` for library modules"),
        );
    }

    if diags.has_errors() {
        return None;
    }

    Some(program)
}

fn parse_defines(defines: &[DefineArg], diags: &mut DiagnosticBag) -> HashMap<String, ConstVal> {
    let mut out = HashMap::new();
    for def in defines {
        let val = match &def.value {
            None => 1i128,
            Some(raw) => {
                let parsed = if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
                    i128::from_str_radix(&hex.replace('_', ""), 16)
                } else if let Some(bin) = raw.strip_prefix("0b").or_else(|| raw.strip_prefix("0B")) {
                    i128::from_str_radix(&bin.replace('_', ""), 2)
                } else {
                    raw.replace('_', "").parse::<i128>()
                };
                match parsed {
                    Ok(v) => v,
                    Err(_) => {
                        diags.push(
                            Diagnostic::error(format!(
                                "invalid integer value '{}' for -d {}",
                                raw, def.name
                            ))
                            .with_code("E0011"),
                        );
                        continue;
                    }
                }
            }
        };
        out.insert(
            def.name.clone(),
            ConstVal {
                value: val,
                width: ValWidth::Unsized,
            },
        );
    }
    out
}

struct Loader<'a> {
    sources: &'a mut SourceMap,
    include_dirs: &'a [PathBuf],
    diags: &'a mut DiagnosticBag,
    parsed: Vec<ParsedModule>,
    by_file: HashMap<FileId, ModuleId>,
    visiting: Vec<FileId>,
    verbose: bool,
}

impl<'a> Loader<'a> {
    fn load_module(&mut self, file: FileId, import_span: Option<Span>) -> Option<ModuleId> {
        if let Some(&id) = self.by_file.get(&file) {
            return Some(id);
        }
        if self.visiting.contains(&file) {
            let chain: Vec<String> = self
                .visiting
                .iter()
                .map(|&f| self.sources.get(f).display_name.clone())
                .chain(std::iter::once(self.sources.get(file).display_name.clone()))
                .collect();
            let mut diag = Diagnostic::error(format!("circular import detected: {}", chain.join(" -> ")))
                .with_code("E0120");
            if let Some(span) = import_span {
                diag = diag.with_label(span, "cycle closes here");
            }
            self.diags.push(diag);
            return None;
        }

        if self.verbose {
            eprintln!("tulip: parse {}", self.sources.get(file).display_name);
        }

        self.visiting.push(file);
        let text = self.sources.get(file).text.clone();
        let tokens = lex(file, &text, self.diags);
        let ast = parse_module(&tokens, self.diags)?;

        let mut import_edges = Vec::new();
        let mut seen_aliases: HashMap<String, Span> = HashMap::new();

        for imp in &ast.imports {
            let alias = match &imp.alias {
                Some(a) => a.node.clone(),
                None => {
                    let stem = Path::new(&imp.path)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("");
                    if !is_valid_ident(stem) {
                        self.diags.push(
                            Diagnostic::error(format!(
                                "cannot derive module alias from '{}'; add `as <alias>`",
                                imp.path
                            ))
                            .with_code("E0121")
                            .with_label(imp.path_span, "filename stem is not a valid identifier"),
                        );
                        continue;
                    }
                    stem.to_string()
                }
            };

            if let Some(&prev) = seen_aliases.get(&alias) {
                self.diags.push(
                    Diagnostic::error(format!("duplicate import alias '{alias}'"))
                        .with_code("E0122")
                        .with_label(imp.span, "redefined here")
                        .with_secondary_label(prev, "previously imported here"),
                );
                continue;
            }
            seen_aliases.insert(alias.clone(), imp.span);

            let Some(resolved_path) = self.sources.resolve_import(file, &imp.path, self.include_dirs) else {
                self.diags.push(
                    Diagnostic::error(format!("cannot find imported file '{}'", imp.path))
                        .with_code("E0123")
                        .with_label(imp.path_span, "file not found"),
                );
                continue;
            };

            let target_file = match self.sources.load_file(&resolved_path) {
                Ok(id) => id,
                Err(err) => {
                    self.diags.push(
                        Diagnostic::error(format!(
                            "failed to read '{}': {err}",
                            resolved_path.display()
                        ))
                        .with_code("E0010")
                        .with_label(imp.path_span, "unreadable import"),
                    );
                    continue;
                }
            };

            if let Some(target_mod) = self.load_module(target_file, Some(imp.span)) {
                import_edges.push((alias, target_mod, imp.span));
            }
        }

        self.visiting.pop();

        let id = ModuleId(self.parsed.len() as u32);
        let name = self
            .sources
            .get(file)
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("module")
            .to_string();

        self.by_file.insert(file, id);
        self.parsed.push(ParsedModule {
            id,
            file,
            name,
            ast,
            import_edges,
        });
        Some(id)
    }
}

fn is_valid_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn prune_top_when(
    decls: Vec<TopDecl>,
    defines: &HashMap<String, ConstVal>,
    diags: &mut DiagnosticBag,
    out: &mut Vec<TopDecl>,
) {
    for decl in decls {
        match decl {
            TopDecl::When(w) => {
                if let Some(val) = const_eval::eval_pure(&w.cond, defines, diags) {
                    if val.value != 0 {
                        prune_top_when(w.then_decls, defines, diags, out);
                    } else {
                        prune_top_when(w.else_decls, defines, diags, out);
                    }
                }
            }
            other => out.push(other),
        }
    }
}

fn insert_symbol(
    program: &mut Program,
    module: ModuleId,
    name: &str,
    sym: SymbolRef,
    span: Span,
    diags: &mut DiagnosticBag,
) -> bool {
    let symbols = &mut program.modules[module.0 as usize].symbols;
    if symbols.contains_key(name) {
        diags.push(
            Diagnostic::error(format!("duplicate declaration '{name}' in module"))
                .with_code("E0300")
                .with_label(span, "redefined here"),
        );
        return false;
    }
    symbols.insert(name.to_string(), sym);
    true
}

fn mangle_module_sym(mod_name: &str, name: &str, is_pub: bool) -> String {
    if is_pub {
        format!("{mod_name}::{name}")
    } else {
        format!("{mod_name}::__{name}")
    }
}

fn register_module_decls(
    module: ModuleId,
    mod_name: &str,
    decls: Vec<TopDecl>,
    program: &mut Program,
    pending: &mut PendingDecls,
    diags: &mut DiagnosticBag,
) {
    for decl in decls {
        match decl {
            TopDecl::When(_) => unreachable!("already pruned"),
            TopDecl::Assert(a) => program.top_asserts.push((module, a)),
            TopDecl::Const { is_pub, decl, span } => {
                let idx = program.modules[module.0 as usize].consts.len();
                let name = decl.name.node.clone();
                if insert_symbol(
                    program,
                    module,
                    &name,
                    SymbolRef::Const { module, index: idx },
                    span,
                    diags,
                ) {
                    program.modules[module.0 as usize].consts.push(ConstInfo {
                        module,
                        name: name.clone(),
                        is_pub,
                        ty: IntWidth::U8,
                        value: 0,
                        span: decl.span,
                    });
                    pending.consts.insert(
                        (module, name),
                        PendingConst {
                            is_pub,
                            decl,
                            module_const_index: idx,
                        },
                    );
                }
            }
            TopDecl::Struct { is_pub, decl, span } => {
                let id = StructId(pending.structs.len() as u32);
                let name = decl.name.node.clone();
                if insert_symbol(program, module, &name, SymbolRef::Struct(id), span, diags) {
                    pending
                        .structs
                        .insert((module, name), PendingStruct { id, is_pub, decl });
                }
            }
            TopDecl::Enum { is_pub, decl, span } => {
                let id = EnumId(pending.enums.len() as u32);
                let name = decl.name.node.clone();
                if insert_symbol(program, module, &name, SymbolRef::Enum(id), span, diags) {
                    pending
                        .enums
                        .insert((module, name), PendingEnum { id, is_pub, decl });
                }
            }
            TopDecl::Device { is_pub, decl, span } => {
                let id = DeviceId(pending.devices.len() as u32);
                let name = decl.name.node.clone();
                if insert_symbol(program, module, &name, SymbolRef::Device(id), span, diags) {
                    pending
                        .devices
                        .insert((module, name), PendingDevice { id, is_pub, decl });
                }
            }
            TopDecl::Section { is_pub, decl, .. } => {
                let pinned_group = if let Some(base_expr) = decl.pinned_base {
                    let gid = PinnedGroupId(program.pinned_groups.len() as u32);
                    program.pinned_groups.push(PinnedGroup {
                        id: gid,
                        section: decl.kind,
                        base_addr: 0,
                        span: base_expr.span(),
                    });
                    pending.pinned_bases.push((gid, module, base_expr));
                    Some(gid)
                } else {
                    None
                };
                for item in decl.items {
                    let slot_pub = is_pub || item.is_pub;
                    let id = SlotId(pending.slots.len() as u32);
                    let name = item.name.node.clone();
                    if insert_symbol(
                        program,
                        module,
                        &name,
                        SymbolRef::Slot(id),
                        item.name.span,
                        diags,
                    ) {
                        pending.slots.push(PendingSlot {
                            id,
                            module,
                            section: decl.kind,
                            pinned_group,
                            is_pub: slot_pub,
                            item,
                        });
                    }
                }
            }
            TopDecl::Proc { is_pub, decl, span } => {
                let id = ProcId(program.procs.len() as u32);
                let name = decl.name.node.clone();
                let sym_name = mangle_module_sym(mod_name, &name, is_pub);
                if insert_symbol(program, module, &name, SymbolRef::Proc(id), span, diags) {
                    program.procs.push(ProcInfo {
                        id,
                        module,
                        name,
                        sym_name,
                        is_pub,
                        sig: decl.sig,
                        body: decl.body,
                        local_slots: HashMap::new(),
                        local_consts: HashMap::new(),
                        span: decl.span,
                    });
                }
            }
            TopDecl::InlineProc { is_pub, decl, span } => {
                let id = InlineProcId(program.inline_procs.len() as u32);
                let name = decl.name.node.clone();
                if insert_symbol(
                    program,
                    module,
                    &name,
                    SymbolRef::InlineProc(id),
                    span,
                    diags,
                ) {
                    program.inline_procs.push(InlineProcInfo {
                        id,
                        module,
                        name,
                        is_pub,
                        decl,
                    });
                }
            }
            TopDecl::Vector { is_pub, decl, span } => {
                let id = VectorId(program.vectors.len() as u32);
                let name = decl.name.node.clone();
                let is_reset = module == program.root_module && name == "reset";
                let sym_name = mangle_module_sym(mod_name, &name, is_pub || is_reset);
                if insert_symbol(program, module, &name, SymbolRef::Vector(id), span, diags) {
                    program.vectors.push(VectorInfo {
                        id,
                        module,
                        name,
                        sym_name,
                        is_pub,
                        is_reset,
                        body: decl.body,
                        local_slots: HashMap::new(),
                        local_consts: HashMap::new(),
                        span: decl.span,
                    });
                }
            }
        }
    }
}

struct Resolver<'a> {
    program: &'a mut Program,
    pending: &'a PendingDecls,
    sources: &'a SourceMap,
    diags: &'a mut DiagnosticBag,
    enum_state: HashMap<(ModuleId, String), ResolveState>,
    struct_state: HashMap<(ModuleId, String), ResolveState>,
    device_state: HashMap<(ModuleId, String), ResolveState>,
    const_state: HashMap<(ModuleId, String), ResolveState>,
    slot_state: HashMap<usize, ResolveState>,
}

impl<'a> Resolver<'a> {
    fn resolve_enum(&mut self, key: (ModuleId, String)) -> Option<EnumId> {
        let pe = self.pending.enums.get(&key)?;
        match self.enum_state.get(&key) {
            Some(ResolveState::Done) => return Some(pe.id),
            Some(ResolveState::Visiting) => {
                self.diags.push(
                    Diagnostic::error(format!("cyclic dependency while resolving enum '{}'", key.1))
                        .with_code("E0310")
                        .with_label(pe.decl.span, "cycle involves this enum"),
                );
                return None;
            }
            None => {}
        }
        self.enum_state.insert(key.clone(), ResolveState::Visiting);

        let backing = pe.decl.backing;
        let mut variants = BTreeMap::new();
        let mut next_val: i128 = 0;

        for item in &pe.decl.items {
            if variants.contains_key(&item.name.node) {
                self.diags.push(
                    Diagnostic::error(format!(
                        "duplicate variant '{}' in enum '{}'",
                        item.name.node, key.1
                    ))
                    .with_code("E0311")
                    .with_label(item.name.span, "duplicate variant"),
                );
                continue;
            }
            let val = if let Some(expr) = &item.value {
                self.ensure_expr_deps(key.0, expr);
                let bound = BoundExpr::simple(key.0, expr.clone());
                let Some(cv) = const_eval::eval_expr(self.program, &bound, None, self.diags) else {
                    continue;
                };
                let Some(checked) = const_eval::coerce_to_width(cv, backing, expr.span(), self.diags) else {
                    continue;
                };
                checked.value
            } else {
                if next_val < 0 || next_val > backing.max_value() as i128 {
                    self.diags.push(
                        Diagnostic::error(format!(
                            "enum variant '{}' value {} overflows {}",
                            item.name.node,
                            next_val,
                            backing.name()
                        ))
                        .with_code("E0312")
                        .with_label(item.name.span, "auto-increment overflow"),
                    );
                    continue;
                }
                next_val
            };
            variants.insert(item.name.node.clone(), val as u16);
            next_val = val + 1;
        }

        self.program.enums[pe.id.0 as usize] = EnumInfo {
            module: key.0,
            name: pe.decl.name.node.clone(),
            is_pub: pe.is_pub,
            backing,
            variants,
            span: pe.decl.span,
        };
        self.enum_state.insert(key, ResolveState::Done);
        Some(pe.id)
    }

    fn resolve_const(&mut self, key: (ModuleId, String)) -> Option<ConstVal> {
        let pc = self.pending.consts.get(&key)?;
        match self.const_state.get(&key) {
            Some(ResolveState::Done) => {
                let c = self.program.get_const(key.0, pc.module_const_index);
                return Some(ConstVal {
                    value: c.value as i128,
                    width: ValWidth::from_int(c.ty),
                });
            }
            Some(ResolveState::Visiting) => {
                self.diags.push(
                    Diagnostic::error(format!("cyclic constant definition '{}'", key.1))
                        .with_code("E0310")
                        .with_label(pc.decl.span, "cycle involves this constant"),
                );
                return None;
            }
            None => {}
        }
        self.const_state.insert(key.clone(), ResolveState::Visiting);

        let Some(ty_info) = self.resolve_type(key.0, &pc.decl.ty) else {
            self.const_state.insert(key, ResolveState::Done);
            return None;
        };
        let Some(target_width) = ty_info.scalar_width() else {
            self.diags.push(
                Diagnostic::error("`const` type must be scalar (`u8`, `u16`, or `enum`)")
                    .with_code("E0313")
                    .with_label(pc.decl.ty.span(), "non-scalar const type"),
            );
            self.const_state.insert(key, ResolveState::Done);
            return None;
        };

        self.ensure_expr_deps(key.0, &pc.decl.value);
        let bound = BoundExpr::simple(key.0, pc.decl.value.clone());
        let cv = const_eval::eval_expr(self.program, &bound, None, self.diags)?;
        let checked = const_eval::coerce_to_width(cv, target_width, pc.decl.value.span(), self.diags)?;

        let info = &mut self.program.modules[key.0.0 as usize].consts[pc.module_const_index];
        info.ty = target_width;
        info.value = checked.value as u16;
        info.is_pub = pc.is_pub;

        self.const_state.insert(key, ResolveState::Done);
        Some(checked)
    }

    fn resolve_struct(&mut self, key: (ModuleId, String)) -> Option<StructId> {
        let ps = self.pending.structs.get(&key)?;
        match self.struct_state.get(&key) {
            Some(ResolveState::Done) => return Some(ps.id),
            Some(ResolveState::Visiting) => {
                self.diags.push(
                    Diagnostic::error(format!("recursive struct definition '{}'", key.1))
                        .with_code("E0310")
                        .with_label(ps.decl.span, "cycle involves this struct"),
                );
                return None;
            }
            None => {}
        }
        self.struct_state.insert(key.clone(), ResolveState::Visiting);

        if ps.decl.fields.is_empty() {
            self.diags.push(
                Diagnostic::error(format!("struct '{}' cannot be empty", key.1))
                    .with_code("E0314")
                    .with_label(ps.decl.span, "zero-sized structs are disallowed"),
            );
            self.struct_state.insert(key, ResolveState::Done);
            return Some(ps.id);
        }

        let mut fields = Vec::new();
        let mut seen_names: HashSet<String> = HashSet::new();
        let mut offset = 0usize;

        for f in &ps.decl.fields {
            if !f.name.node.starts_with('_') && !seen_names.insert(f.name.node.clone()) {
                self.diags.push(
                    Diagnostic::error(format!(
                        "duplicate field '{}' in struct '{}'",
                        f.name.node, key.1
                    ))
                    .with_code("E0315")
                    .with_label(f.name.span, "duplicate field"),
                );
                continue;
            }
            let Some(ty) = self.resolve_type(key.0, &f.ty) else {
                continue;
            };
            let fsize = ty.byte_size(&self.program.structs);
            fields.push(StructFieldInfo {
                name: f.name.node.clone(),
                ty,
                offset,
                span: f.span,
            });
            offset += fsize;
        }

        self.program.structs[ps.id.0 as usize] = StructInfo {
            module: key.0,
            name: ps.decl.name.node.clone(),
            is_pub: ps.is_pub,
            fields,
            size: offset,
            span: ps.decl.span,
        };
        self.struct_state.insert(key, ResolveState::Done);
        Some(ps.id)
    }

    fn resolve_device(&mut self, key: (ModuleId, String)) -> Option<DeviceId> {
        let pd = self.pending.devices.get(&key)?;
        match self.device_state.get(&key) {
            Some(ResolveState::Done) => return Some(pd.id),
            Some(ResolveState::Visiting) => {
                self.diags.push(
                    Diagnostic::error(format!("cyclic dependency while resolving device '{}'", key.1))
                        .with_code("E0310")
                        .with_label(pd.decl.span, "cycle involves this device"),
                );
                return None;
            }
            None => {}
        }
        self.device_state.insert(key.clone(), ResolveState::Visiting);

        self.ensure_expr_deps(key.0, &pd.decl.base);
        let base_bound = BoundExpr::simple(key.0, pd.decl.base.clone());
        let base_val = const_eval::eval_expr(self.program, &base_bound, None, self.diags)?;
        if base_val.value < 0 || base_val.value >= uxn::DEVICE_SPACE_SIZE as i128 {
            self.diags.push(
                Diagnostic::error(format!(
                    "device base port {} out of range 0x00..=0xFF",
                    base_val.value
                ))
                .with_code("E0320")
                .with_label(pd.decl.base.span(), "must fit in 0x00..=0xFF"),
            );
            self.device_state.insert(key, ResolveState::Done);
            return None;
        }
        let base_port = base_val.value as u16;

        let mut fields = Vec::new();
        let mut seen_names: HashSet<String> = HashSet::new();
        let mut offset = 0usize;

        for f in &pd.decl.fields {
            if !f.name.node.starts_with('_') && !seen_names.insert(f.name.node.clone()) {
                self.diags.push(
                    Diagnostic::error(format!(
                        "duplicate field '{}' in device '{}'",
                        f.name.node, key.1
                    ))
                    .with_code("E0315")
                    .with_label(f.name.span, "duplicate field"),
                );
                continue;
            }
            let Some(ty) = self.resolve_type(key.0, &f.ty) else {
                continue;
            };
            let valid_device_ty = ty.is_scalar()
                || matches!(&ty, TypeInfo::Array { elem, .. } if matches!(elem.as_ref(), TypeInfo::Int(IntWidth::U8)));
            if !valid_device_ty {
                self.diags.push(
                    Diagnostic::error("device fields must be scalar (`u8`, `u16`, `enum`) or `[u8; N]`")
                        .with_code("E0321")
                        .with_label(f.ty.span(), "unsupported device field type"),
                );
                continue;
            }
            let fsize = ty.byte_size(&self.program.structs);
            let port = base_port as usize + offset;
            if port + fsize <= uxn::DEVICE_SPACE_SIZE as usize {
                fields.push(DeviceFieldInfo {
                    name: f.name.node.clone(),
                    ty,
                    port: port as u8,
                    span: f.span,
                });
            }
            offset += fsize;
        }

        if base_port as usize + offset > uxn::DEVICE_SPACE_SIZE as usize {
            self.diags.push(
                Diagnostic::error(format!(
                    "device '{}' overflows 0x00..=0xFF port space (base 0x{base_port:02X}, size {offset})",
                    key.1
                ))
                .with_code("E0322")
                .with_label(pd.decl.span, "exceeds port 0xFF"),
            );
        }

        self.program.devices[pd.id.0 as usize] = DeviceInfo {
            module: key.0,
            name: pd.decl.name.node.clone(),
            is_pub: pd.is_pub,
            base_port: base_port as u8,
            size: offset,
            fields,
            span: pd.decl.span,
        };
        self.device_state.insert(key, ResolveState::Done);
        Some(pd.id)
    }

    fn resolve_slot(&mut self, idx: usize) {
        if self.slot_state.contains_key(&idx) {
            return;
        }
        self.slot_state.insert(idx, ResolveState::Visiting);

        let ps = &self.pending.slots[idx];
        let mod_name = self.program.modules[ps.module.0 as usize].name.clone();
        let sym_name = mangle_module_sym(&mod_name, &ps.item.name.node, ps.is_pub);

        let align = if let Some(align_expr) = &ps.item.align {
            self.ensure_expr_deps(ps.module, align_expr);
            let bound = BoundExpr::simple(ps.module, align_expr.clone());
            match const_eval::eval_expr(self.program, &bound, None, self.diags) {
                Some(v) if v.value > 0 && (v.value as u64).is_power_of_two() && v.value <= 0x8000 => {
                    v.value as usize
                }
                Some(v) => {
                    self.diags.push(
                        Diagnostic::error(format!(
                            "`@align({})` must be a positive power of two",
                            v.value
                        ))
                        .with_code("E0330")
                        .with_label(align_expr.span(), "invalid alignment"),
                    );
                    1
                }
                None => 1,
            }
        } else {
            1
        };

        let (ty, rom_init) = if ps.item.ty.inferred_len {
            let Some(elem_ty) = self.resolve_type(ps.module, &ps.item.ty.base) else {
                self.slot_state.insert(idx, ResolveState::Done);
                return;
            };
            let Some(init) = &ps.item.init else {
                self.slot_state.insert(idx, ResolveState::Done);
                return;
            };
            let (atoms, len) = self.lower_rom_value_inferred(ps.module, &elem_ty, init);
            (
                TypeInfo::Array {
                    elem: Box::new(elem_ty),
                    len: len.max(1),
                },
                Some(atoms),
            )
        } else {
            let Some(ty) = self.resolve_type(ps.module, &ps.item.ty.base) else {
                self.slot_state.insert(idx, ResolveState::Done);
                return;
            };
            let rom_init = ps
                .item
                .init
                .as_ref()
                .map(|init| self.lower_rom_value(ps.module, &ty, init));
            (ty, rom_init)
        };

        let size = ty.byte_size(&self.program.structs);
        self.program.slots[ps.id.0 as usize] = SlotInfo {
            id: ps.id,
            module: ps.module,
            section: ps.section,
            pinned_group: ps.pinned_group,
            sym_name,
            name: ps.item.name.node.clone(),
            is_pub: ps.is_pub,
            is_local: false,
            align,
            ty,
            size,
            rom_init,
            span: ps.item.span,
        };
        self.slot_state.insert(idx, ResolveState::Done);
    }

    fn resolve_type(&mut self, module: ModuleId, ty: &TypeExpr) -> Option<TypeInfo> {
        match ty {
            TypeExpr::Int(w, _) => Some(TypeInfo::Int(*w)),
            TypeExpr::Named(q) => {
                let target_mod = match q.qualifier.as_ref().map(|a| a.node.as_str()) {
                    None | Some("self") => module,
                    Some(alias) => {
                        match self.program.modules[module.0 as usize].imports.get(alias) {
                            Some(&m) => m,
                            None => {
                                self.diags.push(
                                    Diagnostic::error(format!("unknown module alias '{alias}'"))
                                        .with_code("E0203")
                                        .with_label(q.span, "module not imported"),
                                );
                                return None;
                            }
                        }
                    }
                };
                let sym = self.program.lookup_symbol(
                    module,
                    q.qualifier.as_ref().map(|a| a.node.as_str()),
                    &q.name.node,
                );
                match sym {
                    Ok(Some(SymbolRef::Struct(_))) => {
                        let sid = self.resolve_struct((target_mod, q.name.node.clone()))?;
                        Some(TypeInfo::Struct(sid))
                    }
                    Ok(Some(SymbolRef::Enum(_))) => {
                        let eid = self.resolve_enum((target_mod, q.name.node.clone()))?;
                        let backing = self.program.enums[eid.0 as usize].backing;
                        Some(TypeInfo::Enum(eid, backing))
                    }
                    Ok(Some(_)) => {
                        self.diags.push(
                            Diagnostic::error(format!("'{}' is not a type", q.name.node))
                                .with_code("E0230")
                                .with_label(q.span, "expected struct or enum"),
                        );
                        None
                    }
                    Ok(None) => {
                        self.diags.push(
                            Diagnostic::error(format!("unknown type '{}'", q.name.node))
                                .with_code("E0202")
                                .with_label(q.span, "type not found"),
                        );
                        None
                    }
                    Err(LookupError::UnknownAlias(alias)) => {
                        self.diags.push(
                            Diagnostic::error(format!("unknown module alias '{alias}'"))
                                .with_code("E0203")
                                .with_label(q.span, "module not imported"),
                        );
                        None
                    }
                    Err(LookupError::PrivateSymbol { alias, name }) => {
                        self.diags.push(
                            Diagnostic::error(format!("type '{alias}::{name}' is private"))
                                .with_code("E0204")
                                .with_label(q.span, "not marked `pub`"),
                        );
                        None
                    }
                }
            }
            TypeExpr::Array { elem, len, .. } => {
                let elem_ty = self.resolve_type(module, elem)?;
                self.ensure_expr_deps(module, len);
                let bound = BoundExpr::simple(module, len.clone());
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

    fn ensure_expr_deps(&mut self, module: ModuleId, expr: &Expr) {
        match expr {
            Expr::Ref { path, .. } => {
                let target_mod = match path.qualifier.as_ref().map(|a| a.node.as_str()) {
                    None | Some("self") => module,
                    Some(alias) => match self.program.modules[module.0 as usize].imports.get(alias) {
                        Some(&m) => m,
                        None => return,
                    },
                };
                let key = (target_mod, path.name.node.clone());
                if self.pending.consts.contains_key(&key) {
                    self.resolve_const(key);
                } else if self.pending.enums.contains_key(&key) {
                    self.resolve_enum(key);
                }
            }
            Expr::Unary { expr, .. } | Expr::Cast { expr, .. } => self.ensure_expr_deps(module, expr),
            Expr::Binary { lhs, rhs, .. } => {
                self.ensure_expr_deps(module, lhs);
                self.ensure_expr_deps(module, rhs);
            }
            Expr::Builtin(b) => {
                for arg in &b.args {
                    match arg {
                        BuiltinArg::Type(t) => {
                            let _ = self.resolve_type(module, t);
                        }
                        BuiltinArg::Expr(e) => self.ensure_expr_deps(module, e),
                        BuiltinArg::SlotPath(sp) => {
                            let target_mod = match sp.root.qualifier.as_ref().map(|a| a.node.as_str()) {
                                None | Some("self") => module,
                                Some(alias) => match self.program.modules[module.0 as usize].imports.get(alias) {
                                    Some(&m) => m,
                                    None => continue,
                                },
                            };
                            let key = (target_mod, sp.root.name.node.clone());
                            if self.pending.devices.contains_key(&key) {
                                self.resolve_device(key);
                            } else if self.pending.structs.contains_key(&key) {
                                self.resolve_struct(key);
                            } else if self.pending.enums.contains_key(&key) {
                                self.resolve_enum(key);
                            } else if let Ok(Some(SymbolRef::Slot(sid))) = self.program.lookup_symbol(
                                module,
                                sp.root.qualifier.as_ref().map(|a| a.node.as_str()),
                                &sp.root.name.node,
                            ) {
                                self.resolve_slot(sid.0 as usize);
                            }
                            for step in &sp.steps {
                                if let PathStep::Index(e) = step {
                                    self.ensure_expr_deps(module, e);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Expr::Lit { .. } => {}
        }
    }

    fn lower_rom_value_inferred(
        &mut self,
        module: ModuleId,
        elem_ty: &TypeInfo,
        value: &RomValue,
    ) -> (Vec<RomAtom>, usize) {
        let elem_size = elem_ty.byte_size(&self.program.structs);
        match value {
            RomValue::Str(bytes, span) => {
                if bytes.is_empty() {
                    self.diags.push(
                        Diagnostic::error("empty string literal is not allowed for `[T; _]`")
                            .with_code("E0340")
                            .with_label(*span, "zero-length array disallowed"),
                    );
                    return (Vec::new(), 1);
                }
                if elem_size != 1 {
                    self.diags.push(
                        Diagnostic::error("string literal requires `[u8; _]` element type")
                            .with_code("E0341")
                            .with_label(*span, "expected byte array"),
                    );
                }
                (vec![RomAtom::Bytes(bytes.clone())], bytes.len())
            }
            RomValue::Pstr { short, bytes, span } => {
                let Some(encoded) = encode_pstr(*short, bytes, *span, self.diags) else {
                    return (Vec::new(), 1);
                };
                if elem_size != 1 {
                    self.diags.push(
                        Diagnostic::error("`@pstr` requires `[u8; _]` element type")
                            .with_code("E0341")
                            .with_label(*span, "expected byte array"),
                    );
                }
                let len = encoded.len();
                (vec![RomAtom::Bytes(encoded)], len)
            }
            RomValue::Embed {
                path,
                path_span,
                span,
            } => {
                let Some(bytes) = load_embed(self.sources, module, self.program, path, *path_span, self.diags) else {
                    return (Vec::new(), 1);
                };
                if bytes.is_empty() {
                    self.diags.push(
                        Diagnostic::error(format!("`@embed(\"{path}\")` file is empty"))
                            .with_code("E0340")
                            .with_label(*span, "zero-length embed disallowed"),
                    );
                    return (Vec::new(), 1);
                }
                if bytes.len() % elem_size != 0 {
                    self.diags.push(
                        Diagnostic::error(format!(
                            "embedded file size ({} bytes) is not a multiple of element size ({elem_size})",
                            bytes.len()
                        ))
                        .with_code("E0342")
                        .with_label(*span, "size mismatch"),
                    );
                    return (Vec::new(), 1);
                }
                let len = bytes.len() / elem_size;
                (vec![RomAtom::Bytes(bytes)], len)
            }
            RomValue::Icn { rows, span } => {
                let Some(bytes) = encode_icn(rows, *span, self.diags) else {
                    return (Vec::new(), 1);
                };
                let len = bytes.len() / elem_size;
                (vec![RomAtom::Bytes(bytes)], len.max(1))
            }
            RomValue::Chr { rows, span } => {
                let Some(bytes) = encode_chr(rows, *span, self.diags) else {
                    return (Vec::new(), 1);
                };
                let len = bytes.len() / elem_size;
                (vec![RomAtom::Bytes(bytes)], len.max(1))
            }
            RomValue::List { items, span } => {
                if items.is_empty() {
                    self.diags.push(
                        Diagnostic::error("empty array literal is not allowed")
                            .with_code("E0340")
                            .with_label(*span, "zero-length array disallowed"),
                    );
                    return (Vec::new(), 1);
                }
                let mut atoms = Vec::new();
                for item in items {
                    atoms.extend(self.lower_rom_value(module, elem_ty, item));
                }
                (atoms, items.len())
            }
            RomValue::Repeat { value, count, span } => {
                let bound = BoundExpr::simple(module, count.clone());
                let Some(cv) = const_eval::eval_expr(self.program, &bound, None, self.diags) else {
                    return (Vec::new(), 1);
                };
                if cv.value <= 0 {
                    self.diags.push(
                        Diagnostic::error("array repeat count must be greater than zero")
                            .with_code("E0340")
                            .with_label(*span, "zero-length array disallowed"),
                    );
                    return (Vec::new(), 1);
                }
                let elem_atoms = self.lower_rom_value(module, elem_ty, value);
                let mut atoms = Vec::new();
                for _ in 0..cv.value as usize {
                    atoms.extend(elem_atoms.clone());
                }
                (atoms, cv.value as usize)
            }
            other => {
                self.diags.push(
                    Diagnostic::error("cannot infer array length `[T; _]` from this initializer")
                        .with_code("E0343")
                        .with_label(rom_span(other), "specify an explicit array length"),
                );
                (Vec::new(), 1)
            }
        }
    }

    fn lower_rom_value(
        &mut self,
        module: ModuleId,
        ty: &TypeInfo,
        value: &RomValue,
    ) -> Vec<RomAtom> {
        let expected_size = ty.byte_size(&self.program.structs);
        match value {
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
                let Some(encoded) = encode_pstr(*short, bytes, *span, self.diags) else {
                    return Vec::new();
                };
                if encoded.len() != expected_size {
                    self.diags.push(
                        Diagnostic::error(format!(
                            "`@pstr` produces {} byte(s), expected {expected_size}",
                            encoded.len()
                        ))
                        .with_code("E0342")
                        .with_label(*span, "length mismatch"),
                    );
                }
                vec![RomAtom::Bytes(encoded)]
            }
            RomValue::Embed {
                path,
                path_span,
                span,
            } => {
                let Some(bytes) = load_embed(self.sources, module, self.program, path, *path_span, self.diags) else {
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
                let Some(bytes) = encode_icn(rows, *span, self.diags) else {
                    return Vec::new();
                };
                if bytes.len() != expected_size {
                    self.diags.push(
                        Diagnostic::error(format!(
                            "`@icn` produces 8 bytes, expected {expected_size}"
                        ))
                        .with_code("E0342")
                        .with_label(*span, "length mismatch"),
                    );
                }
                vec![RomAtom::Bytes(bytes)]
            }
            RomValue::Chr { rows, span } => {
                let Some(bytes) = encode_chr(rows, *span, self.diags) else {
                    return Vec::new();
                };
                if bytes.len() != expected_size {
                    self.diags.push(
                        Diagnostic::error(format!(
                            "`@chr` produces 16 bytes, expected {expected_size}"
                        ))
                        .with_code("E0342")
                        .with_label(*span, "length mismatch"),
                    );
                }
                vec![RomAtom::Bytes(bytes)]
            }
            RomValue::Raw(raw) => {
                let mut atoms = Vec::new();
                for item in &raw.items {
                    match item {
                        RawItem::OpcodeByte(b, _) => atoms.push(RomAtom::Bytes(vec![*b])),
                        RawItem::Expr(e) => {
                            if let Expr::Builtin(b) = e
                                && b.name.node == BuiltinName::Rel
                            {
                                atoms.push(RomAtom::Rel {
                                    module,
                                    builtin: (**b).clone(),
                                    short: b.mode.short,
                                    span: e.span(),
                                });
                            } else {
                                atoms.push(RomAtom::RawItem {
                                    expr: BoundExpr::simple(module, e.clone()),
                                    span: e.span(),
                                });
                            }
                        }
                    }
                }
                atoms
            }
            RomValue::Expr(e) => {
                if let Expr::Builtin(b) = e
                    && b.name.node == BuiltinName::Rel
                {
                    let expected = if b.mode.short { IntWidth::U16 } else { IntWidth::U8 };
                    if ty.scalar_width() != Some(expected) {
                        self.diags.push(
                            Diagnostic::error(format!(
                                "`@rel{}` yields {}, expected {}",
                                if b.mode.short { ".2" } else { "" },
                                expected.name(),
                                ty.scalar_width().map(|w| w.name()).unwrap_or("non-scalar")
                            ))
                            .with_code("E0243")
                            .with_label(e.span(), "width mismatch"),
                        );
                    }
                    return vec![RomAtom::Rel {
                        module,
                        builtin: (**b).clone(),
                        short: b.mode.short,
                        span: e.span(),
                    }];
                }
                let Some(width) = ty.scalar_width() else {
                    self.diags.push(
                        Diagnostic::error("scalar expression cannot initialize a composite type")
                            .with_code("E0344")
                            .with_label(e.span(), "expected array or struct initializer"),
                    );
                    return Vec::new();
                };
                let mut bound = BoundExpr::simple(module, e.clone());
                bound.expected_width = Some(width);
                vec![RomAtom::Expr {
                    expr: bound,
                    width,
                    span: e.span(),
                }]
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
                let bound = BoundExpr::simple(module, count.clone());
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
                let one = self.lower_rom_value(module, elem, value);
                let mut out = Vec::new();
                for _ in 0..*len {
                    out.extend(one.clone());
                }
                out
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
                    out.extend(self.lower_rom_value(module, elem, item));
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
                let mut provided: HashMap<String, &RomFieldInit> = HashMap::new();
                for fi in fields {
                    if !sinfo.fields.iter().any(|sf| sf.name == fi.name.node) {
                        self.diags.push(
                            Diagnostic::error(format!(
                                "struct '{}' has no field '{}'",
                                sinfo.name, fi.name.node
                            ))
                            .with_code("E0345")
                            .with_label(fi.name.span, "unknown field"),
                        );
                        continue;
                    }
                    if provided.insert(fi.name.node.clone(), fi).is_some() {
                        self.diags.push(
                            Diagnostic::error(format!(
                                "duplicate initializer for field '{}'",
                                fi.name.node
                            ))
                            .with_code("E0346")
                            .with_label(fi.name.span, "already initialized"),
                        );
                    }
                }
                // Emit fields in struct declaration order (allows C-style unordered named fields).
                let mut out = Vec::new();
                for sf in &sinfo.fields {
                    if let Some(fi) = provided.get(&sf.name) {
                        out.extend(self.lower_rom_value(module, &sf.ty, &fi.value));
                    } else if sf.name.starts_with('_') {
                        // Omitted `_`-prefixed padding fields default to zero bytes.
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
}

fn check_device_warnings(program: &Program, diags: &mut DiagnosticBag) {
    for (i, dev) in program.devices.iter().enumerate() {
        if dev.size > 16 {
            diags.push(
                Diagnostic::warning(
                    WarningKind::DeviceSize,
                    format!(
                        "device '{}' spans {} bytes (exceeds conventional 16-byte slot)",
                        dev.name, dev.size
                    ),
                )
                .with_code("W0001")
                .with_label(dev.span, "larger than 16 bytes"),
            );
        }
        let a_start = dev.base_port as usize;
        let a_end = a_start + dev.size;
        for other in program.devices.iter().skip(i + 1) {
            let b_start = other.base_port as usize;
            let b_end = b_start + other.size;
            if a_start < b_end && b_start < a_end {
                diags.push(
                    Diagnostic::warning(
                        WarningKind::DeviceOverlap,
                        format!(
                            "device '{}' (0x{a_start:02X}..0x{a_end:02X}) overlaps '{}' (0x{b_start:02X}..0x{b_end:02X})",
                            dev.name, other.name
                        ),
                    )
                    .with_code("W0002")
                    .with_label(other.span, "overlapping port range")
                    .with_secondary_label(dev.span, "conflicts with this device"),
                );
            }
        }
    }
}

pub fn load_embed(
    sources: &SourceMap,
    module: ModuleId,
    program: &Program,
    rel_path: &str,
    path_span: Span,
    diags: &mut DiagnosticBag,
) -> Option<Vec<u8>> {
    let file = program.modules[module.0 as usize].file;
    let resolved = match sources.get(file).dir() {
        Some(dir) => dir.join(rel_path),
        None => PathBuf::from(rel_path),
    };
    match fs::read(&resolved) {
        Ok(bytes) => Some(bytes),
        Err(err) => {
            diags.push(
                Diagnostic::error(format!("failed to embed '{}': {err}", rel_path))
                    .with_code("E0350")
                    .with_label(path_span, "could not read file"),
            );
            None
        }
    }
}

pub fn encode_pstr(short: bool, bytes: &[u8], span: Span, diags: &mut DiagnosticBag) -> Option<Vec<u8>> {
    if short {
        if bytes.len() > 0xFFFF {
            diags.push(
                Diagnostic::error(format!("`@pstr.2` length {} exceeds 65535", bytes.len()))
                    .with_code("E0351")
                    .with_label(span, "string too long"),
            );
            return None;
        }
        let mut out = Vec::with_capacity(2 + bytes.len());
        out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        out.extend_from_slice(bytes);
        Some(out)
    } else {
        if bytes.len() > 0xFF {
            diags.push(
                Diagnostic::error(format!("`@pstr` length {} exceeds 255", bytes.len()))
                    .with_code("E0351")
                    .with_label(span, "use `@pstr.2` for strings up to 65535 bytes"),
            );
            return None;
        }
        let mut out = Vec::with_capacity(1 + bytes.len());
        out.push(bytes.len() as u8);
        out.extend_from_slice(bytes);
        Some(out)
    }
}

pub fn encode_icn(rows: &[crate::span::Spanned<Vec<u8>>], span: Span, diags: &mut DiagnosticBag) -> Option<Vec<u8>> {
    if rows.len() != 8 {
        diags.push(
            Diagnostic::error(format!("`@icn` requires exactly 8 rows, found {}", rows.len()))
                .with_code("E0352")
                .with_label(span, "expected 8 row strings"),
        );
        return None;
    }
    let mut out = Vec::with_capacity(8);
    for row in rows {
        if row.node.len() != 8 {
            diags.push(
                Diagnostic::error(format!("`@icn` row must be exactly 8 characters, found {}", row.node.len()))
                    .with_code("E0352")
                    .with_label(row.span, "expected 8 pixels"),
            );
            return None;
        }
        let mut byte = 0u8;
        for &ch in &row.node {
            byte <<= 1;
            match ch {
                b'.' | b' ' | b'0' => {}
                b'#' | b'1' => byte |= 1,
                other => {
                    diags.push(
                        Diagnostic::error(format!("invalid `@icn` pixel character '{}'", other as char))
                            .with_code("E0352")
                            .with_label(row.span, "allowed: '.', ' ', '0', '#', '1'"),
                    );
                    return None;
                }
            }
        }
        out.push(byte);
    }
    Some(out)
}

pub fn encode_chr(rows: &[crate::span::Spanned<Vec<u8>>], span: Span, diags: &mut DiagnosticBag) -> Option<Vec<u8>> {
    if rows.len() != 8 {
        diags.push(
            Diagnostic::error(format!("`@chr` requires exactly 8 rows, found {}", rows.len()))
                .with_code("E0352")
                .with_label(span, "expected 8 row strings"),
        );
        return None;
    }
    let mut ch0 = [0u8; 8];
    let mut ch1 = [0u8; 8];
    for (r, row) in rows.iter().enumerate() {
        if row.node.len() != 8 {
            diags.push(
                Diagnostic::error(format!("`@chr` row must be exactly 8 characters, found {}", row.node.len()))
                    .with_code("E0352")
                    .with_label(row.span, "expected 8 pixels"),
            );
            return None;
        }
        let mut lo = 0u8;
        let mut hi = 0u8;
        for &ch in &row.node {
            lo <<= 1;
            hi <<= 1;
            let val = match ch {
                b'.' | b' ' | b'0' => 0u8,
                b'1' => 1u8,
                b'2' => 2u8,
                b'3' | b'#' => 3u8,
                other => {
                    diags.push(
                        Diagnostic::error(format!("invalid `@chr` pixel character '{}'", other as char))
                            .with_code("E0352")
                            .with_label(row.span, "allowed: '.', ' ', '0', '1', '2', '3', '#'"),
                    );
                    return None;
                }
            };
            lo |= val & 1;
            hi |= (val >> 1) & 1;
        }
        ch0[r] = lo;
        ch1[r] = hi;
    }
    let mut out = Vec::with_capacity(16);
    out.extend_from_slice(&ch0);
    out.extend_from_slice(&ch1);
    Some(out)
}

fn rom_span(v: &RomValue) -> Span {
    match v {
        RomValue::Str(_, s)
        | RomValue::Embed { span: s, .. }
        | RomValue::Pstr { span: s, .. }
        | RomValue::Icn { span: s, .. }
        | RomValue::Chr { span: s, .. }
        | RomValue::Repeat { span: s, .. }
        | RomValue::List { span: s, .. }
        | RomValue::Struct { span: s, .. } => *s,
        RomValue::Raw(r) => r.span,
        RomValue::Expr(e) => e.span(),
    }
}
