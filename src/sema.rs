use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::diag::{Diagnostic, Diagnostics, Span};
use crate::intern::{Interner, SymbolId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ty {
    U8,
    U16,
    U32,
    U64,
    Usize,
    I8,
    I16,
    I32,
    I64,
    Isize,
    Bool,
    Unit,
    Never,
    Slice {
        mutable: bool,
        elem: Box<Ty>,
    },
    Array {
        elem: Box<Ty>,
        len: u64,
    },
    Ptr {
        mutable: bool,
        elem: Box<Ty>,
    },
    Struct(usize),
    Enum(usize),
    /// Untyped integer literal prior to contextual coercion.
    IntLit,
    /// Sentinel type for an MMIO block name (e.g. `Uart0`).
    MmioBlock(usize),
    /// Sentinel type for an MMIO register reference (`Uart0.lsr`), used to
    /// allow `.bitfield` chaining before decaying to the register's integer value.
    MmioRegRef {
        block: usize,
        reg: usize,
    },
    /// Sentinel type for a namespaced import alias (`import uart from "...";`).
    Module(ModuleId),
    Error,
}

impl Ty {
    pub fn from_reg_width(w: RegWidth) -> Ty {
        match w {
            RegWidth::U8 => Ty::U8,
            RegWidth::U16 => Ty::U16,
            RegWidth::U32 => Ty::U32,
            RegWidth::U64 => Ty::U64,
        }
    }

    pub fn is_int(&self) -> bool {
        matches!(
            self,
            Ty::U8
                | Ty::U16
                | Ty::U32
                | Ty::U64
                | Ty::Usize
                | Ty::I8
                | Ty::I16
                | Ty::I32
                | Ty::I64
                | Ty::Isize
                | Ty::IntLit
        )
    }

    pub fn is_signed(&self) -> bool {
        matches!(self, Ty::I8 | Ty::I16 | Ty::I32 | Ty::I64 | Ty::Isize)
    }

    pub fn int_bits(&self) -> Option<u32> {
        Some(match self {
            Ty::U8 | Ty::I8 => 8,
            Ty::U16 | Ty::I16 => 16,
            Ty::U32 | Ty::I32 => 32,
            Ty::U64 | Ty::I64 | Ty::Usize | Ty::Isize => 64,
            _ => return None,
        })
    }

    pub fn display(&self) -> String {
        match self {
            Ty::U8 => "u8".into(),
            Ty::U16 => "u16".into(),
            Ty::U32 => "u32".into(),
            Ty::U64 => "u64".into(),
            Ty::Usize => "usize".into(),
            Ty::I8 => "i8".into(),
            Ty::I16 => "i16".into(),
            Ty::I32 => "i32".into(),
            Ty::I64 => "i64".into(),
            Ty::Isize => "isize".into(),
            Ty::Bool => "bool".into(),
            Ty::Unit => "()".into(),
            Ty::Never => "!".into(),
            Ty::Slice { mutable, elem } => {
                if *mutable {
                    format!("[]{}", elem.display())
                } else {
                    format!("[]const {}", elem.display())
                }
            }
            Ty::Array { elem, len } => format!("[{}; {len}]", elem.display()),
            Ty::Ptr { mutable, elem } => {
                if *mutable {
                    format!("*{}", elem.display())
                } else {
                    format!("*const {}", elem.display())
                }
            }
            Ty::Struct(id) => format!("struct#{id}"),
            Ty::Enum(id) => format!("enum#{id}"),
            Ty::IntLit => "{integer}".into(),
            Ty::MmioBlock(_) => "{mmio}".into(),
            Ty::MmioRegRef { .. } => "{mmio_reg}".into(),
            Ty::Module(_) => "{module}".into(),
            Ty::Error => "{error}".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Effects {
    pub no_fp: bool,
    pub irq_safe: bool,
    pub no_alloc: bool,
}

#[derive(Debug, Clone)]
pub struct FnEffects {
    pub is_entry: bool,
    pub is_naked: bool,
    pub is_irq: bool,
    pub is_no_mangle: bool,
    pub allow_recursion: bool,
    pub recursion_max_depth: Option<u64>,
    pub section: Option<String>,
    pub effects: Effects,
}

#[derive(Debug, Clone)]
pub struct ResolvedMmioReg {
    pub name: SymbolId,
    pub access: MmioAccess,
    pub width: RegWidth,
    pub addr: u64,
    pub bitfields: HashMap<SymbolId, ResolvedBitfield>,
}

#[derive(Debug, Clone, Copy)]
pub struct ResolvedBitfield {
    pub lo: u8,
    pub hi: u8,
    pub is_single_bit: bool,
}

#[derive(Debug, Clone)]
pub struct ResolvedMmio {
    pub name: SymbolId,
    pub base_addr: u64,
    pub regs: Vec<ResolvedMmioReg>,
    pub reg_by_name: HashMap<SymbolId, usize>,
}

#[derive(Debug, Clone)]
pub struct FnSig {
    pub id: usize,
    pub module: ModuleId,
    pub name: SymbolId,
    pub link_name: String,
    pub params: Vec<(SymbolId, Ty)>,
    pub ret_ty: Ty,
    pub meta: FnEffects,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ResolvedStruct {
    pub name: SymbolId,
    pub packed: bool,
    pub fields: Vec<(SymbolId, Ty)>,
    pub field_index: HashMap<SymbolId, usize>,
}

#[derive(Debug, Clone)]
pub struct ResolvedEnum {
    pub name: SymbolId,
    pub backing_ty: Ty,
    pub variants: HashMap<SymbolId, u128>,
}

#[derive(Debug, Clone)]
pub enum ExprResolution {
    None,
    MmioRead {
        addr: u64,
        width: RegWidth,
    },
    MmioBitfieldRead {
        addr: u64,
        width: RegWidth,
        lo: u8,
        hi: u8,
        is_single_bit: bool,
    },
    ConstInt(u128),
    EnumVariant {
        enum_idx: usize,
        value: u128,
    },
    StructField {
        struct_idx: usize,
        field_idx: usize,
    },
}

#[derive(Debug, Clone)]
pub enum AssignTarget {
    Local(SymbolId),
    StructField {
        var: SymbolId,
        struct_idx: usize,
        field_idx: usize,
        field_ty: Ty,
    },
    ArrayIndex {
        var: SymbolId,
        index: ExprId,
        elem_ty: Ty,
        len: u64,
    },
    MmioReg {
        addr: u64,
        width: RegWidth,
    },
    MmioBitfield {
        addr: u64,
        width: RegWidth,
        access: MmioAccess,
        lo: u8,
        hi: u8,
        is_single_bit: bool,
    },
}

#[derive(Debug)]
pub struct CheckedProgram {
    pub mmio_blocks: Vec<ResolvedMmio>,
    pub structs: Vec<ResolvedStruct>,
    pub enums: Vec<ResolvedEnum>,
    pub fn_sigs: Vec<FnSig>,
    pub item_fn_ids: HashMap<usize, usize>,
    pub call_targets: HashMap<ExprId, usize>,
    pub entry_fn: Option<usize>,
    pub expr_types: Vec<Ty>,
    pub expr_res: Vec<ExprResolution>,
    pub assign_targets: HashMap<StmtId, AssignTarget>,
    pub call_graph: HashMap<usize, Vec<(usize, Span)>>,
}

pub fn check(ast: &Ast, interner: &Interner, diags: &mut Diagnostics) -> CheckedProgram {
    let mut checker = Checker {
        ast,
        interner,
        diags,
        mmio_blocks: Vec::new(),
        mmio_by_mod: HashMap::new(),
        structs: Vec::new(),
        struct_by_mod: HashMap::new(),
        enums: Vec::new(),
        enum_by_mod: HashMap::new(),
        fn_sigs: Vec::new(),
        fn_by_mod: HashMap::new(),
        item_fn_ids: HashMap::new(),
        call_targets: HashMap::new(),
        consts_by_mod: HashMap::new(),
        entry_fn: None,
        expr_types: vec![Ty::Error; ast.exprs.len()],
        expr_res: vec![ExprResolution::None; ast.exprs.len()],
        expr_volatile: vec![false; ast.exprs.len()],
        assign_targets: HashMap::new(),
        call_graph: HashMap::new(),
        fn_reads_volatile: HashMap::new(),
        wait_checks: Vec::new(),
        scopes: Vec::new(),
        current_mod: ModuleId(0),
        current_fn: None,
        loop_depth: 0,
    };

    checker.collect_items();
    checker.check_functions();
    checker.check_wait_volatility();
    checker.check_effects_and_call_graph();

    CheckedProgram {
        mmio_blocks: checker.mmio_blocks,
        structs: checker.structs,
        enums: checker.enums,
        fn_sigs: checker.fn_sigs,
        item_fn_ids: checker.item_fn_ids,
        call_targets: checker.call_targets,
        entry_fn: checker.entry_fn,
        expr_types: checker.expr_types,
        expr_res: checker.expr_res,
        assign_targets: checker.assign_targets,
        call_graph: checker.call_graph,
    }
}

struct VarInfo {
    ty: Ty,
    mutable: bool,
}

struct Checker<'a> {
    ast: &'a Ast,
    interner: &'a Interner,
    diags: &'a mut Diagnostics,
    mmio_blocks: Vec<ResolvedMmio>,
    mmio_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    structs: Vec<ResolvedStruct>,
    struct_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    enums: Vec<ResolvedEnum>,
    enum_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    fn_sigs: Vec<FnSig>,
    fn_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    item_fn_ids: HashMap<usize, usize>,
    call_targets: HashMap<ExprId, usize>,
    consts_by_mod: HashMap<(ModuleId, SymbolId), (Ty, u128)>,
    entry_fn: Option<usize>,
    expr_types: Vec<Ty>,
    expr_res: Vec<ExprResolution>,
    expr_volatile: Vec<bool>,
    assign_targets: HashMap<StmtId, AssignTarget>,
    call_graph: HashMap<usize, Vec<(usize, Span)>>,
    fn_reads_volatile: HashMap<usize, bool>,
    wait_checks: Vec<(ExprId, Span)>,
    scopes: Vec<HashMap<SymbolId, VarInfo>>,
    current_mod: ModuleId,
    current_fn: Option<usize>,
    loop_depth: usize,
}

impl<'a> Checker<'a> {
    fn item_mod(&self, idx: usize) -> ModuleId {
        self.ast
            .item_modules
            .get(idx)
            .copied()
            .unwrap_or(ModuleId(0))
    }

    fn resolve_ns_alias(&self, ns: SymbolId) -> Option<ModuleId> {
        let imports = self.ast.module_imports.get(self.current_mod.0 as usize)?;
        for imp in imports {
            if imp.alias == Some(ns) {
                return Some(imp.target);
            }
        }
        None
    }

    fn visible_modules(&self) -> Vec<ModuleId> {
        let mut out = vec![self.current_mod];
        let mut idx = 0;
        while idx < out.len() {
            let m = out[idx];
            idx += 1;
            if let Some(imports) = self.ast.module_imports.get(m.0 as usize) {
                for imp in imports {
                    if imp.alias.is_none() && !out.contains(&imp.target) {
                        out.push(imp.target);
                    }
                }
            }
        }
        out
    }

    fn lookup_mmio(&self, target_mod: Option<ModuleId>, sym: SymbolId) -> Option<usize> {
        if let Some(m) = target_mod {
            return self.mmio_by_mod.get(&(m, sym)).copied();
        }
        for m in self.visible_modules() {
            if let Some(&idx) = self.mmio_by_mod.get(&(m, sym)) {
                return Some(idx);
            }
        }
        None
    }

    fn lookup_const(&self, target_mod: Option<ModuleId>, sym: SymbolId) -> Option<(Ty, u128)> {
        if let Some(m) = target_mod {
            return self.consts_by_mod.get(&(m, sym)).cloned();
        }
        for m in self.visible_modules() {
            if let Some(v) = self.consts_by_mod.get(&(m, sym)) {
                return Some(v.clone());
            }
        }
        None
    }

    fn lookup_struct(&self, target_mod: Option<ModuleId>, sym: SymbolId) -> Option<usize> {
        if let Some(m) = target_mod {
            return self.struct_by_mod.get(&(m, sym)).copied();
        }
        for m in self.visible_modules() {
            if let Some(&idx) = self.struct_by_mod.get(&(m, sym)) {
                return Some(idx);
            }
        }
        None
    }

    fn lookup_enum(&self, target_mod: Option<ModuleId>, sym: SymbolId) -> Option<usize> {
        if let Some(m) = target_mod {
            return self.enum_by_mod.get(&(m, sym)).copied();
        }
        for m in self.visible_modules() {
            if let Some(&idx) = self.enum_by_mod.get(&(m, sym)) {
                return Some(idx);
            }
        }
        None
    }

    fn lookup_fn(&self, target_mod: Option<ModuleId>, sym: SymbolId) -> Option<usize> {
        if let Some(m) = target_mod {
            return self.fn_by_mod.get(&(m, sym)).copied();
        }
        for m in self.visible_modules() {
            if let Some(&idx) = self.fn_by_mod.get(&(m, sym)) {
                return Some(idx);
            }
        }
        None
    }

    fn collect_items(&mut self) {
        // Pass 1: register struct & enum names per module so fields and function signatures can reference them.
        for (item_idx, item) in self.ast.items.iter().enumerate() {
            let m = self.item_mod(item_idx);
            match item {
                Item::Struct(s) => {
                    if self.struct_by_mod.contains_key(&(m, s.name))
                        || self.enum_by_mod.contains_key(&(m, s.name))
                    {
                        self.diags.error(
                            "E0033",
                            s.name_span,
                            format!("duplicate type '{}'", self.interner.resolve(s.name)),
                        );
                    } else {
                        let idx = self.structs.len();
                        let packed = s.attrs.iter().any(|a| matches!(a.kind, AttrKind::Packed));
                        self.struct_by_mod.insert((m, s.name), idx);
                        self.structs.push(ResolvedStruct {
                            name: s.name,
                            packed,
                            fields: Vec::new(),
                            field_index: HashMap::new(),
                        });
                    }
                }
                Item::Enum(e) => {
                    if self.struct_by_mod.contains_key(&(m, e.name))
                        || self.enum_by_mod.contains_key(&(m, e.name))
                    {
                        self.diags.error(
                            "E0033",
                            e.name_span,
                            format!("duplicate type '{}'", self.interner.resolve(e.name)),
                        );
                    } else {
                        let idx = self.enums.len();
                        self.enum_by_mod.insert((m, e.name), idx);
                        self.enums.push(ResolvedEnum {
                            name: e.name,
                            backing_ty: Ty::U8,
                            variants: HashMap::new(),
                        });
                    }
                }
                _ => {}
            }
        }

        // Pass 2: resolve struct fields, enum variants, mmio, consts, and fn signatures.
        for (item_idx, item) in self.ast.items.iter().enumerate() {
            let m = self.item_mod(item_idx);
            self.current_mod = m;
            match item {
                Item::Struct(s) => self.collect_struct(m, s),
                Item::Enum(e) => self.collect_enum(m, e),
                Item::Mmio(mm) => self.collect_mmio(m, mm),
                Item::Const(c) => self.collect_const(m, c),
                Item::Fn(f) => self.collect_fn(item_idx, m, f),
                Item::Import(_) => {}
            }
        }
    }

    fn collect_struct(&mut self, m: ModuleId, s: &StructDecl) {
        let Some(&idx) = self.struct_by_mod.get(&(m, s.name)) else {
            return;
        };
        let mut fields = Vec::with_capacity(s.fields.len());
        let mut field_index = HashMap::new();
        for f in &s.fields {
            if field_index.contains_key(&f.name) {
                self.diags.error(
                    "E0034",
                    f.name_span,
                    format!(
                        "duplicate field '{}' in struct '{}'",
                        self.interner.resolve(f.name),
                        self.interner.resolve(s.name)
                    ),
                );
                continue;
            }
            let ty = self.resolve_type(f.ty);
            let fi = fields.len();
            field_index.insert(f.name, fi);
            fields.push((f.name, ty));
        }
        self.structs[idx].fields = fields;
        self.structs[idx].field_index = field_index;
    }

    fn collect_enum(&mut self, m: ModuleId, e: &EnumDecl) {
        let Some(&idx) = self.enum_by_mod.get(&(m, e.name)) else {
            return;
        };
        let backing_ty = self.resolve_type(e.backing_ty);
        if !backing_ty.is_int() || backing_ty == Ty::IntLit {
            self.diags.error(
                "E0035",
                self.ast.ty(e.backing_ty).span,
                format!(
                    "enum '{}' backing type must be a fixed integer type, found '{}'",
                    self.interner.resolve(e.name),
                    backing_ty.display()
                ),
            );
            return;
        }
        let mut variants = HashMap::new();
        let mut next_val: u128 = 0;
        for v in &e.variants {
            if variants.contains_key(&v.name) {
                self.diags.error(
                    "E0036",
                    v.name_span,
                    format!(
                        "duplicate variant '{}' in enum '{}'",
                        self.interner.resolve(v.name),
                        self.interner.resolve(e.name)
                    ),
                );
                continue;
            }
            let val = v.value.unwrap_or(next_val);
            if !self.int_fits(val, &backing_ty) {
                self.diags.error(
                    "E0041",
                    v.span,
                    format!(
                        "enum variant '{}::{}' value {val} does not fit in '{}'",
                        self.interner.resolve(e.name),
                        self.interner.resolve(v.name),
                        backing_ty.display()
                    ),
                );
            }
            variants.insert(v.name, val);
            next_val = val.saturating_add(1);
        }
        self.enums[idx].backing_ty = backing_ty;
        self.enums[idx].variants = variants;
    }

    fn collect_mmio(&mut self, mod_id: ModuleId, m: &MmioDecl) {
        if self.mmio_by_mod.contains_key(&(mod_id, m.name)) {
            self.diags.error(
                "E0100",
                m.name_span,
                format!("duplicate MMIO block '{}'", self.interner.resolve(m.name)),
            );
            return;
        }

        let mut regs = Vec::new();
        let mut reg_by_name = HashMap::new();
        let mut offset_access: HashMap<u64, Vec<MmioAccess>> = HashMap::new();

        for reg in &m.regs {
            if reg_by_name.contains_key(&reg.name) {
                self.diags.error(
                    "E0104",
                    reg.name_span,
                    format!(
                        "duplicate register '{}' in MMIO block '{}'",
                        self.interner.resolve(reg.name),
                        self.interner.resolve(m.name)
                    ),
                );
                continue;
            }

            let addr = match m.base_addr.checked_add(reg.offset) {
                Some(a) => a,
                None => {
                    self.diags.error(
                        "E0105",
                        reg.span,
                        "MMIO register address overflows 64-bit address space",
                    );
                    continue;
                }
            };

            let align = reg.width.bytes();
            if addr % align != 0 {
                self.diags.error(
                    "E0106",
                    reg.span,
                    format!(
                        "MMIO register '{}.{}' at 0x{:x} is not {}-byte aligned",
                        self.interner.resolve(m.name),
                        self.interner.resolve(reg.name),
                        addr,
                        align
                    ),
                );
            }

            let entry = offset_access.entry(reg.offset).or_default();
            let conflict = entry.iter().any(|&prev| {
                !matches!(
                    (prev, reg.access),
                    (MmioAccess::Ro, MmioAccess::Wo) | (MmioAccess::Wo, MmioAccess::Ro)
                )
            });
            if conflict {
                self.diags.error(
                    "E0107",
                    reg.span,
                    format!(
                        "overlapping register offset 0x{:x} in '{}' with incompatible access mode '{}'",
                        reg.offset,
                        self.interner.resolve(m.name),
                        reg.access.as_str()
                    ),
                );
            }
            entry.push(reg.access);

            let width_bits = reg.width.bits();
            let mut bitfields = HashMap::new();
            for bf in &reg.bitfields {
                if bitfields.contains_key(&bf.name) {
                    self.diags.error(
                        "E0108",
                        bf.name_span,
                        format!(
                            "duplicate bitfield '{}' on register '{}.{}'",
                            self.interner.resolve(bf.name),
                            self.interner.resolve(m.name),
                            self.interner.resolve(reg.name)
                        ),
                    );
                    continue;
                }
                if bf.lo > bf.hi || bf.hi >= width_bits {
                    self.diags.error(
                        "E0109",
                        bf.span,
                        format!(
                            "bitfield '{}' range {}..={} is out of bounds for {}-bit register '{}'",
                            self.interner.resolve(bf.name),
                            bf.lo,
                            bf.hi,
                            width_bits,
                            self.interner.resolve(reg.name)
                        ),
                    );
                    continue;
                }
                bitfields.insert(
                    bf.name,
                    ResolvedBitfield {
                        lo: bf.lo,
                        hi: bf.hi,
                        is_single_bit: bf.is_single_bit,
                    },
                );
            }

            let idx = regs.len();
            reg_by_name.insert(reg.name, idx);
            regs.push(ResolvedMmioReg {
                name: reg.name,
                access: reg.access,
                width: reg.width,
                addr,
                bitfields,
            });
        }

        let block_idx = self.mmio_blocks.len();
        self.mmio_by_mod.insert((mod_id, m.name), block_idx);
        self.mmio_blocks.push(ResolvedMmio {
            name: m.name,
            base_addr: m.base_addr,
            regs,
            reg_by_name,
        });
    }

    fn collect_const(&mut self, mod_id: ModuleId, c: &ConstDecl) {
        let ty = self.resolve_type(c.ty);
        if !ty.is_int() {
            self.diags.error(
                "E0040",
                c.span,
                "v1 'const' declarations currently support integer types only",
            );
            return;
        }
        if let ExprKind::IntLit(val) = self.ast.expr(c.init).kind {
            if !self.int_fits(val, &ty) {
                self.diags.error(
                    "E0041",
                    self.ast.expr(c.init).span,
                    format!(
                        "constant value {val} does not fit in type '{}'",
                        ty.display()
                    ),
                );
            }
            self.consts_by_mod.insert((mod_id, c.name), (ty, val));
        } else {
            self.diags.error(
                "E0042",
                self.ast.expr(c.init).span,
                "v1 'const' initializer must be an integer literal",
            );
        }
    }

    fn collect_fn(&mut self, item_idx: usize, mod_id: ModuleId, f: &FnDecl) {
        if self.fn_by_mod.contains_key(&(mod_id, f.name)) {
            self.diags.error(
                "E0030",
                f.name_span,
                format!("duplicate function '{}'", self.interner.resolve(f.name)),
            );
            return;
        }

        let mut meta = FnEffects {
            is_entry: false,
            is_naked: false,
            is_irq: false,
            is_no_mangle: false,
            allow_recursion: false,
            recursion_max_depth: None,
            section: None,
            effects: Effects {
                no_fp: false,
                irq_safe: false,
                no_alloc: true, // v1 default
            },
        };

        for attr in &f.attrs {
            match &attr.kind {
                AttrKind::Entry => meta.is_entry = true,
                AttrKind::Naked => meta.is_naked = true,
                AttrKind::Irq => {
                    meta.is_irq = true;
                    meta.effects.irq_safe = true;
                    meta.effects.no_fp = true;
                    meta.effects.no_alloc = true;
                }
                AttrKind::NoFp => meta.effects.no_fp = true,
                AttrKind::IrqSafe => {
                    meta.effects.irq_safe = true;
                    meta.effects.no_fp = true;
                    meta.effects.no_alloc = true;
                }
                AttrKind::NoAlloc => meta.effects.no_alloc = true,
                AttrKind::NoMangle => meta.is_no_mangle = true,
                AttrKind::Allow(AllowRule::Recursion { max_depth }) => {
                    meta.allow_recursion = true;
                    if max_depth.is_some() {
                        meta.recursion_max_depth = *max_depth;
                    }
                }
                AttrKind::Section(s) => {
                    if s.is_empty() {
                        self.diags
                            .error("E0304", attr.span, "section name cannot be empty");
                    } else {
                        meta.section = Some(s.clone());
                    }
                }
                AttrKind::Packed | AttrKind::ReprC => {
                    self.diags.error(
                        "E0014",
                        attr.span,
                        "'@packed' and '@repr(C)' are only valid on 'struct' declarations",
                    );
                }
            }
        }

        let mut params = Vec::with_capacity(f.params.len());
        for p in &f.params {
            let p_ty = self.resolve_type(p.ty);
            params.push((p.name, p_ty));
        }
        let ret_ty = f.ret_ty.map(|id| self.resolve_type(id)).unwrap_or(Ty::Unit);

        let fn_id = self.fn_sigs.len();
        let raw_name = self.interner.resolve(f.name);
        let link_name =
            if mod_id == ModuleId(0) || meta.is_entry || meta.is_irq || meta.is_no_mangle {
                raw_name.to_owned()
            } else {
                format!("m{}__{raw_name}", mod_id.0)
            };

        if meta.is_irq {
            if !params.is_empty() {
                self.diags.error(
                    "E0305",
                    f.name_span,
                    "'@irq' handler cannot take parameters",
                );
            }
            if ret_ty != Ty::Unit {
                self.diags.error(
                    "E0305",
                    f.name_span,
                    "'@irq' handler must return '()' (omit return type)",
                );
            }
        }

        if meta.is_entry {
            if let Some(prev_id) = self.entry_fn {
                self.diags.error(
                    "E0302",
                    f.name_span,
                    format!(
                        "multiple '@entry' functions defined (previous: '{}')",
                        self.interner.resolve(self.fn_sigs[prev_id].name)
                    ),
                );
            } else {
                self.entry_fn = Some(fn_id);
            }
            if !params.is_empty() {
                self.diags.error(
                    "E0302",
                    f.name_span,
                    "'@entry' function cannot take parameters",
                );
            }
            if ret_ty != Ty::Never {
                self.diags.error(
                    "E0302",
                    f.name_span,
                    "'@entry' function must have diverging return type '-> !'",
                );
            }
        }

        self.fn_by_mod.insert((mod_id, f.name), fn_id);
        self.item_fn_ids.insert(item_idx, fn_id);
        self.fn_sigs.push(FnSig {
            id: fn_id,
            module: mod_id,
            name: f.name,
            link_name,
            params,
            ret_ty,
            meta,
            span: f.span,
        });
    }

    fn resolve_type(&mut self, id: TypeId) -> Ty {
        let node = self.ast.ty(id);
        match &node.kind {
            TypeKind::Unit => Ty::Unit,
            TypeKind::Never => Ty::Never,
            TypeKind::Slice { mutable, elem } => Ty::Slice {
                mutable: *mutable,
                elem: Box::new(self.resolve_type(*elem)),
            },
            TypeKind::Array { elem, len } => {
                if *len == 0 {
                    self.diags
                        .error("E0032", node.span, "array length must be at least 1");
                }
                Ty::Array {
                    elem: Box::new(self.resolve_type(*elem)),
                    len: *len,
                }
            }
            TypeKind::Ptr { mutable, elem } => Ty::Ptr {
                mutable: *mutable,
                elem: Box::new(self.resolve_type(*elem)),
            },
            TypeKind::Qualified {
                ns,
                ns_span,
                name,
                name_span,
            } => {
                let Some(target_mod) = self.resolve_ns_alias(*ns) else {
                    self.diags.error(
                        "E0081",
                        *ns_span,
                        format!("unknown import namespace '{}'", self.interner.resolve(*ns)),
                    );
                    return Ty::Error;
                };
                if let Some(idx) = self.lookup_struct(Some(target_mod), *name) {
                    Ty::Struct(idx)
                } else if let Some(idx) = self.lookup_enum(Some(target_mod), *name) {
                    Ty::Enum(idx)
                } else {
                    self.diags.error(
                        "E0031",
                        *name_span,
                        format!(
                            "namespace '{}' has no type '{}'",
                            self.interner.resolve(*ns),
                            self.interner.resolve(*name)
                        ),
                    );
                    Ty::Error
                }
            }
            TypeKind::Named(sym) => match self.interner.resolve(*sym) {
                "u8" => Ty::U8,
                "u16" => Ty::U16,
                "u32" => Ty::U32,
                "u64" => Ty::U64,
                "usize" => Ty::Usize,
                "i8" => Ty::I8,
                "i16" => Ty::I16,
                "i32" => Ty::I32,
                "i64" => Ty::I64,
                "isize" => Ty::Isize,
                "bool" => Ty::Bool,
                other => {
                    if let Some(idx) = self.lookup_struct(None, *sym) {
                        Ty::Struct(idx)
                    } else if let Some(idx) = self.lookup_enum(None, *sym) {
                        Ty::Enum(idx)
                    } else {
                        self.diags
                            .error("E0031", node.span, format!("unknown type '{other}'"));
                        Ty::Error
                    }
                }
            },
        }
    }

    fn check_functions(&mut self) {
        let items_len = self.ast.items.len();
        for i in 0..items_len {
            let f = match &self.ast.items[i] {
                Item::Fn(f) => f,
                _ => continue,
            };
            let Some(&fn_id) = self.item_fn_ids.get(&i) else {
                continue;
            };
            let sig = self.fn_sigs[fn_id].clone();

            self.current_mod = sig.module;
            self.current_fn = Some(fn_id);
            self.call_graph.entry(fn_id).or_default();
            self.fn_reads_volatile.entry(fn_id).or_insert(false);

            // @naked rule: body may only contain asm(...) statements
            if sig.meta.is_naked {
                let mut has_asm = false;
                for &stmt_id in &f.body {
                    match &self.ast.stmt(stmt_id).kind {
                        StmtKind::Asm { .. } => has_asm = true,
                        _ => {
                            self.diags.error(
                                "E0301",
                                self.ast.stmt(stmt_id).span,
                                format!(
                                    "'@naked' function '{}' may only contain inline 'asm' statements",
                                    self.interner.resolve(f.name)
                                ),
                            );
                        }
                    }
                }
                if !has_asm {
                    self.diags.error(
                        "E0301",
                        f.name_span,
                        format!(
                            "'@naked' function '{}' must contain at least one 'asm' statement",
                            self.interner.resolve(f.name)
                        ),
                    );
                }
            }

            self.scopes.clear();
            self.push_scope();
            for (p_name, p_ty) in &sig.params {
                self.define_var(*p_name, p_ty.clone(), false);
            }

            let diverges = self.check_block(&f.body, &sig.ret_ty);
            self.pop_scope();

            if sig.ret_ty != Ty::Unit && !diverges {
                if sig.ret_ty == Ty::Never {
                    self.diags.error(
                        "E0050",
                        f.name_span,
                        format!(
                            "diverging function '{}' ('-> !') may return",
                            self.interner.resolve(f.name)
                        ),
                    );
                } else {
                    self.diags.error(
                        "E0051",
                        f.name_span,
                        format!(
                            "function '{}' does not return a value of type '{}' on all paths",
                            self.interner.resolve(f.name),
                            sig.ret_ty.display()
                        ),
                    );
                }
            }
            self.current_fn = None;
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn define_var(&mut self, name: SymbolId, ty: Ty, mutable: bool) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, VarInfo { ty, mutable });
        }
    }

    fn lookup_var(&self, name: SymbolId) -> Option<&VarInfo> {
        for scope in self.scopes.iter().rev() {
            if let Some(v) = scope.get(&name) {
                return Some(v);
            }
        }
        None
    }

    fn check_block(&mut self, stmts: &[StmtId], ret_ty: &Ty) -> bool {
        let mut diverges = false;
        for &stmt_id in stmts {
            if self.check_stmt(stmt_id, ret_ty) {
                diverges = true;
            }
        }
        diverges
    }

    /// Returns true if the statement unconditionally diverges (returns / loops forever / noreturn asm).
    fn check_stmt(&mut self, stmt_id: StmtId, ret_ty: &Ty) -> bool {
        let node = self.ast.stmt(stmt_id);
        let span = node.span;
        match &node.kind {
            StmtKind::Let {
                name,
                mutable,
                ty,
                init,
                ..
            } => {
                let annotated = ty.map(|id| self.resolve_type(id));
                let init_ty = self.check_expr(*init, annotated.as_ref());
                let final_ty = match annotated {
                    Some(ann) => {
                        self.expect_assignable(&ann, &init_ty, self.ast.expr(*init).span);
                        ann
                    }
                    None => {
                        if init_ty == Ty::IntLit {
                            self.expr_types[init.0 as usize] = Ty::U64;
                            Ty::U64
                        } else {
                            init_ty
                        }
                    }
                };
                self.define_var(*name, final_ty, *mutable);
                false
            }
            StmtKind::Assign { target, op, value } => {
                self.check_assign(stmt_id, *target, *op, *value, span);
                false
            }
            StmtKind::Expr(e) => {
                let ty = self.check_expr(*e, None);
                ty == Ty::Never
            }
            StmtKind::Return(opt) => {
                match opt {
                    Some(e) => {
                        let ty = self.check_expr(*e, Some(ret_ty));
                        self.expect_assignable(ret_ty, &ty, self.ast.expr(*e).span);
                    }
                    None => {
                        if *ret_ty != Ty::Unit && *ret_ty != Ty::Error {
                            self.diags.error(
                                "E0052",
                                span,
                                format!("expected return value of type '{}'", ret_ty.display()),
                            );
                        }
                    }
                }
                true
            }
            StmtKind::Wait { cond, timeout } => {
                let ty = self.check_expr(*cond, Some(&Ty::Bool));
                if ty != Ty::Bool && ty != Ty::Error {
                    self.diags.error(
                        "E0053",
                        self.ast.expr(*cond).span,
                        format!("'wait' condition must be 'bool', found '{}'", ty.display()),
                    );
                }
                self.wait_checks.push((*cond, span));
                if let Some((limit, on_timeout)) = timeout {
                    let lim_ty = self.check_expr(*limit, Some(&Ty::U64));
                    self.expect_assignable(&Ty::U64, &lim_ty, self.ast.expr(*limit).span);
                    self.push_scope();
                    self.check_block(on_timeout, ret_ty);
                    self.pop_scope();
                }
                false
            }
            StmtKind::If {
                cond,
                then_body,
                else_body,
            } => {
                let ty = self.check_expr(*cond, Some(&Ty::Bool));
                if ty != Ty::Bool && ty != Ty::Error {
                    self.diags.error(
                        "E0054",
                        self.ast.expr(*cond).span,
                        format!("'if' condition must be 'bool', found '{}'", ty.display()),
                    );
                }
                self.push_scope();
                let then_div = self.check_block(then_body, ret_ty);
                self.pop_scope();
                let else_div = if let Some(eb) = else_body {
                    self.push_scope();
                    let d = self.check_block(eb, ret_ty);
                    self.pop_scope();
                    d
                } else {
                    false
                };
                then_div && else_div
            }
            StmtKind::While { cond, body } => {
                let ty = self.check_expr(*cond, Some(&Ty::Bool));
                if ty != Ty::Bool && ty != Ty::Error {
                    self.diags.error(
                        "E0055",
                        self.ast.expr(*cond).span,
                        format!("'while' condition must be 'bool', found '{}'", ty.display()),
                    );
                }
                self.loop_depth += 1;
                self.push_scope();
                self.check_block(body, ret_ty);
                self.pop_scope();
                self.loop_depth -= 1;
                false
            }
            StmtKind::Loop { body } => {
                self.loop_depth += 1;
                self.push_scope();
                self.check_block(body, ret_ty);
                self.pop_scope();
                self.loop_depth -= 1;
                // Simple conservative divergence check: `loop` without `break` diverges.
                !block_has_break(self.ast, body)
            }
            StmtKind::For {
                var, iter, body, ..
            } => {
                let iter_ty = self.check_expr(*iter, None);
                let elem_ty = match iter_ty {
                    Ty::Slice { elem, .. } | Ty::Array { elem, .. } => *elem,
                    Ty::Error => Ty::Error,
                    other => {
                        self.diags.error(
                            "E0056",
                            self.ast.expr(*iter).span,
                            format!(
                                "'for' requires a slice or array operand, found '{}'",
                                other.display()
                            ),
                        );
                        Ty::Error
                    }
                };
                self.loop_depth += 1;
                self.push_scope();
                self.define_var(*var, elem_ty, false);
                self.check_block(body, ret_ty);
                self.pop_scope();
                self.loop_depth -= 1;
                false
            }
            StmtKind::Break | StmtKind::Continue => {
                if self.loop_depth == 0 {
                    self.diags
                        .error("E0057", span, "'break'/'continue' outside of a loop");
                }
                true
            }
            StmtKind::Asm { options, .. } => options.iter().any(|o| o == "noreturn"),
        }
    }

    fn check_assign(
        &mut self,
        stmt_id: StmtId,
        target: ExprId,
        op: AssignOp,
        value: ExprId,
        stmt_span: Span,
    ) {
        let target_node = self.ast.expr(target);
        match &target_node.kind {
            ExprKind::Ident(sym) => {
                let Some(info) = self.lookup_var(*sym) else {
                    self.diags.error(
                        "E0060",
                        target_node.span,
                        format!("unknown variable '{}'", self.interner.resolve(*sym)),
                    );
                    return;
                };
                let var_ty = info.ty.clone();
                if !info.mutable {
                    self.diags.error(
                        "E0061",
                        target_node.span,
                        format!(
                            "cannot assign to immutable variable '{}' (declare with 'let mut')",
                            self.interner.resolve(*sym)
                        ),
                    );
                }
                let val_ty = self.check_expr(value, Some(&var_ty));
                self.expect_assignable(&var_ty, &val_ty, self.ast.expr(value).span);
                self.assign_targets
                    .insert(stmt_id, AssignTarget::Local(*sym));
            }
            ExprKind::Field {
                base,
                field,
                field_span,
            } => {
                // Check for Mmio.reg or Mmio.reg.bitfield
                let base_ty = self.check_expr_raw(*base, None);
                match base_ty {
                    Ty::MmioBlock(block_idx) => {
                        let block = &self.mmio_blocks[block_idx];
                        let Some(&reg_idx) = block.reg_by_name.get(field) else {
                            self.diags.error(
                                "E0110",
                                *field_span,
                                format!(
                                    "MMIO block '{}' has no register '{}'",
                                    self.interner.resolve(block.name),
                                    self.interner.resolve(*field)
                                ),
                            );
                            return;
                        };
                        let reg = &block.regs[reg_idx];
                        let reg_name = format!(
                            "{}.{}",
                            self.interner.resolve(block.name),
                            self.interner.resolve(reg.name)
                        );
                        if reg.access == MmioAccess::Ro {
                            self.diags.error(
                                "E0101",
                                target_node.span,
                                format!("cannot write read-only MMIO register '{reg_name}'"),
                            );
                            return;
                        }
                        if op != AssignOp::Assign && reg.access == MmioAccess::Wo {
                            self.diags.error(
                                "E0103",
                                stmt_span,
                                format!(
                                    "cannot perform read-modify-write on write-only MMIO register '{reg_name}'"
                                ),
                            );
                            return;
                        }
                        let reg_ty = Ty::from_reg_width(reg.width);
                        let addr = reg.addr;
                        let width = reg.width;
                        let val_ty = self.check_expr(value, Some(&reg_ty));
                        self.expect_assignable(&reg_ty, &val_ty, self.ast.expr(value).span);
                        self.assign_targets
                            .insert(stmt_id, AssignTarget::MmioReg { addr, width });
                    }
                    Ty::MmioRegRef { block, reg } => {
                        let b = &self.mmio_blocks[block];
                        let r = &b.regs[reg];
                        let reg_name = format!(
                            "{}.{}",
                            self.interner.resolve(b.name),
                            self.interner.resolve(r.name)
                        );
                        let Some(&bf) = r.bitfields.get(field) else {
                            self.diags.error(
                                "E0111",
                                *field_span,
                                format!(
                                    "MMIO register '{reg_name}' has no bitfield '{}'",
                                    self.interner.resolve(*field)
                                ),
                            );
                            return;
                        };
                        match r.access {
                            MmioAccess::Ro => {
                                self.diags.error(
                                    "E0101",
                                    target_node.span,
                                    format!(
                                        "cannot write read-only MMIO register '{reg_name}.{}'",
                                        self.interner.resolve(*field)
                                    ),
                                );
                                return;
                            }
                            MmioAccess::Wo => {
                                self.diags.push(
                                    Diagnostic::error(
                                        "E0103",
                                        target_node.span,
                                        format!(
                                            "cannot write bitfield '{reg_name}.{}' on write-only register",
                                            self.interner.resolve(*field)
                                        ),
                                    )
                                    .with_note(
                                        "bitfield updates require reading the register first; write the full register value instead",
                                    ),
                                );
                                return;
                            }
                            MmioAccess::Rw | MmioAccess::W1c => {}
                        }
                        if op != AssignOp::Assign {
                            self.diags.error(
                                "E0112",
                                stmt_span,
                                "compound assignment is not supported on MMIO bitfields; use '='",
                            );
                            return;
                        }
                        let expected_ty = if bf.is_single_bit {
                            Ty::Bool
                        } else {
                            Ty::from_reg_width(r.width)
                        };
                        let addr = r.addr;
                        let width = r.width;
                        let access = r.access;
                        let val_ty = self.check_expr(value, Some(&expected_ty));
                        self.expect_assignable(&expected_ty, &val_ty, self.ast.expr(value).span);
                        self.assign_targets.insert(
                            stmt_id,
                            AssignTarget::MmioBitfield {
                                addr,
                                width,
                                access,
                                lo: bf.lo,
                                hi: bf.hi,
                                is_single_bit: bf.is_single_bit,
                            },
                        );
                    }
                    Ty::Struct(struct_idx) => {
                        let ExprKind::Ident(var_sym) = self.ast.expr(*base).kind else {
                            self.diags.error(
                                "E0062",
                                target_node.span,
                                "struct field assignment requires a mutable local variable",
                            );
                            return;
                        };
                        let Some(info) = self.lookup_var(var_sym) else {
                            return;
                        };
                        if !info.mutable {
                            self.diags.error(
                                "E0061",
                                target_node.span,
                                format!(
                                    "cannot assign to field of immutable variable '{}' (declare with 'let mut')",
                                    self.interner.resolve(var_sym)
                                ),
                            );
                        }
                        let st = &self.structs[struct_idx];
                        let Some(&field_idx) = st.field_index.get(field) else {
                            self.diags.error(
                                "E0063",
                                *field_span,
                                format!(
                                    "struct '{}' has no field '{}'",
                                    self.interner.resolve(st.name),
                                    self.interner.resolve(*field)
                                ),
                            );
                            return;
                        };
                        let field_ty = st.fields[field_idx].1.clone();
                        let val_ty = self.check_expr(value, Some(&field_ty));
                        self.expect_assignable(&field_ty, &val_ty, self.ast.expr(value).span);
                        self.assign_targets.insert(
                            stmt_id,
                            AssignTarget::StructField {
                                var: var_sym,
                                struct_idx,
                                field_idx,
                                field_ty,
                            },
                        );
                    }
                    _ => {
                        self.diags
                            .error("E0062", target_node.span, "invalid assignment target");
                    }
                }
            }
            ExprKind::Index { base, index } => {
                let ExprKind::Ident(var_sym) = self.ast.expr(*base).kind else {
                    self.diags.error(
                        "E0062",
                        target_node.span,
                        "indexed assignment requires a mutable array variable",
                    );
                    return;
                };
                let Some(info) = self.lookup_var(var_sym) else {
                    self.diags.error(
                        "E0060",
                        self.ast.expr(*base).span,
                        format!("unknown variable '{}'", self.interner.resolve(var_sym)),
                    );
                    return;
                };
                let var_ty = info.ty.clone();
                if !info.mutable {
                    self.diags.error(
                        "E0061",
                        target_node.span,
                        format!(
                            "cannot assign into immutable array '{}' (declare with 'let mut')",
                            self.interner.resolve(var_sym)
                        ),
                    );
                }
                let Ty::Array { elem, len } = var_ty else {
                    self.diags.error(
                        "E0062",
                        target_node.span,
                        format!("cannot assign by index into type '{}'", var_ty.display()),
                    );
                    return;
                };
                let idx_ty = self.check_expr(*index, Some(&Ty::Usize));
                self.expect_assignable(&Ty::Usize, &idx_ty, self.ast.expr(*index).span);
                let val_ty = self.check_expr(value, Some(&elem));
                self.expect_assignable(&elem, &val_ty, self.ast.expr(value).span);
                self.assign_targets.insert(
                    stmt_id,
                    AssignTarget::ArrayIndex {
                        var: var_sym,
                        index: *index,
                        elem_ty: *elem,
                        len,
                    },
                );
            }
            _ => {
                self.diags
                    .error("E0062", target_node.span, "invalid assignment target");
            }
        }
    }

    /// Type-check an expression in value position (decays `MmioRegRef` to a volatile read).
    fn check_expr(&mut self, id: ExprId, expected: Option<&Ty>) -> Ty {
        let ty = self.check_expr_raw(id, expected);
        match ty {
            Ty::MmioRegRef { block, reg } => {
                let b = &self.mmio_blocks[block];
                let r = &b.regs[reg];
                if r.access == MmioAccess::Wo {
                    self.diags.error(
                        "E0102",
                        self.ast.expr(id).span,
                        format!(
                            "cannot read write-only MMIO register '{}.{}'",
                            self.interner.resolve(b.name),
                            self.interner.resolve(r.name)
                        ),
                    );
                    self.expr_types[id.0 as usize] = Ty::Error;
                    return Ty::Error;
                }
                let val_ty = Ty::from_reg_width(r.width);
                self.expr_types[id.0 as usize] = val_ty.clone();
                self.expr_res[id.0 as usize] = ExprResolution::MmioRead {
                    addr: r.addr,
                    width: r.width,
                };
                self.expr_volatile[id.0 as usize] = true;
                if let Some(cur) = self.current_fn {
                    self.fn_reads_volatile.insert(cur, true);
                }
                val_ty
            }
            Ty::MmioBlock(block_idx) => {
                let b = &self.mmio_blocks[block_idx];
                self.diags.error(
                    "E0113",
                    self.ast.expr(id).span,
                    format!(
                        "MMIO block '{}' cannot be used as a value; select a register",
                        self.interner.resolve(b.name)
                    ),
                );
                self.expr_types[id.0 as usize] = Ty::Error;
                Ty::Error
            }
            other => other,
        }
    }

    fn check_expr_raw(&mut self, id: ExprId, expected: Option<&Ty>) -> Ty {
        let node = self.ast.expr(id);
        let span = node.span;
        let ty = match &node.kind {
            ExprKind::IntLit(val) => {
                if let Some(exp) = expected.filter(|t| t.is_int() && **t != Ty::IntLit) {
                    if !self.int_fits(*val, exp) {
                        self.diags.error(
                            "E0041",
                            span,
                            format!(
                                "integer literal {val} does not fit in type '{}'",
                                exp.display()
                            ),
                        );
                    }
                    exp.clone()
                } else {
                    Ty::IntLit
                }
            }
            ExprKind::BoolLit(_) => Ty::Bool,
            ExprKind::StrLit(_) => Ty::Slice {
                mutable: false,
                elem: Box::new(Ty::U8),
            },
            ExprKind::Ident(sym) => {
                if let Some(v) = self.lookup_var(*sym) {
                    v.ty.clone()
                } else if let Some(target_mod) = self.resolve_ns_alias(*sym) {
                    Ty::Module(target_mod)
                } else if let Some(block_idx) = self.lookup_mmio(None, *sym) {
                    Ty::MmioBlock(block_idx)
                } else if let Some((cty, cval)) = self.lookup_const(None, *sym) {
                    self.expr_res[id.0 as usize] = ExprResolution::ConstInt(cval);
                    cty
                } else {
                    self.diags.error(
                        "E0060",
                        span,
                        format!("unknown identifier '{}'", self.interner.resolve(*sym)),
                    );
                    Ty::Error
                }
            }
            ExprKind::Field {
                base,
                field,
                field_span,
            } => {
                let base_ty = self.check_expr_raw(*base, None);
                match base_ty {
                    Ty::Module(target_mod) => {
                        if let Some(block_idx) = self.lookup_mmio(Some(target_mod), *field) {
                            Ty::MmioBlock(block_idx)
                        } else if let Some((cty, cval)) =
                            self.lookup_const(Some(target_mod), *field)
                        {
                            self.expr_res[id.0 as usize] = ExprResolution::ConstInt(cval);
                            cty
                        } else {
                            self.diags.error(
                                "E0060",
                                *field_span,
                                format!(
                                    "imported module has no item '{}'",
                                    self.interner.resolve(*field)
                                ),
                            );
                            Ty::Error
                        }
                    }
                    Ty::MmioBlock(block_idx) => {
                        let b = &self.mmio_blocks[block_idx];
                        if let Some(&reg_idx) = b.reg_by_name.get(field) {
                            Ty::MmioRegRef {
                                block: block_idx,
                                reg: reg_idx,
                            }
                        } else {
                            self.diags.error(
                                "E0110",
                                *field_span,
                                format!(
                                    "MMIO block '{}' has no register '{}'",
                                    self.interner.resolve(b.name),
                                    self.interner.resolve(*field)
                                ),
                            );
                            Ty::Error
                        }
                    }
                    Ty::MmioRegRef { block, reg } => {
                        let b = &self.mmio_blocks[block];
                        let r = &b.regs[reg];
                        if r.access == MmioAccess::Wo {
                            self.diags.error(
                                "E0102",
                                span,
                                format!(
                                    "cannot read bitfield '{}' from write-only MMIO register '{}.{}'",
                                    self.interner.resolve(*field),
                                    self.interner.resolve(b.name),
                                    self.interner.resolve(r.name)
                                ),
                            );
                            Ty::Error
                        } else if let Some(&bf) = r.bitfields.get(field) {
                            self.expr_res[id.0 as usize] = ExprResolution::MmioBitfieldRead {
                                addr: r.addr,
                                width: r.width,
                                lo: bf.lo,
                                hi: bf.hi,
                                is_single_bit: bf.is_single_bit,
                            };
                            self.expr_volatile[id.0 as usize] = true;
                            if let Some(cur) = self.current_fn {
                                self.fn_reads_volatile.insert(cur, true);
                            }
                            if bf.is_single_bit {
                                Ty::Bool
                            } else {
                                Ty::from_reg_width(r.width)
                            }
                        } else {
                            self.diags.error(
                                "E0111",
                                *field_span,
                                format!(
                                    "MMIO register '{}.{}' has no bitfield '{}'",
                                    self.interner.resolve(b.name),
                                    self.interner.resolve(r.name),
                                    self.interner.resolve(*field)
                                ),
                            );
                            Ty::Error
                        }
                    }
                    Ty::Slice { .. } if self.interner.resolve(*field) == "len" => Ty::Usize,
                    Ty::Array { len, .. } if self.interner.resolve(*field) == "len" => {
                        self.expr_res[id.0 as usize] = ExprResolution::ConstInt(len as u128);
                        Ty::Usize
                    }
                    Ty::Struct(struct_idx) => {
                        let st = &self.structs[struct_idx];
                        if let Some(&field_idx) = st.field_index.get(field) {
                            self.expr_res[id.0 as usize] = ExprResolution::StructField {
                                struct_idx,
                                field_idx,
                            };
                            self.expr_volatile[id.0 as usize] = self.expr_volatile[base.0 as usize];
                            st.fields[field_idx].1.clone()
                        } else {
                            self.diags.error(
                                "E0063",
                                *field_span,
                                format!(
                                    "struct '{}' has no field '{}'",
                                    self.interner.resolve(st.name),
                                    self.interner.resolve(*field)
                                ),
                            );
                            Ty::Error
                        }
                    }
                    Ty::Error => Ty::Error,
                    other => {
                        self.diags.error(
                            "E0063",
                            *field_span,
                            format!(
                                "type '{}' has no field '{}'",
                                other.display(),
                                self.interner.resolve(*field)
                            ),
                        );
                        Ty::Error
                    }
                }
            }
            ExprKind::Index { base, index } => {
                let base_ty = self.check_expr(*base, None);
                let idx_ty = self.check_expr(*index, Some(&Ty::Usize));
                self.expect_assignable(&Ty::Usize, &idx_ty, self.ast.expr(*index).span);
                self.expr_volatile[id.0 as usize] =
                    self.expr_volatile[base.0 as usize] || self.expr_volatile[index.0 as usize];
                match base_ty {
                    Ty::Slice { elem, .. } | Ty::Array { elem, .. } => *elem,
                    Ty::Error => Ty::Error,
                    other => {
                        self.diags.error(
                            "E0064",
                            span,
                            format!("cannot index into type '{}'", other.display()),
                        );
                        Ty::Error
                    }
                }
            }
            ExprKind::Call {
                callee,
                callee_span,
                args,
            } => {
                let Some(fn_id) = self.lookup_fn(None, *callee) else {
                    self.diags.error(
                        "E0065",
                        *callee_span,
                        format!("unknown function '{}'", self.interner.resolve(*callee)),
                    );
                    for a in args {
                        self.check_expr(*a, None);
                    }
                    return Ty::Error;
                };
                self.check_call_target(id, fn_id, *callee_span, args, span)
            }
            ExprKind::NsCall {
                ns,
                ns_span,
                callee,
                callee_span,
                args,
            } => {
                let Some(target_mod) = self.resolve_ns_alias(*ns) else {
                    self.diags.error(
                        "E0081",
                        *ns_span,
                        format!("unknown import namespace '{}'", self.interner.resolve(*ns)),
                    );
                    for a in args {
                        self.check_expr(*a, None);
                    }
                    return Ty::Error;
                };
                let Some(fn_id) = self.lookup_fn(Some(target_mod), *callee) else {
                    self.diags.error(
                        "E0065",
                        *callee_span,
                        format!(
                            "namespace '{}' has no function '{}'",
                            self.interner.resolve(*ns),
                            self.interner.resolve(*callee)
                        ),
                    );
                    for a in args {
                        self.check_expr(*a, None);
                    }
                    return Ty::Error;
                };
                self.check_call_target(id, fn_id, *callee_span, args, span)
            }
            ExprKind::Unary { op, expr } => {
                let inner_ty = match op {
                    UnaryOp::Not => {
                        let t = self.check_expr(*expr, Some(&Ty::Bool));
                        if t != Ty::Bool && t != Ty::Error {
                            self.diags.error(
                                "E0067",
                                span,
                                format!("'!' requires 'bool', found '{}'", t.display()),
                            );
                        }
                        Ty::Bool
                    }
                    UnaryOp::Neg | UnaryOp::BitNot => {
                        let t = self.check_expr(*expr, expected);
                        if !t.is_int() && t != Ty::Error {
                            self.diags.error(
                                "E0068",
                                span,
                                format!("unary operator requires integer, found '{}'", t.display()),
                            );
                        }
                        t
                    }
                };
                self.expr_volatile[id.0 as usize] = self.expr_volatile[expr.0 as usize];
                inner_ty
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let out_ty = match op {
                    BinaryOp::And | BinaryOp::Or => {
                        let lt = self.check_expr(*lhs, Some(&Ty::Bool));
                        let rt = self.check_expr(*rhs, Some(&Ty::Bool));
                        self.expect_assignable(&Ty::Bool, &lt, self.ast.expr(*lhs).span);
                        self.expect_assignable(&Ty::Bool, &rt, self.ast.expr(*rhs).span);
                        Ty::Bool
                    }
                    BinaryOp::Eq
                    | BinaryOp::Ne
                    | BinaryOp::Lt
                    | BinaryOp::Le
                    | BinaryOp::Gt
                    | BinaryOp::Ge => {
                        let lt = self.check_expr(*lhs, None);
                        let rt =
                            self.check_expr(*rhs, if lt != Ty::IntLit { Some(&lt) } else { None });
                        let resolved = self.unify_numeric(&lt, &rt, *lhs, *rhs);
                        if matches!(
                            op,
                            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge
                        ) && !resolved.is_int()
                            && resolved != Ty::Error
                        {
                            self.diags.error(
                                "E0069",
                                span,
                                format!(
                                    "ordering comparison requires integer operands, found '{}'",
                                    resolved.display()
                                ),
                            );
                        } else if lt != rt
                            && lt != Ty::IntLit
                            && rt != Ty::IntLit
                            && lt != Ty::Error
                            && rt != Ty::Error
                        {
                            self.diags.error(
                                "E0070",
                                span,
                                format!(
                                    "mismatched types in comparison: '{}' and '{}'",
                                    lt.display(),
                                    rt.display()
                                ),
                            );
                        }
                        Ty::Bool
                    }
                    BinaryOp::Add
                    | BinaryOp::Sub
                    | BinaryOp::Mul
                    | BinaryOp::Div
                    | BinaryOp::Rem
                    | BinaryOp::BitAnd
                    | BinaryOp::BitOr
                    | BinaryOp::BitXor
                    | BinaryOp::Shl
                    | BinaryOp::Shr => {
                        let lt = self.check_expr(*lhs, expected);
                        let hint = if lt != Ty::IntLit && lt != Ty::Error {
                            Some(&lt)
                        } else {
                            expected
                        };
                        let rt = self.check_expr(*rhs, hint);
                        let resolved = self.unify_numeric(&lt, &rt, *lhs, *rhs);
                        if !resolved.is_int() && resolved != Ty::Error {
                            self.diags.error(
                                "E0071",
                                span,
                                format!(
                                    "arithmetic/bitwise operator requires integer operands, found '{}' and '{}'",
                                    lt.display(),
                                    rt.display()
                                ),
                            );
                            Ty::Error
                        } else {
                            resolved
                        }
                    }
                };
                self.expr_volatile[id.0 as usize] =
                    self.expr_volatile[lhs.0 as usize] || self.expr_volatile[rhs.0 as usize];
                out_ty
            }
            ExprKind::Cast { expr, ty } => {
                let target = self.resolve_type(*ty);
                let src_ty = self.check_expr(*expr, None);
                self.expr_volatile[id.0 as usize] = self.expr_volatile[expr.0 as usize];
                let valid =
                    (src_ty.is_int() || src_ty == Ty::Bool || matches!(src_ty, Ty::Enum(_)))
                        && (target.is_int() || target == Ty::Bool || matches!(target, Ty::Enum(_)));
                if !valid && src_ty != Ty::Error && target != Ty::Error {
                    self.diags.error(
                        "E0072",
                        span,
                        format!(
                            "cannot cast '{}' to '{}'",
                            src_ty.display(),
                            target.display()
                        ),
                    );
                }
                target
            }
            ExprKind::Path {
                ns,
                base,
                base_span,
                member,
                member_span,
            } => {
                let target_mod = match ns {
                    Some((ns_sym, ns_span)) => match self.resolve_ns_alias(*ns_sym) {
                        Some(m) => Some(m),
                        None => {
                            self.diags.error(
                                "E0081",
                                *ns_span,
                                format!(
                                    "unknown import namespace '{}'",
                                    self.interner.resolve(*ns_sym)
                                ),
                            );
                            return Ty::Error;
                        }
                    },
                    None => None,
                };
                let Some(enum_idx) = self.lookup_enum(target_mod, *base) else {
                    self.diags.error(
                        "E0074",
                        *base_span,
                        format!("unknown enum '{}'", self.interner.resolve(*base)),
                    );
                    return Ty::Error;
                };
                let en = &self.enums[enum_idx];
                let Some(&val) = en.variants.get(member) else {
                    self.diags.error(
                        "E0075",
                        *member_span,
                        format!(
                            "enum '{}' has no variant '{}'",
                            self.interner.resolve(en.name),
                            self.interner.resolve(*member)
                        ),
                    );
                    return Ty::Error;
                };
                self.expr_res[id.0 as usize] = ExprResolution::EnumVariant {
                    enum_idx,
                    value: val,
                };
                Ty::Enum(enum_idx)
            }
            ExprKind::StructLit {
                ns,
                name,
                name_span,
                fields,
            } => {
                let target_mod = match ns {
                    Some((ns_sym, ns_span)) => match self.resolve_ns_alias(*ns_sym) {
                        Some(m) => Some(m),
                        None => {
                            self.diags.error(
                                "E0081",
                                *ns_span,
                                format!(
                                    "unknown import namespace '{}'",
                                    self.interner.resolve(*ns_sym)
                                ),
                            );
                            return Ty::Error;
                        }
                    },
                    None => None,
                };
                let Some(struct_idx) = self.lookup_struct(target_mod, *name) else {
                    self.diags.error(
                        "E0076",
                        *name_span,
                        format!("unknown struct '{}'", self.interner.resolve(*name)),
                    );
                    return Ty::Error;
                };
                let st_fields = self.structs[struct_idx].fields.clone();
                let st_index = self.structs[struct_idx].field_index.clone();
                let mut seen = vec![false; st_fields.len()];
                let mut any_vol = false;
                for &(f_sym, f_span, f_expr) in fields {
                    let Some(&fi) = st_index.get(&f_sym) else {
                        self.diags.error(
                            "E0063",
                            f_span,
                            format!(
                                "struct '{}' has no field '{}'",
                                self.interner.resolve(*name),
                                self.interner.resolve(f_sym)
                            ),
                        );
                        self.check_expr(f_expr, None);
                        continue;
                    };
                    if seen[fi] {
                        self.diags.error(
                            "E0077",
                            f_span,
                            format!(
                                "duplicate field '{}' in struct literal",
                                self.interner.resolve(f_sym)
                            ),
                        );
                    }
                    seen[fi] = true;
                    let exp_ty = &st_fields[fi].1;
                    let actual = self.check_expr(f_expr, Some(exp_ty));
                    self.expect_assignable(exp_ty, &actual, self.ast.expr(f_expr).span);
                    any_vol |= self.expr_volatile[f_expr.0 as usize];
                }
                for (i, was_seen) in seen.iter().enumerate() {
                    if !was_seen {
                        self.diags.error(
                            "E0078",
                            span,
                            format!(
                                "missing field '{}' in struct '{}' literal",
                                self.interner.resolve(st_fields[i].0),
                                self.interner.resolve(*name)
                            ),
                        );
                    }
                }
                self.expr_volatile[id.0 as usize] = any_vol;
                Ty::Struct(struct_idx)
            }
            ExprKind::ArrayLit(elems) => {
                let exp_elem = match expected {
                    Some(Ty::Array { elem, .. }) => Some(elem.as_ref().clone()),
                    _ => None,
                };
                let mut inferred = exp_elem;
                let mut any_vol = false;
                for &e in elems {
                    let t = self.check_expr(e, inferred.as_ref());
                    if inferred.is_none() && t != Ty::IntLit && t != Ty::Error {
                        inferred = Some(t.clone());
                    } else if let Some(ref exp) = inferred {
                        self.expect_assignable(exp, &t, self.ast.expr(e).span);
                    }
                    any_vol |= self.expr_volatile[e.0 as usize];
                }
                let final_elem = inferred.unwrap_or(Ty::U64);
                // Resolve any untyped integer literals in the array to final_elem.
                for &e in elems {
                    if self.expr_types[e.0 as usize] == Ty::IntLit {
                        self.expr_types[e.0 as usize] = final_elem.clone();
                    }
                }
                self.expr_volatile[id.0 as usize] = any_vol;
                Ty::Array {
                    elem: Box::new(final_elem),
                    len: elems.len() as u64,
                }
            }
            ExprKind::ArrayRepeat { value, len } => {
                if *len == 0 {
                    self.diags
                        .error("E0032", span, "array length must be at least 1");
                }
                let exp_elem = match expected {
                    Some(Ty::Array { elem, .. }) => Some(elem.as_ref().clone()),
                    _ => None,
                };
                let t = self.check_expr(*value, exp_elem.as_ref());
                let final_elem = if let Some(exp) = exp_elem {
                    self.expect_assignable(&exp, &t, self.ast.expr(*value).span);
                    if self.expr_types[value.0 as usize] == Ty::IntLit {
                        self.expr_types[value.0 as usize] = exp.clone();
                    }
                    exp
                } else if t == Ty::IntLit {
                    self.expr_types[value.0 as usize] = Ty::U64;
                    Ty::U64
                } else {
                    t
                };
                self.expr_volatile[id.0 as usize] = self.expr_volatile[value.0 as usize];
                Ty::Array {
                    elem: Box::new(final_elem),
                    len: *len,
                }
            }
        };

        self.expr_types[id.0 as usize] = ty.clone();
        ty
    }

    fn unify_numeric(&mut self, lt: &Ty, rt: &Ty, lhs: ExprId, rhs: ExprId) -> Ty {
        if *lt == Ty::Error || *rt == Ty::Error {
            return Ty::Error;
        }
        if *lt == *rt {
            return lt.clone();
        }
        if *lt == Ty::IntLit && rt.is_int() {
            self.expr_types[lhs.0 as usize] = rt.clone();
            return rt.clone();
        }
        if *rt == Ty::IntLit && lt.is_int() {
            self.expr_types[rhs.0 as usize] = lt.clone();
            return lt.clone();
        }
        Ty::Error
    }

    fn expect_assignable(&mut self, expected: &Ty, actual: &Ty, span: Span) {
        if *expected == Ty::Error || *actual == Ty::Error || *actual == Ty::Never {
            return;
        }
        if expected == actual {
            return;
        }
        if *actual == Ty::IntLit && expected.is_int() {
            return;
        }
        self.diags.error(
            "E0073",
            span,
            format!(
                "type mismatch: expected '{}', found '{}'",
                expected.display(),
                actual.display()
            ),
        );
    }

    fn int_fits(&self, val: u128, ty: &Ty) -> bool {
        match ty {
            Ty::U8 => val <= u8::MAX as u128,
            Ty::U16 => val <= u16::MAX as u128,
            Ty::U32 => val <= u32::MAX as u128,
            Ty::U64 | Ty::Usize => val <= u64::MAX as u128,
            Ty::I8 => val <= i8::MAX as u128,
            Ty::I16 => val <= i16::MAX as u128,
            Ty::I32 => val <= i32::MAX as u128,
            Ty::I64 | Ty::Isize => val <= i64::MAX as u128,
            _ => true,
        }
    }

    fn check_call_target(
        &mut self,
        id: ExprId,
        fn_id: usize,
        callee_span: Span,
        args: &[ExprId],
        span: Span,
    ) -> Ty {
        let sig = self.fn_sigs[fn_id].clone();
        self.call_targets.insert(id, fn_id);
        if let Some(cur) = self.current_fn {
            self.call_graph
                .entry(cur)
                .or_default()
                .push((fn_id, callee_span));
        }
        if args.len() != sig.params.len() {
            self.diags.error(
                "E0066",
                span,
                format!(
                    "function '{}' expects {} argument(s), found {}",
                    self.interner.resolve(sig.name),
                    sig.params.len(),
                    args.len()
                ),
            );
        }
        let mut any_vol = false;
        for (i, &arg) in args.iter().enumerate() {
            let exp = sig.params.get(i).map(|(_, t)| t);
            let arg_ty = self.check_expr(arg, exp);
            if let Some(exp_ty) = exp {
                self.expect_assignable(exp_ty, &arg_ty, self.ast.expr(arg).span);
            }
            any_vol |= self.expr_volatile[arg.0 as usize];
        }
        self.expr_volatile[id.0 as usize] = any_vol;
        sig.ret_ty
    }

    fn check_wait_volatility(&mut self) {
        // Propagate fn_reads_volatile across the call graph until fixed point.
        loop {
            let mut changed = false;
            let keys: Vec<usize> = self.call_graph.keys().copied().collect();
            for caller in keys {
                if *self.fn_reads_volatile.get(&caller).unwrap_or(&false) {
                    continue;
                }
                if let Some(callees) = self.call_graph.get(&caller)
                    && callees
                        .iter()
                        .any(|(c, _)| *self.fn_reads_volatile.get(c).unwrap_or(&false))
                {
                    self.fn_reads_volatile.insert(caller, true);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        let checks = std::mem::take(&mut self.wait_checks);
        for (cond_id, wait_span) in checks {
            if !self.expr_reads_volatile(cond_id) {
                self.diags.push(
                    Diagnostic::error(
                        "E0201",
                        wait_span,
                        "'wait' condition does not read any MMIO or volatile state",
                    )
                    .with_note(
                        "spinning on non-volatile state will either exit immediately or loop forever",
                    ),
                );
            }
        }
    }

    fn expr_reads_volatile(&self, id: ExprId) -> bool {
        if self.expr_volatile[id.0 as usize] {
            return true;
        }
        match &self.ast.expr(id).kind {
            ExprKind::Call { args, .. } | ExprKind::NsCall { args, .. } => {
                let target_vol = self
                    .call_targets
                    .get(&id)
                    .and_then(|fid| self.fn_reads_volatile.get(fid))
                    .copied()
                    .unwrap_or(false);
                target_vol || args.iter().any(|&a| self.expr_reads_volatile(a))
            }
            ExprKind::Unary { expr, .. } | ExprKind::Cast { expr, .. } => {
                self.expr_reads_volatile(*expr)
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                self.expr_reads_volatile(*lhs) || self.expr_reads_volatile(*rhs)
            }
            ExprKind::Index { base, index } => {
                self.expr_reads_volatile(*base) || self.expr_reads_volatile(*index)
            }
            ExprKind::Field { base, .. } => self.expr_reads_volatile(*base),
            _ => false,
        }
    }

    fn check_effects_and_call_graph(&mut self) {
        // 1. Effect compatibility across call edges
        let edges: Vec<(usize, usize, Span)> = self
            .call_graph
            .iter()
            .flat_map(|(&caller, callees)| {
                callees
                    .iter()
                    .map(move |&(callee, span)| (caller, callee, span))
            })
            .collect();

        for (caller, callee, call_span) in edges {
            let (Some(c_sig), Some(t_sig)) = (self.fn_sigs.get(caller), self.fn_sigs.get(callee))
            else {
                continue;
            };
            if c_sig.meta.effects.irq_safe && !t_sig.meta.effects.irq_safe {
                self.diags.error(
                    "E0303",
                    call_span,
                    format!(
                        "'@irq_safe' function '{}' cannot call non-'@irq_safe' function '{}'",
                        self.interner.resolve(c_sig.name),
                        self.interner.resolve(t_sig.name)
                    ),
                );
            } else if c_sig.meta.effects.no_fp && !t_sig.meta.effects.no_fp {
                self.diags.error(
                    "E0303",
                    call_span,
                    format!(
                        "'@no_fp' function '{}' cannot call non-'@no_fp' function '{}'",
                        self.interner.resolve(c_sig.name),
                        self.interner.resolve(t_sig.name)
                    ),
                );
            }
        }

        // 2. Call-graph cycle detection (static stack-depth bound check)
        let mut visited: HashSet<usize> = HashSet::new();
        let mut on_stack: Vec<usize> = Vec::new();
        let mut reported_cycles: HashSet<usize> = HashSet::new();
        for f in 0..self.fn_sigs.len() {
            if !visited.contains(&f) {
                self.dfs_cycles(f, &mut visited, &mut on_stack, &mut reported_cycles);
            }
        }
    }

    fn dfs_cycles(
        &mut self,
        node: usize,
        visited: &mut HashSet<usize>,
        on_stack: &mut Vec<usize>,
        reported: &mut HashSet<usize>,
    ) {
        visited.insert(node);
        on_stack.push(node);

        let callees: Vec<(usize, Span)> = self.call_graph.get(&node).cloned().unwrap_or_default();

        for (callee, call_span) in callees {
            if let Some(pos) = on_stack.iter().position(|&x| x == callee) {
                let cycle = &on_stack[pos..];
                let allowed = cycle.iter().any(|&fid| {
                    self.fn_sigs
                        .get(fid)
                        .map(|s| s.meta.allow_recursion)
                        .unwrap_or(false)
                });
                if !allowed && reported.insert(callee) {
                    let mut chain: Vec<&str> = cycle
                        .iter()
                        .map(|&fid| self.interner.resolve(self.fn_sigs[fid].name))
                        .collect();
                    chain.push(self.interner.resolve(self.fn_sigs[callee].name));
                    self.diags.push(
                        Diagnostic::error(
                            "E0401",
                            call_span,
                            format!(
                                "recursion detected in call graph ({})",
                                chain.join(" -> ")
                            ),
                        )
                        .with_note(
                            "unbounded recursion breaks static stack-depth guarantees; annotate '@allow(recursion)' (or '@allow(recursion; max_depth = N)') to opt out",
                        ),
                    );
                }
            } else if !visited.contains(&callee) {
                self.dfs_cycles(callee, visited, on_stack, reported);
            }
        }

        on_stack.pop();
    }
}

fn block_has_break(ast: &Ast, stmts: &[StmtId]) -> bool {
    for &s in stmts {
        match &ast.stmt(s).kind {
            StmtKind::Break => return true,
            StmtKind::If {
                then_body,
                else_body,
                ..
            } if block_has_break(ast, then_body)
                || else_body
                    .as_ref()
                    .map(|eb| block_has_break(ast, eb))
                    .unwrap_or(false) =>
            {
                return true;
            }
            StmtKind::Wait {
                timeout: Some((_, on_timeout)),
                ..
            } if block_has_break(ast, on_timeout) => return true,
            _ => {}
        }
    }
    false
}
