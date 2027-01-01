// SPDX-License-Identifier: GPL-3.0-or-later

//! Resolved program model produced by Pass 1 and consumed by Pass 2.

use std::collections::{BTreeMap, HashMap};

use crate::ast::{AssertCall, Block, Expr, InlineProcDecl, SectionKind, StackSig};
use crate::span::{FileId, Span};
use crate::token::IntWidth;

/// Index of a loaded module inside [`Program::modules`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleId(pub u32);

/// Index of a resolved struct type inside [`Program::structs`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StructId(pub u32);

/// Index of a resolved enum type inside [`Program::enums`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EnumId(pub u32);

/// Index of a resolved device declaration inside [`Program::devices`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeviceId(pub u32);

/// Index of a memory slot (`zp`, `rom`, or `bss`) inside [`Program::slots`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SlotId(pub u32);

/// Index of a pinned `zp @ ADDR` or `bss @ ADDR` overlay block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PinnedGroupId(pub u32);

/// Index of a procedure inside [`Program::procs`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProcId(pub u32);

/// Index of a vector inside [`Program::vectors`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VectorId(pub u32);

/// Index of an `inline proc` inside [`Program::inline_procs`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InlineProcId(pub u32);

/// Resolved width/type of a compile-time constant expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValWidth {
    U8,
    U16,
    Unsized,
}

impl ValWidth {
    pub const fn from_int(w: IntWidth) -> Self {
        match w {
            IntWidth::U8 => Self::U8,
            IntWidth::U16 => Self::U16,
        }
    }

    pub const fn as_int(self) -> Option<IntWidth> {
        match self {
            Self::U8 => Some(IntWidth::U8),
            Self::U16 => Some(IntWidth::U16),
            Self::Unsized => None,
        }
    }

    pub const fn byte_size(self) -> Option<usize> {
        match self {
            Self::U8 => Some(1),
            Self::U16 => Some(2),
            Self::Unsized => None,
        }
    }
}

/// A resolved compile-time integer value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConstVal {
    pub value: i128,
    pub width: ValWidth,
}

/// Resolved type representation with packed byte sizes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeInfo {
    Int(IntWidth),
    Enum(EnumId, IntWidth),
    Struct(StructId),
    Array {
        elem: Box<TypeInfo>,
        len: usize,
    },
}

impl TypeInfo {
    /// Byte size of this type using the resolved struct table.
    pub fn byte_size(&self, structs: &[StructInfo]) -> usize {
        match self {
            Self::Int(w) | Self::Enum(_, w) => w.byte_size(),
            Self::Struct(id) => structs[id.0 as usize].size,
            Self::Array { elem, len } => elem.byte_size(structs) * len,
        }
    }

    /// Returns the scalar integer width if this type is `u8`, `u16`, or an `enum`.
    pub fn scalar_width(&self) -> Option<IntWidth> {
        match self {
            Self::Int(w) | Self::Enum(_, w) => Some(*w),
            _ => None,
        }
    }

    /// Returns `true` if this type is a scalar (`u8`, `u16`, or `enum`).
    pub fn is_scalar(&self) -> bool {
        self.scalar_width().is_some()
    }
}

#[derive(Debug, Clone)]
pub struct StructInfo {
    pub module: ModuleId,
    pub name: String,
    pub is_pub: bool,
    pub fields: Vec<StructFieldInfo>,
    pub size: usize,
    pub span: Span,
}

impl StructInfo {
    pub fn find_field(&self, name: &str) -> Option<&StructFieldInfo> {
        self.fields.iter().find(|f| f.name == name)
    }
}

#[derive(Debug, Clone)]
pub struct StructFieldInfo {
    pub name: String,
    pub ty: TypeInfo,
    pub offset: usize,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EnumInfo {
    pub module: ModuleId,
    pub name: String,
    pub is_pub: bool,
    pub backing: IntWidth,
    pub variants: BTreeMap<String, u16>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub module: ModuleId,
    pub name: String,
    pub is_pub: bool,
    pub base_port: u8,
    pub size: usize,
    pub fields: Vec<DeviceFieldInfo>,
    pub span: Span,
}

impl DeviceInfo {
    pub fn find_field(&self, name: &str) -> Option<&DeviceFieldInfo> {
        self.fields.iter().find(|f| f.name == name)
    }
}

#[derive(Debug, Clone)]
pub struct DeviceFieldInfo {
    pub name: String,
    pub ty: TypeInfo,
    pub port: u8,
    pub span: Span,
}

/// An atomic piece of `rom` initializer data (either raw bytes or a deferred Pass-2 expression).
#[derive(Debug, Clone)]
pub enum RomAtom {
    Bytes(Vec<u8>),
    /// Deferred 1- or 2-byte big-endian expression evaluated in Pass 2.
    Expr {
        expr: BoundExpr,
        width: IntWidth,
        span: Span,
    },
    /// Deferred raw bytes from `@raw(...)` containing expressions.
    RawItem {
        expr: BoundExpr,
        span: Span,
    },
    /// Direct relative offset in `rom` (`@rel` = 1 byte, `@rel.2` = 2 bytes).
    Rel {
        module: ModuleId,
        builtin: crate::ast::BuiltinCall,
        short: bool,
        span: Span,
    },
}

/// A resolved `const` parameter binding passed to an `inline proc` call site.
#[derive(Debug, Clone)]
pub struct BoundExpr {
    pub module: ModuleId,
    pub expr: Expr,
    /// Optional target scalar width supplied by a `const` parameter or slot type.
    pub expected_width: Option<IntWidth>,
    /// Outer lexical bindings active where this expression was written.
    pub const_env: HashMap<String, BoundExpr>,
    /// Local const declarations in scope where this expression was written.
    pub local_consts: HashMap<String, ConstVal>,
    /// Local slots in scope where this expression was written.
    pub local_slots: HashMap<String, SlotId>,
}

impl BoundExpr {
    pub fn simple(module: ModuleId, expr: Expr) -> Self {
        Self {
            module,
            expr,
            expected_width: None,
            const_env: HashMap::new(),
            local_consts: HashMap::new(),
            local_slots: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PinnedGroup {
    pub id: PinnedGroupId,
    pub section: SectionKind,
    pub base_addr: u16,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct SlotInfo {
    pub id: SlotId,
    pub module: ModuleId,
    pub section: SectionKind,
    pub pinned_group: Option<PinnedGroupId>,
    /// Display name for `.rom.sym` (already mangled per spec §13).
    pub sym_name: String,
    /// Short declared name.
    pub name: String,
    pub is_pub: bool,
    pub is_local: bool,
    pub align: usize,
    pub ty: TypeInfo,
    pub size: usize,
    /// Only present for `SectionKind::Rom`.
    pub rom_init: Option<Vec<RomAtom>>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ConstInfo {
    pub module: ModuleId,
    pub name: String,
    pub is_pub: bool,
    pub ty: IntWidth,
    pub value: u16,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ProcInfo {
    pub id: ProcId,
    pub module: ModuleId,
    pub name: String,
    pub sym_name: String,
    pub is_pub: bool,
    pub sig: StackSig,
    pub body: Block,
    pub local_slots: HashMap<String, SlotId>,
    pub local_consts: HashMap<String, ConstVal>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct VectorInfo {
    pub id: VectorId,
    pub module: ModuleId,
    pub name: String,
    pub sym_name: String,
    pub is_pub: bool,
    pub is_reset: bool,
    pub body: Block,
    pub local_slots: HashMap<String, SlotId>,
    pub local_consts: HashMap<String, ConstVal>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct InlineProcInfo {
    pub id: InlineProcId,
    pub module: ModuleId,
    pub name: String,
    pub is_pub: bool,
    pub decl: InlineProcDecl,
}

/// What a module-level name refers to inside a single module namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolRef {
    Const { module: ModuleId, index: usize },
    Struct(StructId),
    Enum(EnumId),
    Device(DeviceId),
    Slot(SlotId),
    Proc(ProcId),
    InlineProc(InlineProcId),
    Vector(VectorId),
}

impl SymbolRef {
    pub fn is_pub(self, program: &Program) -> bool {
        match self {
            Self::Const { module, index } => program.modules[module.0 as usize].consts[index].is_pub,
            Self::Struct(id) => program.structs[id.0 as usize].is_pub,
            Self::Enum(id) => program.enums[id.0 as usize].is_pub,
            Self::Device(id) => program.devices[id.0 as usize].is_pub,
            Self::Slot(id) => program.slots[id.0 as usize].is_pub,
            Self::Proc(id) => program.procs[id.0 as usize].is_pub,
            Self::InlineProc(id) => program.inline_procs[id.0 as usize].is_pub,
            Self::Vector(id) => program.vectors[id.0 as usize].is_pub,
        }
    }
}

/// Resolved module namespace and symbol table.
#[derive(Debug, Clone)]
pub struct ModuleInfo {
    pub id: ModuleId,
    pub file: FileId,
    /// Module name derived from filename stem (used in `.rom.sym`).
    pub name: String,
    /// Import alias -> target module id.
    pub imports: HashMap<String, ModuleId>,
    /// Declared top-level symbols in this module.
    pub symbols: HashMap<String, SymbolRef>,
    /// Resolved top-level constants owned by this module.
    pub consts: Vec<ConstInfo>,
}

/// Audit record emitted for `--explain-perm`.
#[derive(Debug, Clone)]
pub struct PermExplain {
    pub span: Span,
    pub description: String,
    pub opcodes: String,
    pub byte_count: usize,
}

/// Complete Pass-1 output ready for lowering, layout, and emission.
#[derive(Debug, Clone)]
pub struct Program {
    pub root_module: ModuleId,
    pub modules: Vec<ModuleInfo>,
    pub structs: Vec<StructInfo>,
    pub enums: Vec<EnumInfo>,
    pub devices: Vec<DeviceInfo>,
    pub pinned_groups: Vec<PinnedGroup>,
    pub slots: Vec<SlotInfo>,
    pub procs: Vec<ProcInfo>,
    pub vectors: Vec<VectorInfo>,
    pub inline_procs: Vec<InlineProcInfo>,
    pub top_asserts: Vec<(ModuleId, AssertCall)>,
    pub perm_explains: Vec<PermExplain>,
    /// Resolved Pass-1 `const` lookup table for quick cross-module lookup.
    pub defines: HashMap<String, ConstVal>,
}

impl Program {
    /// Look up a symbol inside `module`, optionally through an import alias or `self`.
    pub fn lookup_symbol(
        &self,
        from_module: ModuleId,
        qualifier: Option<&str>,
        name: &str,
    ) -> Result<Option<SymbolRef>, LookupError> {
        let target_mod = match qualifier {
            None | Some("self") => from_module,
            Some(alias) => match self.modules[from_module.0 as usize].imports.get(alias) {
                Some(&m) => m,
                None => return Err(LookupError::UnknownAlias(alias.to_string())),
            },
        };
        let Some(&sym) = self.modules[target_mod.0 as usize].symbols.get(name) else {
            return Ok(None);
        };
        if let Some(alias) = qualifier
            && alias != "self"
            && !sym.is_pub(self)
        {
            return Err(LookupError::PrivateSymbol {
                alias: alias.to_string(),
                name: name.to_string(),
            });
        }
        Ok(Some(sym))
    }

    pub fn get_const(&self, module: ModuleId, index: usize) -> &ConstInfo {
        &self.modules[module.0 as usize].consts[index]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookupError {
    UnknownAlias(String),
    PrivateSymbol { alias: String, name: String },
}
