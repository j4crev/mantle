use std::collections::{BTreeSet, HashMap, HashSet};

use crate::ast::*;
use crate::diag::{Diagnostic, Diagnostics, Span};
use crate::intern::{Interner, SymbolId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AtomicKind {
    Bool,
    U8,
    U16,
    U32,
    U64,
    Usize,
}

impl AtomicKind {
    pub fn inner_ty(self) -> Ty {
        match self {
            AtomicKind::Bool => Ty::Bool,
            AtomicKind::U8 => Ty::U8,
            AtomicKind::U16 => Ty::U16,
            AtomicKind::U32 => Ty::U32,
            AtomicKind::U64 => Ty::U64,
            AtomicKind::Usize => Ty::Usize,
        }
    }

    pub fn is_int(self) -> bool {
        !matches!(self, AtomicKind::Bool)
    }

    pub fn display(self) -> &'static str {
        match self {
            AtomicKind::Bool => "AtomicBool",
            AtomicKind::U8 => "AtomicU8",
            AtomicKind::U16 => "AtomicU16",
            AtomicKind::U32 => "AtomicU32",
            AtomicKind::U64 => "AtomicU64",
            AtomicKind::Usize => "AtomicUsize",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtomicMethod {
    Load,
    Store,
    Swap,
    Cas,
    Add,
    Sub,
    Or,
    And,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtomicOrder {
    Relaxed,
    Acquire,
    Release,
    AcqRel,
    SeqCst,
}

impl AtomicOrder {
    pub fn llvm_str(self) -> &'static str {
        match self {
            AtomicOrder::Relaxed => "monotonic",
            AtomicOrder::Acquire => "acquire",
            AtomicOrder::Release => "release",
            AtomicOrder::AcqRel => "acq_rel",
            AtomicOrder::SeqCst => "seq_cst",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct CustomFnPtrEffects {
    pub forbids: BTreeSet<String>,
    pub requires: BTreeSet<String>,
}

impl CustomFnPtrEffects {
    pub fn into_opt(forbids: BTreeSet<String>, requires: BTreeSet<String>) -> Option<Box<Self>> {
        if forbids.is_empty() && requires.is_empty() {
            None
        } else {
            Some(Box::new(Self { forbids, requires }))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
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
    F32,
    F64,
    Bool,
    Atomic(AtomicKind),
    Unit,
    Never,
    Slice {
        mutable: bool,
        volatile: bool,
        elem: Box<Ty>,
    },
    Array {
        elem: Box<Ty>,
        len: u64,
    },
    Ptr {
        mutable: bool,
        volatile: bool,
        elem: Box<Ty>,
    },
    FnPtr {
        params: Vec<Ty>,
        ret: Box<Ty>,
        no_fp: bool,
        irq_safe: bool,
        no_alloc: bool,
        custom: Option<Box<CustomFnPtrEffects>>,
        is_extern_c: bool,
        max_stack: Option<u64>,
    },
    MaybeUninit(Box<Ty>),
    Struct(usize),
    Enum(usize),
    /// Untyped integer literal prior to contextual coercion.
    IntLit,
    /// Untyped floating-point literal prior to contextual coercion.
    FloatLit,
    /// Sentinel type for a singleton MMIO block name (e.g. `Power`).
    MmioBlock(usize),
    /// First-class handle type for a reusable MMIO layout (e.g. `u: Uart`).
    MmioHandle(usize),
    /// Sentinel type for an MMIO register reference (`Uart0.lsr` or `u.lsr`), used to
    /// allow `.bitfield` chaining before decaying to the register's integer value.
    MmioRegRef {
        block: usize,
        reg: usize,
    },
    /// Sentinel type for an MMIO register array (`Plic.priority`), awaiting `[index]`.
    MmioArrayRef {
        block: usize,
        reg: usize,
    },
    /// Sentinel type for an indexed MMIO register array element (`Plic.priority[i]`),
    /// allowing `.bitfield` chaining or decaying to a volatile register read.
    MmioElemRef {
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

    pub fn is_float(&self) -> bool {
        matches!(self, Ty::F32 | Ty::F64 | Ty::FloatLit)
    }

    pub fn int_bits_for(&self, ptr_bits: u8) -> Option<u32> {
        Some(match self {
            Ty::U8 | Ty::I8 => 8,
            Ty::U16 | Ty::I16 => 16,
            Ty::U32 | Ty::I32 => 32,
            Ty::U64 | Ty::I64 => 64,
            Ty::Usize | Ty::Isize => ptr_bits as u32,
            _ => return None,
        })
    }

    pub fn int_bits(&self) -> Option<u32> {
        self.int_bits_for(64)
    }

    pub fn is_scalar_asm_ty(&self) -> bool {
        self.is_int()
            || matches!(
                self,
                Ty::Bool | Ty::Enum(_) | Ty::Ptr { .. } | Ty::FnPtr { .. }
            )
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
            Ty::F32 => "f32".into(),
            Ty::F64 => "f64".into(),
            Ty::Bool => "bool".into(),
            Ty::Atomic(ak) => ak.display().into(),
            Ty::Unit => "()".into(),
            Ty::Never => "!".into(),
            Ty::Slice {
                mutable,
                volatile,
                elem,
            } => match (*mutable, *volatile) {
                (true, false) => format!("[]{}", elem.display()),
                (false, false) => format!("[]const {}", elem.display()),
                (true, true) => format!("[]volatile {}", elem.display()),
                (false, true) => format!("[]const volatile {}", elem.display()),
            },
            Ty::Array { elem, len } => format!("[{}; {len}]", elem.display()),
            Ty::Ptr {
                mutable,
                volatile,
                elem,
            } => match (*mutable, *volatile) {
                (true, false) => format!("*{}", elem.display()),
                (false, false) => format!("*const {}", elem.display()),
                (true, true) => format!("*volatile {}", elem.display()),
                (false, true) => format!("*const volatile {}", elem.display()),
            },
            Ty::FnPtr {
                params,
                ret,
                no_fp,
                irq_safe,
                no_alloc,
                custom,
                is_extern_c,
                max_stack,
            } => {
                let mut prefix = String::new();
                if *irq_safe {
                    prefix.push_str("@irq_safe ");
                } else {
                    if *no_fp {
                        prefix.push_str("@no_fp ");
                    }
                    if *no_alloc {
                        prefix.push_str("@no_alloc ");
                    }
                }
                if let Some(c) = custom {
                    if !c.forbids.is_empty() {
                        let tags: Vec<&str> = c.forbids.iter().map(String::as_str).collect();
                        prefix.push_str(&format!("@forbid({}) ", tags.join(", ")));
                    }
                    if !c.requires.is_empty() {
                        let tags: Vec<&str> = c.requires.iter().map(String::as_str).collect();
                        prefix.push_str(&format!("@requires({}) ", tags.join(", ")));
                    }
                }
                if let Some(cap) = max_stack {
                    prefix.push_str(&format!("@stack({cap}) "));
                }
                if *is_extern_c {
                    prefix.push_str("extern \"C\" ");
                }
                let ps: Vec<String> = params.iter().map(|p| p.display()).collect();
                if **ret == Ty::Unit {
                    format!("{prefix}fn({})", ps.join(", "))
                } else {
                    format!("{prefix}fn({}) -> {}", ps.join(", "), ret.display())
                }
            }
            Ty::MaybeUninit(inner) => format!("MaybeUninit<{}>", inner.display()),
            Ty::Struct(id) => format!("struct#{id}"),
            Ty::Enum(id) => format!("enum#{id}"),
            Ty::IntLit => "{integer}".into(),
            Ty::FloatLit => "{float}".into(),
            Ty::MmioBlock(_) => "{mmio}".into(),
            Ty::MmioHandle(id) => format!("mmio#{id}"),
            Ty::MmioRegRef { .. } | Ty::MmioElemRef { .. } => "{mmio_reg}".into(),
            Ty::MmioArrayRef { .. } => "{mmio_array}".into(),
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

#[derive(Debug, Clone, Default)]
pub struct FnEffects {
    pub is_entry: bool,
    pub is_naked: bool,
    pub is_task: bool,
    pub task_stack_budget: Option<u64>,
    pub is_extern: bool,
    pub is_test: bool,
    pub test_should_trap: bool,
    pub is_irq: bool,
    pub irq_priority: u32,
    pub irq_vector: Option<u32>,
    pub is_no_mangle: bool,
    pub allow_recursion: bool,
    pub allow_irq_race: bool,
    pub recursion_max_depth: Option<u64>,
    pub section: Option<String>,
    pub effects: Effects,
    pub is_alloc: bool,
    pub explicit_no_alloc: bool,
    pub is_mono_generic: bool,
    pub explicit_no_fp: bool,
    pub explicit_irq_safe: bool,
    pub custom_effects: BTreeSet<String>,
    pub custom_forbids: BTreeSet<String>,
    pub custom_requires: BTreeSet<String>,
    pub explicit_custom_requires: BTreeSet<String>,
    pub custom_provides: BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedMmioReg {
    pub name: SymbolId,
    pub access: MmioAccess,
    pub width: RegWidth,
    pub offset: u64,
    pub array: Option<MmioArraySpec>,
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
    pub module: ModuleId,
    pub exported: bool,
    pub name: SymbolId,
    pub base_addr: Option<u64>,
    pub max_align: u64,
    pub max_end_offset: u64,
    pub regs: Vec<ResolvedMmioReg>,
    pub reg_by_name: HashMap<SymbolId, usize>,
}

#[derive(Debug, Clone)]
pub enum MmioBase {
    Fixed(u64),
    Dynamic(ExprId),
}

#[derive(Debug, Clone)]
pub struct MmioLocation {
    pub base: MmioBase,
    pub offset: u64,
    pub index: Option<(ExprId, u64, u64)>, // (index_expr, len, stride)
}

#[derive(Debug, Clone)]
pub struct FnSig {
    pub id: usize,
    pub module: ModuleId,
    pub exported: bool,
    pub name: SymbolId,
    pub link_name: String,
    pub params: Vec<(SymbolId, Ty)>,
    pub ret_ty: Ty,
    pub meta: FnEffects,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitIntrinsicOp {
    Clz,
    Ctz,
    Popcnt,
    Bswap,
    Bitrev,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotIntrinsicOp {
    Rotl,
    Rotr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarrierIntrinsicOp {
    Fence,
    Dmb,
    Dsb,
    Isb,
    CpuRelax,
    CpuWait,
    TlbInvalidate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheIntrinsicOp {
    DcacheClean,
    DcacheInvalidate,
    DcacheCleanInvalidate,
    IcacheInvalidate,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MonoArg {
    Ty(Ty),
    Const(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImplTarget {
    Struct(usize),
    Enum(usize),
}

#[derive(Debug, Clone)]
struct PendingMonoFn {
    template_item_idx: usize,
    method_idx: Option<usize>,
    fn_id: usize,
    module: ModuleId,
    type_params: Vec<(SymbolId, Ty)>,
    const_params: Vec<(SymbolId, u64)>,
    impl_target: Option<ImplTarget>,
}

#[derive(Debug, Clone)]
pub struct ResolvedStruct {
    pub module: ModuleId,
    pub exported: bool,
    pub name: SymbolId,
    pub mono_name: Option<String>,
    pub packed: bool,
    pub transparent: bool,
    pub linear: bool,
    pub endian: Option<Endianness>,
    pub align: Option<u64>,
    pub tail_pad: u64,
    pub bitfield_width: Option<RegWidth>,
    pub bitfields: HashMap<SymbolId, ResolvedBitfield>,
    pub bitfield_exported: HashMap<SymbolId, bool>,
    pub fields: Vec<(SymbolId, Ty)>,
    pub field_exported: Vec<bool>,
    pub field_index: HashMap<SymbolId, usize>,
}

#[derive(Debug, Clone)]
pub struct ResolvedEnum {
    pub module: ModuleId,
    pub exported: bool,
    pub name: SymbolId,
    pub mono_name: Option<String>,
    pub linear: bool,
    pub backing_ty: Ty,
    pub is_tagged: bool,
    pub payload_size: u64,
    pub payload_align: u64,
    pub variants: HashMap<SymbolId, i128>,
    pub variant_payloads: HashMap<SymbolId, Ty>,
}

#[derive(Debug, Clone)]
pub struct ResolvedDestructureField {
    pub field_idx: usize,
    pub field_sym: SymbolId,
    pub field_ty: Ty,
    pub field_span: Span,
    pub binding: Option<(SymbolId, Span)>,
}

#[derive(Debug, Clone)]
pub struct ResolvedDestructure {
    pub struct_idx: usize,
    pub is_bitfield_raw: bool,
    pub fields: Vec<ResolvedDestructureField>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodReceiver {
    None,
    Value,
    RefConst,
    RefMut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaybeUninitMethod {
    Write,
    AssumeInit,
    AsPtr,
    AsMutPtr,
}

#[derive(Debug, Clone)]
pub enum ConstValue {
    Zero,
    Int(u128, Ty),
    Float(f64, Ty),
    Bool(bool),
    Str(Vec<u8>),
    FnPtr(usize),
    Struct {
        struct_idx: usize,
        fields: Vec<ConstValue>,
    },
    Array {
        elem_ty: Ty,
        elems: Vec<ConstValue>,
    },
    ArrayRepeat {
        elem_ty: Ty,
        value: Box<ConstValue>,
        len: u64,
    },
}

impl ConstValue {
    pub fn is_zero(&self) -> bool {
        match self {
            ConstValue::Zero => true,
            ConstValue::Int(v, _) => *v == 0,
            ConstValue::Float(v, _) => *v == 0.0 && v.is_sign_positive(),
            ConstValue::Bool(b) => !*b,
            ConstValue::Str(_) | ConstValue::FnPtr(_) => false,
            ConstValue::Struct { fields, .. } => fields.iter().all(ConstValue::is_zero),
            ConstValue::Array { elems, .. } => elems.iter().all(ConstValue::is_zero),
            ConstValue::ArrayRepeat { value, .. } => value.is_zero(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedStatic {
    pub id: usize,
    pub module: ModuleId,
    pub exported: bool,
    pub name: SymbolId,
    pub link_name: String,
    pub is_extern: bool,
    pub mutable: bool,
    pub per_core: bool,
    pub allow_irq_race: bool,
    pub ty: Ty,
    pub init: Option<ConstValue>,
    pub section: Option<String>,
    pub align: Option<u64>,
    pub is_no_mangle: bool,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum PlaceBase {
    Local(SymbolId),
    DerefLocal(SymbolId, Ty),
    Static(usize),
    Deref(ExprId, Ty),
    PtrElem {
        ptr: ExprId,
        index: ExprId,
        elem_ty: Ty,
    },
    SliceElem {
        slice: ExprId,
        index: ExprId,
        elem_ty: Ty,
    },
}

#[derive(Debug, Clone)]
pub enum PlaceProj {
    Field {
        struct_idx: usize,
        field_idx: usize,
        field_ty: Ty,
    },
    Index {
        index: ExprId,
        elem_ty: Ty,
        len: u64,
    },
    SliceIndex {
        index: ExprId,
        elem_ty: Ty,
    },
    PtrIndex {
        index: ExprId,
        elem_ty: Ty,
    },
}

#[derive(Debug, Clone)]
pub struct ResolvedPlace {
    pub base: PlaceBase,
    pub projs: Vec<PlaceProj>,
    pub ty: Ty,
    pub mutable: bool,
    pub volatile: bool,
    pub is_local_root: bool,
}

#[derive(Debug, Clone)]
pub enum ResolvedPattern {
    Wildcard,
    Value(u128),
    Range { lo: i128, hi: i128, signed: bool },
}

#[derive(Debug, Clone)]
pub struct ResolvedMatchArm {
    pub patterns: Vec<ResolvedPattern>,
    pub binding: Option<(SymbolId, Ty)>,
}

#[derive(Debug, Clone)]
pub struct ResolvedMatch {
    pub scrutinee_ty: Ty,
    pub arms: Vec<ResolvedMatchArm>,
}

#[derive(Debug, Clone)]
pub enum ResolvedAsmOperand {
    OutReg {
        place: ResolvedPlace,
        early_clobber: bool,
        reg: Option<String>,
    },
    InOutReg {
        place: ResolvedPlace,
        reg: Option<String>,
    },
    InReg {
        expr: ExprId,
        reg: Option<String>,
    },
    InImm {
        value: u128,
        ty: Ty,
    },
}

#[derive(Debug, Clone)]
pub struct ResolvedAsm {
    pub llvm_template: String,
    pub raw_template: String,
    pub operands: Vec<ResolvedAsmOperand>,
    pub clobbers: Vec<String>,
    pub noreturn: bool,
    pub nomem: bool,
    pub pure_asm: bool,
}

#[derive(Debug, Clone)]
pub enum IndirectCallTarget {
    Expr(ExprId),
    Local(SymbolId),
    Static(usize),
    StructField {
        receiver_place: Option<ResolvedPlace>,
        receiver_expr: Option<ExprId>,
        struct_idx: usize,
        field_idx: usize,
        is_ptr: bool,
    },
}

#[derive(Debug, Clone)]
pub enum ExprResolution {
    None,
    FnValue(usize),
    IndirectCall {
        target: IndirectCallTarget,
        params: Vec<Ty>,
        ret_ty: Ty,
    },
    MmioRead {
        loc: MmioLocation,
        width: RegWidth,
    },
    MmioBitfieldRead {
        loc: MmioLocation,
        width: RegWidth,
        lo: u8,
        hi: u8,
        is_single_bit: bool,
    },
    MmioAtDynamic {
        required_align: u64,
    },
    ConstInt(u128),
    Static(usize),
    EnumVariant {
        enum_idx: usize,
        value: u128,
    },
    TaggedEnumInit {
        enum_idx: usize,
        tag: u128,
        payload_ty: Ty,
    },
    ImplMethodCall {
        fn_id: usize,
        receiver_place: Option<ResolvedPlace>,
        take_addr: bool,
    },
    MaybeUninitUninit(Ty),
    MaybeUninitZeroed(Ty),
    MaybeUninitMethod {
        method: MaybeUninitMethod,
        inner_ty: Ty,
        receiver_place: Option<ResolvedPlace>,
        is_ptr: bool,
    },
    TryOp {
        src_enum_idx: usize,
        ok_tag: u128,
        ok_ty: Ty,
        err_payload_ty: Option<Ty>,
        ret_enum_idx: usize,
        ret_err_tag: u128,
    },
    StructField {
        struct_idx: usize,
        field_idx: usize,
    },
    DerefStructField {
        struct_idx: usize,
        field_idx: usize,
    },
    StructBitfieldRead {
        struct_idx: usize,
        width: RegWidth,
        lo: u8,
        hi: u8,
        is_single_bit: bool,
        deref: bool,
    },
    BitfieldLit {
        struct_idx: usize,
        width: RegWidth,
        is_raw: bool,
    },
    BitIntrinsic(BitIntrinsicOp),
    RotIntrinsic(RotIntrinsicOp),
    Barrier(BarrierIntrinsicOp),
    CacheOp(CacheIntrinsicOp),
    TlbInvalidateAddr,
    AddrOf(ResolvedPlace),
    Slice {
        base_place: Option<ResolvedPlace>,
        elem_ty: Ty,
        array_len: Option<u64>,
        is_ptr: bool,
        is_local_root: bool,
    },
    AtomicOp {
        place: ResolvedPlace,
        kind: AtomicKind,
        method: AtomicMethod,
        order: AtomicOrder,
        fail_order: AtomicOrder,
    },
    Assert,
    AssertEq,
    ExternSymbol(usize),
}

#[derive(Debug, Clone)]
pub enum AssignTarget {
    Place(ResolvedPlace),
    MmioReg {
        loc: MmioLocation,
        width: RegWidth,
    },
    MmioBitfield {
        loc: MmioLocation,
        width: RegWidth,
        access: MmioAccess,
        lo: u8,
        hi: u8,
        is_single_bit: bool,
    },
    StructBitfield {
        place: ResolvedPlace,
        width: RegWidth,
        lo: u8,
        hi: u8,
        is_single_bit: bool,
    },
}

#[derive(Debug, Clone)]
pub struct ResolvedExternSymbol {
    pub id: usize,
    pub module: ModuleId,
    pub exported: bool,
    pub name: SymbolId,
    pub link_name: String,
    pub name_span: Span,
    pub span: Span,
}

#[derive(Debug)]
pub struct CheckedProgram {
    pub ptr_bits: u8,
    pub orig_item_count: usize,
    pub mmio_blocks: Vec<ResolvedMmio>,
    pub structs: Vec<ResolvedStruct>,
    pub enums: Vec<ResolvedEnum>,
    pub statics: Vec<ResolvedStatic>,
    pub extern_symbols: Vec<ResolvedExternSymbol>,
    pub fn_sigs: Vec<FnSig>,
    pub item_fn_ids: HashMap<usize, usize>,
    pub item_impl_fn_ids: HashMap<(usize, usize), usize>,
    pub impl_methods: HashMap<(usize, SymbolId), usize>,
    pub enum_impl_methods: HashMap<(usize, SymbolId), usize>,
    pub call_targets: HashMap<ExprId, usize>,
    pub entry_fn: Option<usize>,
    pub expr_types: Vec<Ty>,
    pub expr_res: Vec<ExprResolution>,
    pub assign_targets: HashMap<StmtId, AssignTarget>,
    pub match_stmts: HashMap<StmtId, ResolvedMatch>,
    pub match_exprs: HashMap<ExprId, ResolvedMatch>,
    pub struct_destructures: HashMap<StmtId, ResolvedDestructure>,
    pub for_range_tys: HashMap<StmtId, Ty>,
    pub resolved_asms: HashMap<StmtId, ResolvedAsm>,
    pub static_reads: HashMap<usize, HashSet<usize>>,
    pub static_writes: HashMap<usize, HashSet<usize>>,
    pub call_graph: HashMap<usize, Vec<(usize, Span)>>,
    pub address_taken_fns: Vec<usize>,
    pub indirect_call_targets: HashMap<usize, Vec<usize>>,
    pub indirect_stack_caps: HashMap<usize, Vec<u64>>,
    pub fn_ptr_stack_caps: Vec<(usize, u64, Span)>,
    pub has_fpu: bool,
}

pub fn check(
    ast: &mut Ast,
    interner: &Interner,
    ptr_bits: u8,
    diags: &mut Diagnostics,
) -> CheckedProgram {
    check_with_target(ast, interner, ptr_bits, false, diags)
}

pub fn check_with_target(
    ast: &mut Ast,
    interner: &Interner,
    ptr_bits: u8,
    has_fpu: bool,
    diags: &mut Diagnostics,
) -> CheckedProgram {
    check_with_options(ast, interner, ptr_bits, has_fpu, None, diags)
}

pub fn check_with_options(
    ast: &mut Ast,
    interner: &Interner,
    ptr_bits: u8,
    has_fpu: bool,
    builtin_linker_symbols: Option<&[&str]>,
    diags: &mut Diagnostics,
) -> CheckedProgram {
    let owned_syms: Option<Vec<String>> =
        builtin_linker_symbols.map(|s| s.iter().map(|x| (*x).to_owned()).collect());
    check_with_full_options(
        ast,
        interner,
        ptr_bits,
        has_fpu,
        false,
        owned_syms.as_deref(),
        diags,
    )
}

pub fn check_with_full_options(
    ast: &mut Ast,
    interner: &Interner,
    ptr_bits: u8,
    has_fpu: bool,
    smp: bool,
    builtin_linker_symbols: Option<&[String]>,
    diags: &mut Diagnostics,
) -> CheckedProgram {
    let orig_item_count = ast.items.len();
    let mut owned = OwnedChecker::new(ptr_bits, has_fpu, smp, orig_item_count, ast.exprs.len());

    // Wave 0: collect items and check all non-generic functions and methods.
    {
        let mut checker = owned.bind(ast, interner, builtin_linker_symbols, diags);
        checker.collect_items();
        checker.check_functions();
        owned = checker.unbind();
    }

    // Waves 1..K: clone ASTs for newly instantiated generic functions/methods and check them
    // until no new monomorphizations are queued.
    let mut wave = 0usize;
    while !owned.pending_mono_fns.is_empty() {
        wave += 1;
        if wave > 64 {
            diags.error(
                "E0039",
                Span::default(),
                "generic monomorphization wave limit exceeded (possible infinite generic recursion)",
            );
            break;
        }
        let pending = std::mem::take(&mut owned.pending_mono_fns);
        let mut batch: Vec<(usize, PendingMonoFn)> = Vec::with_capacity(pending.len());
        for task in pending {
            let orig_decl = match &ast.items[task.template_item_idx] {
                Item::Fn(f) => f.clone(),
                Item::Impl(imp) => {
                    let mi = task.method_idx.unwrap_or(0);
                    imp.methods[mi].clone()
                }
                _ => continue,
            };
            let cloned = ast.clone_fn_decl(&orig_decl);
            let new_item_idx = ast.items.len();
            ast.push_item(task.module, Item::Fn(cloned));
            owned.item_fn_ids.insert(new_item_idx, task.fn_id);
            batch.push((new_item_idx, task));
        }
        let new_expr_len = ast.exprs.len();
        if owned.expr_types.len() < new_expr_len {
            owned.expr_types.resize(new_expr_len, Ty::Error);
            owned.expr_res.resize(new_expr_len, ExprResolution::None);
            owned.expr_volatile.resize(new_expr_len, false);
        }
        let mut checker = owned.bind(ast, interner, builtin_linker_symbols, diags);
        for (item_idx, task) in batch {
            checker.check_mono_fn(item_idx, task);
        }
        owned = checker.unbind();
    }

    // Final whole-program static safety passes across concrete + monomorphized call graph.
    let mut checker = owned.bind(ast, interner, builtin_linker_symbols, diags);
    checker.infer_mono_custom_requires();
    checker.link_indirect_call_edges();
    checker.infer_mono_effects();
    checker.check_wait_volatility();
    checker.check_effects_and_call_graph();
    checker.check_irq_shared_state();
    checker.check_linear_types();

    let mut address_taken_fns: Vec<usize> = checker.address_taken_fns.into_iter().collect();
    address_taken_fns.sort_unstable();
    CheckedProgram {
        ptr_bits: checker.ptr_bits,
        orig_item_count: checker.orig_item_count,
        mmio_blocks: checker.mmio_blocks,
        structs: checker.structs,
        enums: checker.enums,
        statics: checker.statics,
        extern_symbols: checker.extern_symbols,
        fn_sigs: checker.fn_sigs,
        item_fn_ids: checker.item_fn_ids,
        item_impl_fn_ids: checker.item_impl_fn_ids,
        impl_methods: checker.impl_methods,
        enum_impl_methods: checker.enum_impl_methods,
        call_targets: checker.call_targets,
        entry_fn: checker.entry_fn,
        expr_types: checker.expr_types,
        expr_res: checker.expr_res,
        assign_targets: checker.assign_targets,
        match_stmts: checker.match_stmts,
        match_exprs: checker.match_exprs,
        struct_destructures: checker.struct_destructures,
        for_range_tys: checker.for_range_tys,
        resolved_asms: checker.resolved_asms,
        static_reads: checker.static_reads,
        static_writes: checker.static_writes,
        call_graph: checker.call_graph,
        address_taken_fns,
        indirect_call_targets: checker.indirect_call_targets,
        indirect_stack_caps: checker.indirect_stack_caps,
        fn_ptr_stack_caps: checker.fn_ptr_stack_caps,
        has_fpu: checker.has_fpu,
    }
}

#[derive(Clone)]
struct CustomDirectCall {
    caller: usize,
    callee: usize,
    scope_provides: BTreeSet<String>,
    scope_forbids: BTreeSet<String>,
    span: Span,
}

#[derive(Clone)]
struct CustomIndirectCall {
    caller: usize,
    fp_ty: Ty,
    scope_provides: BTreeSet<String>,
    scope_forbids: BTreeSet<String>,
    span: Span,
}

#[derive(Clone)]
struct FnValueCustomEffectCheck {
    fid: usize,
    exp_forbids: BTreeSet<String>,
    exp_requires: BTreeSet<String>,
    span: Span,
}

#[derive(Clone)]
struct VarInfo {
    ty: Ty,
    mutable: bool,
    decl_critical_depth: usize,
    decl_span: Span,
    used: bool,
    warn_unused: bool,
}

#[derive(Debug, Clone)]
struct StaticAccess {
    static_id: usize,
    is_write: bool,
    in_critical: bool,
    span: Span,
}

struct OwnedChecker {
    ptr_bits: u8,
    has_fpu: bool,
    smp: bool,
    orig_item_count: usize,
    mmio_blocks: Vec<ResolvedMmio>,
    mmio_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    structs: Vec<ResolvedStruct>,
    struct_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    enums: Vec<ResolvedEnum>,
    enum_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    statics: Vec<ResolvedStatic>,
    static_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    extern_symbols: Vec<ResolvedExternSymbol>,
    extern_symbol_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    fn_sigs: Vec<FnSig>,
    fn_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    item_fn_ids: HashMap<usize, usize>,
    item_impl_fn_ids: HashMap<(usize, usize), usize>,
    impl_methods: HashMap<(usize, SymbolId), usize>,
    enum_impl_methods: HashMap<(usize, SymbolId), usize>,
    method_receivers: HashMap<usize, MethodReceiver>,
    current_impl_target: Option<ImplTarget>,
    call_targets: HashMap<ExprId, usize>,
    consts_by_mod: HashMap<(ModuleId, SymbolId), (Ty, u128)>,
    const_decls_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    const_exported: HashMap<(ModuleId, SymbolId), bool>,
    const_visiting: HashSet<(ModuleId, SymbolId)>,
    type_alias_decls: HashMap<(ModuleId, SymbolId), (TypeId, Span)>,
    type_alias_exported: HashMap<(ModuleId, SymbolId), bool>,
    type_aliases: HashMap<(ModuleId, SymbolId), Ty>,
    type_alias_visiting: HashSet<(ModuleId, SymbolId)>,
    struct_layout_visiting: HashSet<usize>,
    // Generic templates & monomorphization state
    generic_structs: HashMap<(ModuleId, SymbolId), usize>,
    generic_enums: HashMap<(ModuleId, SymbolId), usize>,
    generic_type_aliases: HashMap<(ModuleId, SymbolId), usize>,
    generic_fns: HashMap<(ModuleId, SymbolId), usize>,
    generic_impls: HashMap<(ModuleId, SymbolId), Vec<usize>>,
    mono_structs: HashMap<(usize, Vec<MonoArg>), usize>,
    mono_enums: HashMap<(usize, Vec<MonoArg>), usize>,
    mono_fns: HashMap<(usize, Vec<MonoArg>), usize>,
    mono_methods: HashMap<(usize, usize, Vec<MonoArg>), usize>,
    mono_struct_origin: HashMap<usize, (usize, Vec<MonoArg>)>,
    mono_enum_origin: HashMap<usize, (usize, Vec<MonoArg>)>,
    active_type_params: HashMap<SymbolId, Ty>,
    active_const_params: HashMap<SymbolId, u64>,
    const_env: HashMap<SymbolId, ConstValue>,
    pending_mono_fns: Vec<PendingMonoFn>,
    mono_depth: usize,
    fn_uses_fp: HashSet<usize>,
    entry_fn: Option<usize>,
    expr_types: Vec<Ty>,
    expr_res: Vec<ExprResolution>,
    expr_volatile: Vec<bool>,
    assign_targets: HashMap<StmtId, AssignTarget>,
    match_stmts: HashMap<StmtId, ResolvedMatch>,
    match_exprs: HashMap<ExprId, ResolvedMatch>,
    struct_destructures: HashMap<StmtId, ResolvedDestructure>,
    for_range_tys: HashMap<StmtId, Ty>,
    resolved_asms: HashMap<StmtId, ResolvedAsm>,
    static_reads: HashMap<usize, HashSet<usize>>,
    static_writes: HashMap<usize, HashSet<usize>>,
    fn_static_accesses: HashMap<usize, Vec<StaticAccess>>,
    call_edges_crit: HashMap<usize, Vec<(usize, bool, Span)>>,
    critical_ptr_escapes: Vec<(usize, Span)>,
    call_graph: HashMap<usize, Vec<(usize, Span)>>,
    address_taken_fns: HashSet<usize>,
    indirect_call_sites: Vec<(usize, Ty, bool, Span)>,
    indirect_call_expr_types: HashMap<ExprId, Ty>,
    indirect_call_targets: HashMap<usize, Vec<usize>>,
    indirect_stack_caps: HashMap<usize, Vec<u64>>,
    fn_ptr_stack_caps: Vec<(usize, u64, Span)>,
    fn_value_no_alloc_checks: Vec<(usize, Span)>,
    custom_direct_calls: Vec<CustomDirectCall>,
    custom_indirect_calls: Vec<CustomIndirectCall>,
    fn_value_custom_effect_checks: Vec<FnValueCustomEffectCheck>,
    scope_provides_stack: Vec<BTreeSet<String>>,
    scope_forbids_stack: Vec<BTreeSet<String>>,
    fn_reads_volatile: HashMap<usize, bool>,
    wait_checks: Vec<(ExprId, Span)>,
    scopes: Vec<HashMap<SymbolId, VarInfo>>,
    current_mod: ModuleId,
    current_fn: Option<usize>,
    current_ret_ty: Ty,
    loop_depth: usize,
    critical_depth: usize,
    defer_depth: usize,
}

impl OwnedChecker {
    fn new(
        ptr_bits: u8,
        has_fpu: bool,
        smp: bool,
        orig_item_count: usize,
        expr_count: usize,
    ) -> Self {
        Self {
            ptr_bits,
            has_fpu,
            smp,
            orig_item_count,
            mmio_blocks: Vec::new(),
            mmio_by_mod: HashMap::new(),
            structs: Vec::new(),
            struct_by_mod: HashMap::new(),
            enums: Vec::new(),
            enum_by_mod: HashMap::new(),
            statics: Vec::new(),
            static_by_mod: HashMap::new(),
            extern_symbols: Vec::new(),
            extern_symbol_by_mod: HashMap::new(),
            fn_sigs: Vec::new(),
            fn_by_mod: HashMap::new(),
            item_fn_ids: HashMap::new(),
            item_impl_fn_ids: HashMap::new(),
            impl_methods: HashMap::new(),
            enum_impl_methods: HashMap::new(),
            method_receivers: HashMap::new(),
            current_impl_target: None,
            call_targets: HashMap::new(),
            consts_by_mod: HashMap::new(),
            const_decls_by_mod: HashMap::new(),
            const_exported: HashMap::new(),
            const_visiting: HashSet::new(),
            type_alias_decls: HashMap::new(),
            type_alias_exported: HashMap::new(),
            type_aliases: HashMap::new(),
            type_alias_visiting: HashSet::new(),
            struct_layout_visiting: HashSet::new(),
            generic_structs: HashMap::new(),
            generic_enums: HashMap::new(),
            generic_type_aliases: HashMap::new(),
            generic_fns: HashMap::new(),
            generic_impls: HashMap::new(),
            mono_structs: HashMap::new(),
            mono_enums: HashMap::new(),
            mono_fns: HashMap::new(),
            mono_methods: HashMap::new(),
            mono_struct_origin: HashMap::new(),
            mono_enum_origin: HashMap::new(),
            active_type_params: HashMap::new(),
            active_const_params: HashMap::new(),
            const_env: HashMap::new(),
            pending_mono_fns: Vec::new(),
            mono_depth: 0,
            fn_uses_fp: HashSet::new(),
            entry_fn: None,
            expr_types: vec![Ty::Error; expr_count],
            expr_res: vec![ExprResolution::None; expr_count],
            expr_volatile: vec![false; expr_count],
            assign_targets: HashMap::new(),
            match_stmts: HashMap::new(),
            match_exprs: HashMap::new(),
            struct_destructures: HashMap::new(),
            for_range_tys: HashMap::new(),
            resolved_asms: HashMap::new(),
            static_reads: HashMap::new(),
            static_writes: HashMap::new(),
            fn_static_accesses: HashMap::new(),
            call_edges_crit: HashMap::new(),
            critical_ptr_escapes: Vec::new(),
            call_graph: HashMap::new(),
            address_taken_fns: HashSet::new(),
            indirect_call_sites: Vec::new(),
            indirect_call_expr_types: HashMap::new(),
            indirect_call_targets: HashMap::new(),
            indirect_stack_caps: HashMap::new(),
            fn_ptr_stack_caps: Vec::new(),
            fn_value_no_alloc_checks: Vec::new(),
            custom_direct_calls: Vec::new(),
            custom_indirect_calls: Vec::new(),
            fn_value_custom_effect_checks: Vec::new(),
            scope_provides_stack: Vec::new(),
            scope_forbids_stack: Vec::new(),
            fn_reads_volatile: HashMap::new(),
            wait_checks: Vec::new(),
            scopes: Vec::new(),
            current_mod: ModuleId(0),
            current_fn: None,
            current_ret_ty: Ty::Unit,
            loop_depth: 0,
            critical_depth: 0,
            defer_depth: 0,
        }
    }

    fn bind<'a>(
        self,
        ast: &'a Ast,
        interner: &'a Interner,
        builtin_linker_symbols: Option<&'a [String]>,
        diags: &'a mut Diagnostics,
    ) -> Checker<'a> {
        Checker {
            ast,
            interner,
            ptr_bits: self.ptr_bits,
            has_fpu: self.has_fpu,
            smp: self.smp,
            orig_item_count: self.orig_item_count,
            builtin_linker_symbols,
            diags,
            mmio_blocks: self.mmio_blocks,
            mmio_by_mod: self.mmio_by_mod,
            structs: self.structs,
            struct_by_mod: self.struct_by_mod,
            enums: self.enums,
            enum_by_mod: self.enum_by_mod,
            statics: self.statics,
            static_by_mod: self.static_by_mod,
            extern_symbols: self.extern_symbols,
            extern_symbol_by_mod: self.extern_symbol_by_mod,
            fn_sigs: self.fn_sigs,
            fn_by_mod: self.fn_by_mod,
            item_fn_ids: self.item_fn_ids,
            item_impl_fn_ids: self.item_impl_fn_ids,
            impl_methods: self.impl_methods,
            enum_impl_methods: self.enum_impl_methods,
            method_receivers: self.method_receivers,
            current_impl_target: self.current_impl_target,
            call_targets: self.call_targets,
            consts_by_mod: self.consts_by_mod,
            const_decls_by_mod: self.const_decls_by_mod,
            const_exported: self.const_exported,
            const_visiting: self.const_visiting,
            type_alias_decls: self.type_alias_decls,
            type_alias_exported: self.type_alias_exported,
            type_aliases: self.type_aliases,
            type_alias_visiting: self.type_alias_visiting,
            struct_layout_visiting: self.struct_layout_visiting,
            generic_structs: self.generic_structs,
            generic_enums: self.generic_enums,
            generic_type_aliases: self.generic_type_aliases,
            generic_fns: self.generic_fns,
            generic_impls: self.generic_impls,
            mono_structs: self.mono_structs,
            mono_enums: self.mono_enums,
            mono_fns: self.mono_fns,
            mono_methods: self.mono_methods,
            mono_struct_origin: self.mono_struct_origin,
            mono_enum_origin: self.mono_enum_origin,
            active_type_params: self.active_type_params,
            active_const_params: self.active_const_params,
            const_env: self.const_env,
            pending_mono_fns: self.pending_mono_fns,
            mono_depth: self.mono_depth,
            fn_uses_fp: self.fn_uses_fp,
            entry_fn: self.entry_fn,
            expr_types: self.expr_types,
            expr_res: self.expr_res,
            expr_volatile: self.expr_volatile,
            assign_targets: self.assign_targets,
            match_stmts: self.match_stmts,
            match_exprs: self.match_exprs,
            struct_destructures: self.struct_destructures,
            for_range_tys: self.for_range_tys,
            resolved_asms: self.resolved_asms,
            static_reads: self.static_reads,
            static_writes: self.static_writes,
            fn_static_accesses: self.fn_static_accesses,
            call_edges_crit: self.call_edges_crit,
            critical_ptr_escapes: self.critical_ptr_escapes,
            call_graph: self.call_graph,
            address_taken_fns: self.address_taken_fns,
            indirect_call_sites: self.indirect_call_sites,
            indirect_call_expr_types: self.indirect_call_expr_types,
            indirect_call_targets: self.indirect_call_targets,
            indirect_stack_caps: self.indirect_stack_caps,
            fn_ptr_stack_caps: self.fn_ptr_stack_caps,
            fn_value_no_alloc_checks: self.fn_value_no_alloc_checks,
            custom_direct_calls: self.custom_direct_calls,
            custom_indirect_calls: self.custom_indirect_calls,
            fn_value_custom_effect_checks: self.fn_value_custom_effect_checks,
            scope_provides_stack: self.scope_provides_stack,
            scope_forbids_stack: self.scope_forbids_stack,
            fn_reads_volatile: self.fn_reads_volatile,
            wait_checks: self.wait_checks,
            scopes: self.scopes,
            current_mod: self.current_mod,
            current_fn: self.current_fn,
            current_ret_ty: self.current_ret_ty,
            loop_depth: self.loop_depth,
            critical_depth: self.critical_depth,
            defer_depth: self.defer_depth,
        }
    }
}

struct Checker<'a> {
    ast: &'a Ast,
    interner: &'a Interner,
    ptr_bits: u8,
    has_fpu: bool,
    smp: bool,
    orig_item_count: usize,
    builtin_linker_symbols: Option<&'a [String]>,
    diags: &'a mut Diagnostics,
    mmio_blocks: Vec<ResolvedMmio>,
    mmio_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    structs: Vec<ResolvedStruct>,
    struct_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    enums: Vec<ResolvedEnum>,
    enum_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    statics: Vec<ResolvedStatic>,
    static_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    extern_symbols: Vec<ResolvedExternSymbol>,
    extern_symbol_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    fn_sigs: Vec<FnSig>,
    fn_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    item_fn_ids: HashMap<usize, usize>,
    item_impl_fn_ids: HashMap<(usize, usize), usize>,
    impl_methods: HashMap<(usize, SymbolId), usize>,
    enum_impl_methods: HashMap<(usize, SymbolId), usize>,
    method_receivers: HashMap<usize, MethodReceiver>,
    current_impl_target: Option<ImplTarget>,
    call_targets: HashMap<ExprId, usize>,
    consts_by_mod: HashMap<(ModuleId, SymbolId), (Ty, u128)>,
    const_decls_by_mod: HashMap<(ModuleId, SymbolId), usize>,
    const_exported: HashMap<(ModuleId, SymbolId), bool>,
    const_visiting: HashSet<(ModuleId, SymbolId)>,
    type_alias_decls: HashMap<(ModuleId, SymbolId), (TypeId, Span)>,
    type_alias_exported: HashMap<(ModuleId, SymbolId), bool>,
    type_aliases: HashMap<(ModuleId, SymbolId), Ty>,
    type_alias_visiting: HashSet<(ModuleId, SymbolId)>,
    struct_layout_visiting: HashSet<usize>,
    generic_structs: HashMap<(ModuleId, SymbolId), usize>,
    generic_enums: HashMap<(ModuleId, SymbolId), usize>,
    generic_type_aliases: HashMap<(ModuleId, SymbolId), usize>,
    generic_fns: HashMap<(ModuleId, SymbolId), usize>,
    generic_impls: HashMap<(ModuleId, SymbolId), Vec<usize>>,
    mono_structs: HashMap<(usize, Vec<MonoArg>), usize>,
    mono_enums: HashMap<(usize, Vec<MonoArg>), usize>,
    mono_fns: HashMap<(usize, Vec<MonoArg>), usize>,
    mono_methods: HashMap<(usize, usize, Vec<MonoArg>), usize>,
    mono_struct_origin: HashMap<usize, (usize, Vec<MonoArg>)>,
    mono_enum_origin: HashMap<usize, (usize, Vec<MonoArg>)>,
    active_type_params: HashMap<SymbolId, Ty>,
    active_const_params: HashMap<SymbolId, u64>,
    const_env: HashMap<SymbolId, ConstValue>,
    pending_mono_fns: Vec<PendingMonoFn>,
    mono_depth: usize,
    fn_uses_fp: HashSet<usize>,
    entry_fn: Option<usize>,
    expr_types: Vec<Ty>,
    expr_res: Vec<ExprResolution>,
    expr_volatile: Vec<bool>,
    assign_targets: HashMap<StmtId, AssignTarget>,
    match_stmts: HashMap<StmtId, ResolvedMatch>,
    match_exprs: HashMap<ExprId, ResolvedMatch>,
    struct_destructures: HashMap<StmtId, ResolvedDestructure>,
    for_range_tys: HashMap<StmtId, Ty>,
    resolved_asms: HashMap<StmtId, ResolvedAsm>,
    static_reads: HashMap<usize, HashSet<usize>>,
    static_writes: HashMap<usize, HashSet<usize>>,
    fn_static_accesses: HashMap<usize, Vec<StaticAccess>>,
    call_edges_crit: HashMap<usize, Vec<(usize, bool, Span)>>,
    critical_ptr_escapes: Vec<(usize, Span)>,
    call_graph: HashMap<usize, Vec<(usize, Span)>>,
    address_taken_fns: HashSet<usize>,
    indirect_call_sites: Vec<(usize, Ty, bool, Span)>,
    indirect_call_expr_types: HashMap<ExprId, Ty>,
    indirect_call_targets: HashMap<usize, Vec<usize>>,
    indirect_stack_caps: HashMap<usize, Vec<u64>>,
    fn_ptr_stack_caps: Vec<(usize, u64, Span)>,
    fn_value_no_alloc_checks: Vec<(usize, Span)>,
    custom_direct_calls: Vec<CustomDirectCall>,
    custom_indirect_calls: Vec<CustomIndirectCall>,
    fn_value_custom_effect_checks: Vec<FnValueCustomEffectCheck>,
    scope_provides_stack: Vec<BTreeSet<String>>,
    scope_forbids_stack: Vec<BTreeSet<String>>,
    fn_reads_volatile: HashMap<usize, bool>,
    wait_checks: Vec<(ExprId, Span)>,
    scopes: Vec<HashMap<SymbolId, VarInfo>>,
    current_mod: ModuleId,
    current_fn: Option<usize>,
    current_ret_ty: Ty,
    loop_depth: usize,
    critical_depth: usize,
    defer_depth: usize,
}

impl<'a> Checker<'a> {
    fn unbind(self) -> OwnedChecker {
        OwnedChecker {
            ptr_bits: self.ptr_bits,
            has_fpu: self.has_fpu,
            smp: self.smp,
            orig_item_count: self.orig_item_count,
            mmio_blocks: self.mmio_blocks,
            mmio_by_mod: self.mmio_by_mod,
            structs: self.structs,
            struct_by_mod: self.struct_by_mod,
            enums: self.enums,
            enum_by_mod: self.enum_by_mod,
            statics: self.statics,
            static_by_mod: self.static_by_mod,
            extern_symbols: self.extern_symbols,
            extern_symbol_by_mod: self.extern_symbol_by_mod,
            fn_sigs: self.fn_sigs,
            fn_by_mod: self.fn_by_mod,
            item_fn_ids: self.item_fn_ids,
            item_impl_fn_ids: self.item_impl_fn_ids,
            impl_methods: self.impl_methods,
            enum_impl_methods: self.enum_impl_methods,
            method_receivers: self.method_receivers,
            current_impl_target: self.current_impl_target,
            call_targets: self.call_targets,
            consts_by_mod: self.consts_by_mod,
            const_decls_by_mod: self.const_decls_by_mod,
            const_exported: self.const_exported,
            const_visiting: self.const_visiting,
            type_alias_decls: self.type_alias_decls,
            type_alias_exported: self.type_alias_exported,
            type_aliases: self.type_aliases,
            type_alias_visiting: self.type_alias_visiting,
            struct_layout_visiting: self.struct_layout_visiting,
            generic_structs: self.generic_structs,
            generic_enums: self.generic_enums,
            generic_type_aliases: self.generic_type_aliases,
            generic_fns: self.generic_fns,
            generic_impls: self.generic_impls,
            mono_structs: self.mono_structs,
            mono_enums: self.mono_enums,
            mono_fns: self.mono_fns,
            mono_methods: self.mono_methods,
            mono_struct_origin: self.mono_struct_origin,
            mono_enum_origin: self.mono_enum_origin,
            active_type_params: self.active_type_params,
            active_const_params: self.active_const_params,
            const_env: self.const_env,
            pending_mono_fns: self.pending_mono_fns,
            mono_depth: self.mono_depth,
            fn_uses_fp: self.fn_uses_fp,
            entry_fn: self.entry_fn,
            expr_types: self.expr_types,
            expr_res: self.expr_res,
            expr_volatile: self.expr_volatile,
            assign_targets: self.assign_targets,
            match_stmts: self.match_stmts,
            match_exprs: self.match_exprs,
            struct_destructures: self.struct_destructures,
            for_range_tys: self.for_range_tys,
            resolved_asms: self.resolved_asms,
            static_reads: self.static_reads,
            static_writes: self.static_writes,
            fn_static_accesses: self.fn_static_accesses,
            call_edges_crit: self.call_edges_crit,
            critical_ptr_escapes: self.critical_ptr_escapes,
            call_graph: self.call_graph,
            address_taken_fns: self.address_taken_fns,
            indirect_call_sites: self.indirect_call_sites,
            indirect_call_expr_types: self.indirect_call_expr_types,
            indirect_call_targets: self.indirect_call_targets,
            indirect_stack_caps: self.indirect_stack_caps,
            fn_ptr_stack_caps: self.fn_ptr_stack_caps,
            fn_value_no_alloc_checks: self.fn_value_no_alloc_checks,
            custom_direct_calls: self.custom_direct_calls,
            custom_indirect_calls: self.custom_indirect_calls,
            fn_value_custom_effect_checks: self.fn_value_custom_effect_checks,
            scope_provides_stack: self.scope_provides_stack,
            scope_forbids_stack: self.scope_forbids_stack,
            fn_reads_volatile: self.fn_reads_volatile,
            wait_checks: self.wait_checks,
            scopes: self.scopes,
            current_mod: self.current_mod,
            current_fn: self.current_fn,
            current_ret_ty: self.current_ret_ty,
            loop_depth: self.loop_depth,
            critical_depth: self.critical_depth,
            defer_depth: self.defer_depth,
        }
    }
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

    fn is_visible(&self, decl_mod: ModuleId, exported: bool) -> bool {
        decl_mod == self.current_mod || exported
    }

    fn module_display(&self, m: ModuleId) -> &str {
        self.ast
            .module_names
            .get(m.0 as usize)
            .map(String::as_str)
            .unwrap_or("module")
    }

    fn emit_private_item(&mut self, kind: &str, name: SymbolId, decl_mod: ModuleId, span: Span) {
        let item_name = self.interner.resolve(name).to_owned();
        let mod_name = self.module_display(decl_mod).to_owned();
        self.diags.push(
            Diagnostic::error(
                "E0085",
                span,
                format!("{kind} '{item_name}' is private to module '{mod_name}'"),
            )
            .with_note("add 'pub' to the declaration to make it accessible across modules"),
        );
    }

    fn check_struct_field_vis(&mut self, struct_idx: usize, field_idx: usize, span: Span) {
        let st = &self.structs[struct_idx];
        if st.module != self.current_mod
            && !st.field_exported.get(field_idx).copied().unwrap_or(false)
        {
            let fname = self.interner.resolve(st.fields[field_idx].0).to_owned();
            let sname = self.interner.resolve(st.name).to_owned();
            let mod_name = self.module_display(st.module).to_owned();
            self.diags.push(
                Diagnostic::error(
                    "E0085",
                    span,
                    format!(
                        "field '{fname}' of struct '{sname}' is private to module '{mod_name}'"
                    ),
                )
                .with_note("mark the field 'pub' or access it through a 'pub' method"),
            );
        }
    }

    fn check_struct_bitfield_vis(&mut self, struct_idx: usize, bf_sym: SymbolId, span: Span) {
        let st = &self.structs[struct_idx];
        if st.module != self.current_mod
            && !st.bitfield_exported.get(&bf_sym).copied().unwrap_or(false)
        {
            let fname = self.interner.resolve(bf_sym).to_owned();
            let sname = self.interner.resolve(st.name).to_owned();
            let mod_name = self.module_display(st.module).to_owned();
            self.diags.push(
                Diagnostic::error(
                    "E0085",
                    span,
                    format!(
                        "bitfield '{fname}' of struct '{sname}' is private to module '{mod_name}'"
                    ),
                )
                .with_note("mark the bitfield 'pub' or access it through a 'pub' method"),
            );
        }
    }

    fn check_struct_raw_vis(&mut self, struct_idx: usize, span: Span) {
        let st = &self.structs[struct_idx];
        if st.module != self.current_mod && st.bitfield_exported.values().any(|&exp| !exp) {
            let sname = self.interner.resolve(st.name).to_owned();
            let mod_name = self.module_display(st.module).to_owned();
            self.diags.push(
                Diagnostic::error(
                    "E0085",
                    span,
                    format!(
                        "cannot access '.raw' on bitfield struct '{sname}' outside module '{mod_name}' while it has private bitfields"
                    ),
                )
                .with_note("mark all bitfields 'pub' or expose a helper method on the struct"),
            );
        }
    }

    fn check_struct_lit_vis(&mut self, struct_idx: usize, span: Span) {
        let st = &self.structs[struct_idx];
        if st.module == self.current_mod {
            return;
        }
        let sname = self.interner.resolve(st.name).to_owned();
        let mod_name = self.module_display(st.module).to_owned();
        if st.bitfield_width.is_some() {
            if let Some((&bf_sym, _)) = st.bitfield_exported.iter().find(|&(_, &exp)| !exp) {
                let fname = self.interner.resolve(bf_sym).to_owned();
                self.diags.push(
                    Diagnostic::error(
                        "E0085",
                        span,
                        format!(
                            "cannot construct bitfield struct '{sname}' outside module '{mod_name}' because bitfield '{fname}' is private"
                        ),
                    )
                    .with_note("construct it through a 'pub fn' constructor method in its defining module"),
                );
            }
        } else if let Some((fi, _)) = st.field_exported.iter().enumerate().find(|&(_, &exp)| !exp) {
            let fname = self.interner.resolve(st.fields[fi].0).to_owned();
            self.diags.push(
                Diagnostic::error(
                    "E0085",
                    span,
                    format!(
                        "cannot construct struct '{sname}' outside module '{mod_name}' because field '{fname}' is private"
                    ),
                )
                .with_note("construct it through a 'pub fn' constructor method in its defining module"),
            );
        }
    }

    fn candidate_mods(&self, target_mod: Option<ModuleId>) -> Vec<ModuleId> {
        match target_mod {
            Some(m) => vec![m],
            None => self.visible_modules(),
        }
    }

    fn lookup_mmio(&self, target_mod: Option<ModuleId>, sym: SymbolId) -> Option<usize> {
        for m in self.candidate_mods(target_mod) {
            if let Some(&idx) = self.mmio_by_mod.get(&(m, sym))
                && self.is_visible(m, self.mmio_blocks[idx].exported)
            {
                return Some(idx);
            }
        }
        None
    }

    fn lookup_mmio_checked(
        &mut self,
        target_mod: Option<ModuleId>,
        sym: SymbolId,
        span: Span,
    ) -> Option<usize> {
        if let Some(idx) = self.lookup_mmio(target_mod, sym) {
            return Some(idx);
        }
        for m in self.candidate_mods(target_mod) {
            if let Some(&idx) = self.mmio_by_mod.get(&(m, sym)) {
                self.emit_private_item("MMIO block", sym, m, span);
                return Some(idx);
            }
        }
        None
    }

    fn lookup_const_in_mod(&mut self, m: ModuleId, sym: SymbolId) -> Option<(Ty, u128)> {
        if let Some(v) = self.consts_by_mod.get(&(m, sym)) {
            return Some(v.clone());
        }
        if let Some(&item_idx) = self.const_decls_by_mod.get(&(m, sym)) {
            if !self.const_visiting.insert((m, sym)) {
                let span = match &self.ast.items[item_idx] {
                    Item::Const(c) => c.span,
                    _ => Span::default(),
                };
                self.diags.error(
                    "E0042",
                    span,
                    format!(
                        "cyclic constant definition '{}'",
                        self.interner.resolve(sym)
                    ),
                );
                return None;
            }
            let prev_mod = self.current_mod;
            self.current_mod = m;
            if let Item::Const(c) = &self.ast.items[item_idx] {
                self.collect_const(m, c);
            }
            self.current_mod = prev_mod;
            self.const_visiting.remove(&(m, sym));
            return self.consts_by_mod.get(&(m, sym)).cloned();
        }
        None
    }

    fn lookup_const(&mut self, target_mod: Option<ModuleId>, sym: SymbolId) -> Option<(Ty, u128)> {
        for m in self.candidate_mods(target_mod) {
            let exists = self.consts_by_mod.contains_key(&(m, sym))
                || self.const_decls_by_mod.contains_key(&(m, sym));
            if exists {
                let exported = self.const_exported.get(&(m, sym)).copied().unwrap_or(false);
                if self.is_visible(m, exported) {
                    return self.lookup_const_in_mod(m, sym);
                }
            }
        }
        None
    }

    fn lookup_const_checked(
        &mut self,
        target_mod: Option<ModuleId>,
        sym: SymbolId,
        span: Span,
    ) -> Option<(Ty, u128)> {
        if let Some(v) = self.lookup_const(target_mod, sym) {
            return Some(v);
        }
        for m in self.candidate_mods(target_mod) {
            let exists = self.consts_by_mod.contains_key(&(m, sym))
                || self.const_decls_by_mod.contains_key(&(m, sym));
            if exists {
                self.emit_private_item("constant", sym, m, span);
                return self.lookup_const_in_mod(m, sym);
            }
        }
        None
    }

    fn lookup_type_alias_in_mod(&mut self, m: ModuleId, sym: SymbolId) -> Option<Ty> {
        if let Some(t) = self.type_aliases.get(&(m, sym)) {
            return Some(t.clone());
        }
        if let Some(&(ty_id, span)) = self.type_alias_decls.get(&(m, sym)) {
            if !self.type_alias_visiting.insert((m, sym)) {
                self.diags.error(
                    "E0038",
                    span,
                    format!("cyclic type alias '{}'", self.interner.resolve(sym)),
                );
                self.type_aliases.insert((m, sym), Ty::Error);
                return Some(Ty::Error);
            }
            let prev_mod = self.current_mod;
            self.current_mod = m;
            let resolved = self.resolve_type(ty_id);
            self.current_mod = prev_mod;
            self.type_alias_visiting.remove(&(m, sym));
            self.type_aliases.insert((m, sym), resolved.clone());
            return Some(resolved);
        }
        None
    }

    fn lookup_type_alias(&mut self, target_mod: Option<ModuleId>, sym: SymbolId) -> Option<Ty> {
        for m in self.candidate_mods(target_mod) {
            let exists = self.type_aliases.contains_key(&(m, sym))
                || self.type_alias_decls.contains_key(&(m, sym));
            if exists {
                let exported = self
                    .type_alias_exported
                    .get(&(m, sym))
                    .copied()
                    .unwrap_or(false);
                if self.is_visible(m, exported) {
                    return self.lookup_type_alias_in_mod(m, sym);
                }
            }
        }
        None
    }

    fn lookup_type_alias_checked(
        &mut self,
        target_mod: Option<ModuleId>,
        sym: SymbolId,
        span: Span,
    ) -> Option<Ty> {
        if let Some(t) = self.lookup_type_alias(target_mod, sym) {
            return Some(t);
        }
        for m in self.candidate_mods(target_mod) {
            let exists = self.type_aliases.contains_key(&(m, sym))
                || self.type_alias_decls.contains_key(&(m, sym));
            if exists {
                self.emit_private_item("type alias", sym, m, span);
                return self.lookup_type_alias_in_mod(m, sym);
            }
        }
        None
    }

    fn layout_of(&mut self, ty: &Ty, span: Span) -> (u64, u64) {
        let ptr_bytes = (self.ptr_bits / 8) as u64;
        match ty {
            Ty::Unit | Ty::Never | Ty::Error | Ty::IntLit => (0, 1),
            Ty::Bool | Ty::U8 | Ty::I8 | Ty::Atomic(AtomicKind::Bool | AtomicKind::U8) => (1, 1),
            Ty::U16 | Ty::I16 | Ty::Atomic(AtomicKind::U16) => (2, 2),
            Ty::U32 | Ty::I32 | Ty::F32 | Ty::Atomic(AtomicKind::U32) => (4, 4),
            Ty::U64 | Ty::I64 | Ty::F64 | Ty::FloatLit | Ty::Atomic(AtomicKind::U64) => (8, 8),
            Ty::Usize
            | Ty::Isize
            | Ty::Ptr { .. }
            | Ty::FnPtr { .. }
            | Ty::MmioHandle(_)
            | Ty::Atomic(AtomicKind::Usize) => (ptr_bytes, ptr_bytes),
            Ty::Slice { .. } => (ptr_bytes * 2, ptr_bytes),
            Ty::Enum(idx) => {
                let backing = self.enums[*idx].backing_ty.clone();
                let (tag_sz, tag_al) = self.layout_of(&backing, span);
                if !self.enums[*idx].is_tagged {
                    return (tag_sz, tag_al);
                }
                let p_sz = self.enums[*idx].payload_size;
                let p_al = self.enums[*idx].payload_align;
                let total_al = tag_al.max(p_al);
                let p_off = align_up(tag_sz, p_al);
                (align_up(p_off.saturating_add(p_sz), total_al), total_al)
            }
            Ty::Array { elem, len } => {
                let (es, ea) = self.layout_of(elem, span);
                (es.saturating_mul(*len), ea)
            }
            Ty::MaybeUninit(inner) => self.layout_of(inner, span),
            Ty::Struct(idx) => {
                if !self.struct_layout_visiting.insert(*idx) {
                    self.diags.error(
                        "E0038",
                        span,
                        format!(
                            "recursive struct '{}' has infinite size",
                            self.interner.resolve(self.structs[*idx].name)
                        ),
                    );
                    return (0, 1);
                }
                let packed = self.structs[*idx].packed;
                let forced_align = self.structs[*idx].align.unwrap_or(1);
                let fields: Vec<Ty> = self.structs[*idx]
                    .fields
                    .iter()
                    .map(|(_, t)| t.clone())
                    .collect();
                let mut offset = 0u64;
                let mut max_align = if packed { 1 } else { forced_align.max(1) };
                for ft in &fields {
                    let (fs, fa) = self.layout_of(ft, span);
                    if !packed {
                        max_align = max_align.max(fa);
                        offset = align_up(offset, fa);
                    }
                    offset = offset.saturating_add(fs);
                }
                let size = if packed {
                    offset
                } else {
                    align_up(offset, max_align)
                };
                self.struct_layout_visiting.remove(idx);
                (size, max_align)
            }
            _ => (0, 1),
        }
    }

    fn field_offset_of(&mut self, struct_idx: usize, field_idx: usize, span: Span) -> u64 {
        let packed = self.structs[struct_idx].packed;
        let fields: Vec<Ty> = self.structs[struct_idx]
            .fields
            .iter()
            .take(field_idx + 1)
            .map(|(_, t)| t.clone())
            .collect();
        let mut offset = 0u64;
        for (i, ft) in fields.iter().enumerate() {
            let (fs, fa) = self.layout_of(ft, span);
            if !packed {
                offset = align_up(offset, fa);
            }
            if i == field_idx {
                return offset;
            }
            offset = offset.saturating_add(fs);
        }
        offset
    }

    fn lookup_struct(&self, target_mod: Option<ModuleId>, sym: SymbolId) -> Option<usize> {
        for m in self.candidate_mods(target_mod) {
            if let Some(&idx) = self.struct_by_mod.get(&(m, sym))
                && self.is_visible(m, self.structs[idx].exported)
            {
                return Some(idx);
            }
        }
        None
    }

    fn lookup_struct_checked(
        &mut self,
        target_mod: Option<ModuleId>,
        sym: SymbolId,
        span: Span,
    ) -> Option<usize> {
        if let Some(idx) = self.lookup_struct(target_mod, sym) {
            return Some(idx);
        }
        for m in self.candidate_mods(target_mod) {
            if let Some(&idx) = self.struct_by_mod.get(&(m, sym)) {
                self.emit_private_item("struct", sym, m, span);
                return Some(idx);
            }
        }
        None
    }

    fn lookup_enum(&self, target_mod: Option<ModuleId>, sym: SymbolId) -> Option<usize> {
        for m in self.candidate_mods(target_mod) {
            if let Some(&idx) = self.enum_by_mod.get(&(m, sym))
                && self.is_visible(m, self.enums[idx].exported)
            {
                return Some(idx);
            }
        }
        None
    }

    fn lookup_enum_checked(
        &mut self,
        target_mod: Option<ModuleId>,
        sym: SymbolId,
        span: Span,
    ) -> Option<usize> {
        if let Some(idx) = self.lookup_enum(target_mod, sym) {
            return Some(idx);
        }
        for m in self.candidate_mods(target_mod) {
            if let Some(&idx) = self.enum_by_mod.get(&(m, sym)) {
                self.emit_private_item("enum", sym, m, span);
                return Some(idx);
            }
        }
        None
    }

    fn lookup_fn(&self, target_mod: Option<ModuleId>, sym: SymbolId) -> Option<usize> {
        for m in self.candidate_mods(target_mod) {
            if let Some(&idx) = self.fn_by_mod.get(&(m, sym))
                && self.is_visible(m, self.fn_sigs[idx].exported)
            {
                return Some(idx);
            }
        }
        None
    }

    fn lookup_fn_checked(
        &mut self,
        target_mod: Option<ModuleId>,
        sym: SymbolId,
        span: Span,
    ) -> Option<usize> {
        if let Some(idx) = self.lookup_fn(target_mod, sym) {
            return Some(idx);
        }
        for m in self.candidate_mods(target_mod) {
            if let Some(&idx) = self.fn_by_mod.get(&(m, sym)) {
                self.emit_private_item("function", sym, m, span);
                return Some(idx);
            }
        }
        None
    }

    fn lookup_static(&self, target_mod: Option<ModuleId>, sym: SymbolId) -> Option<usize> {
        for m in self.candidate_mods(target_mod) {
            if let Some(&idx) = self.static_by_mod.get(&(m, sym))
                && self.is_visible(m, self.statics[idx].exported)
            {
                return Some(idx);
            }
        }
        None
    }

    fn lookup_static_checked(
        &mut self,
        target_mod: Option<ModuleId>,
        sym: SymbolId,
        span: Span,
    ) -> Option<usize> {
        if let Some(idx) = self.lookup_static(target_mod, sym) {
            return Some(idx);
        }
        for m in self.candidate_mods(target_mod) {
            if let Some(&idx) = self.static_by_mod.get(&(m, sym)) {
                self.emit_private_item("static", sym, m, span);
                return Some(idx);
            }
        }
        None
    }

    fn lookup_extern_symbol(&self, target_mod: Option<ModuleId>, sym: SymbolId) -> Option<usize> {
        for m in self.candidate_mods(target_mod) {
            if let Some(&idx) = self.extern_symbol_by_mod.get(&(m, sym))
                && self.is_visible(m, self.extern_symbols[idx].exported)
            {
                return Some(idx);
            }
        }
        None
    }

    fn lookup_extern_symbol_checked(
        &mut self,
        target_mod: Option<ModuleId>,
        sym: SymbolId,
        span: Span,
    ) -> Option<usize> {
        if let Some(idx) = self.lookup_extern_symbol(target_mod, sym) {
            return Some(idx);
        }
        for m in self.candidate_mods(target_mod) {
            if let Some(&idx) = self.extern_symbol_by_mod.get(&(m, sym)) {
                self.emit_private_item("extern symbol", sym, m, span);
                return Some(idx);
            }
        }
        None
    }

    fn record_static_read(&mut self, static_id: usize, span: Span) {
        if let Some(fid) = self.current_fn {
            self.static_reads.entry(fid).or_default().insert(static_id);
            if self.statics[static_id].mutable {
                self.fn_static_accesses
                    .entry(fid)
                    .or_default()
                    .push(StaticAccess {
                        static_id,
                        is_write: false,
                        in_critical: self.critical_depth > 0,
                        span,
                    });
            }
        }
    }

    fn record_static_write(&mut self, static_id: usize, span: Span) {
        if let Some(fid) = self.current_fn {
            self.static_writes.entry(fid).or_default().insert(static_id);
            if self.statics[static_id].mutable {
                self.fn_static_accesses
                    .entry(fid)
                    .or_default()
                    .push(StaticAccess {
                        static_id,
                        is_write: true,
                        in_critical: self.critical_depth > 0,
                        span,
                    });
            }
        }
    }

    fn collect_items(&mut self) {
        // Pass 1: register struct & enum names per module so fields and function signatures can reference them.
        for (item_idx, item) in self.ast.items.iter().enumerate() {
            let m = self.item_mod(item_idx);
            match item {
                Item::Struct(s) => {
                    if self.struct_by_mod.contains_key(&(m, s.name))
                        || self.enum_by_mod.contains_key(&(m, s.name))
                        || self.mmio_by_mod.contains_key(&(m, s.name))
                        || self.type_alias_decls.contains_key(&(m, s.name))
                        || self.generic_structs.contains_key(&(m, s.name))
                        || self.generic_enums.contains_key(&(m, s.name))
                        || self.generic_type_aliases.contains_key(&(m, s.name))
                    {
                        self.diags.error(
                            "E0033",
                            s.name_span,
                            format!("duplicate type '{}'", self.interner.resolve(s.name)),
                        );
                    } else if !s.generic_params.is_empty() {
                        self.generic_structs.insert((m, s.name), item_idx);
                    } else {
                        let idx = self.structs.len();
                        let (packed, transparent, linear, endian, forced_align, bitfield_width) =
                            self.parse_struct_header_attrs(s);
                        self.struct_by_mod.insert((m, s.name), idx);
                        self.structs.push(ResolvedStruct {
                            module: m,
                            exported: s.exported,
                            name: s.name,
                            mono_name: None,
                            packed,
                            transparent,
                            linear,
                            endian,
                            align: forced_align,
                            tail_pad: 0,
                            bitfield_width,
                            bitfields: HashMap::new(),
                            bitfield_exported: HashMap::new(),
                            fields: Vec::new(),
                            field_exported: Vec::new(),
                            field_index: HashMap::new(),
                        });
                    }
                }
                Item::Enum(e) => {
                    if self.struct_by_mod.contains_key(&(m, e.name))
                        || self.enum_by_mod.contains_key(&(m, e.name))
                        || self.mmio_by_mod.contains_key(&(m, e.name))
                        || self.type_alias_decls.contains_key(&(m, e.name))
                        || self.generic_structs.contains_key(&(m, e.name))
                        || self.generic_enums.contains_key(&(m, e.name))
                        || self.generic_type_aliases.contains_key(&(m, e.name))
                    {
                        self.diags.error(
                            "E0033",
                            e.name_span,
                            format!("duplicate type '{}'", self.interner.resolve(e.name)),
                        );
                    } else if !e.generic_params.is_empty() {
                        self.generic_enums.insert((m, e.name), item_idx);
                    } else {
                        let idx = self.enums.len();
                        let linear = self.parse_enum_header_attrs(e);
                        self.enum_by_mod.insert((m, e.name), idx);
                        self.enums.push(ResolvedEnum {
                            module: m,
                            exported: e.exported,
                            name: e.name,
                            mono_name: None,
                            linear,
                            backing_ty: Ty::U8,
                            is_tagged: false,
                            payload_size: 0,
                            payload_align: 1,
                            variants: HashMap::new(),
                            variant_payloads: HashMap::new(),
                        });
                    }
                }
                Item::TypeAlias(ta) => {
                    if self.struct_by_mod.contains_key(&(m, ta.name))
                        || self.enum_by_mod.contains_key(&(m, ta.name))
                        || self.mmio_by_mod.contains_key(&(m, ta.name))
                        || self.type_alias_decls.contains_key(&(m, ta.name))
                        || self.generic_structs.contains_key(&(m, ta.name))
                        || self.generic_enums.contains_key(&(m, ta.name))
                        || self.generic_type_aliases.contains_key(&(m, ta.name))
                    {
                        self.diags.error(
                            "E0033",
                            ta.name_span,
                            format!("duplicate type '{}'", self.interner.resolve(ta.name)),
                        );
                    } else if !ta.generic_params.is_empty() {
                        self.generic_type_aliases.insert((m, ta.name), item_idx);
                    } else {
                        self.type_alias_decls.insert((m, ta.name), (ta.ty, ta.span));
                        self.type_alias_exported.insert((m, ta.name), ta.exported);
                    }
                }
                Item::Mmio(mm) => {
                    if self.mmio_by_mod.contains_key(&(m, mm.name))
                        || self.struct_by_mod.contains_key(&(m, mm.name))
                        || self.enum_by_mod.contains_key(&(m, mm.name))
                        || self.type_alias_decls.contains_key(&(m, mm.name))
                        || self.generic_structs.contains_key(&(m, mm.name))
                        || self.generic_enums.contains_key(&(m, mm.name))
                        || self.generic_type_aliases.contains_key(&(m, mm.name))
                    {
                        self.diags.error(
                            "E0100",
                            mm.name_span,
                            format!("duplicate MMIO block '{}'", self.interner.resolve(mm.name)),
                        );
                    } else {
                        let idx = self.mmio_blocks.len();
                        self.mmio_by_mod.insert((m, mm.name), idx);
                        self.mmio_blocks.push(ResolvedMmio {
                            module: m,
                            exported: mm.exported,
                            name: mm.name,
                            base_addr: mm.base_addr.map(|_| 0),
                            max_align: 1,
                            max_end_offset: 0,
                            regs: Vec::new(),
                            reg_by_name: HashMap::new(),
                        });
                    }
                }
                Item::Const(c) => {
                    self.const_decls_by_mod.insert((m, c.name), item_idx);
                    self.const_exported.insert((m, c.name), c.exported);
                }
                Item::Fn(f) if !f.generic_params.is_empty() => {
                    if let std::collections::hash_map::Entry::Vacant(e) =
                        self.generic_fns.entry((m, f.name))
                    {
                        e.insert(item_idx);
                    } else {
                        self.diags.error(
                            "E0030",
                            f.name_span,
                            format!("duplicate function '{}'", self.interner.resolve(f.name)),
                        );
                    }
                }
                Item::Impl(imp)
                    if !imp.generic_params.is_empty() || !imp.target_args.is_empty() =>
                {
                    self.generic_impls
                        .entry((m, imp.target))
                        .or_default()
                        .push(item_idx);
                }
                _ => {}
            }
        }

        // Pass 2a: resolve type aliases, struct fields, enum variants, and mmio layouts first.
        for (item_idx, item) in self.ast.items.iter().enumerate() {
            let m = self.item_mod(item_idx);
            self.current_mod = m;
            match item {
                Item::TypeAlias(ta) if ta.generic_params.is_empty() => {
                    let _ = self.lookup_type_alias(Some(m), ta.name);
                }
                Item::Struct(s) if s.generic_params.is_empty() => self.collect_struct(m, s),
                Item::Enum(e) if e.generic_params.is_empty() => self.collect_enum(m, e),
                Item::Mmio(mm) => self.collect_mmio(m, mm),
                _ => {}
            }
        }

        // Compute tagged enum payload sizes/alignments now that all struct fields & enum payloads are resolved.
        for idx in 0..self.enums.len() {
            self.compute_enum_payload_layout(idx);
        }

        // Compute tail padding for `@align(N)` structs now that all struct fields are resolved.
        for idx in 0..self.structs.len() {
            self.compute_struct_tail_pad(idx);
        }

        // Validate `@transparent`, `@big_endian`, and `@little_endian` field invariants
        // now that all struct fields and enum layouts are resolved.
        for (item_idx, item) in self.ast.items.iter().enumerate() {
            let m = self.item_mod(item_idx);
            if let Item::Struct(s) = item
                && s.generic_params.is_empty()
            {
                self.validate_struct_layout_attrs(m, s);
            }
        }

        // Validate `@linear` containment: concrete structs/enums containing a linear field
        // or variant payload must explicitly declare `@linear` (E0701).
        self.validate_concrete_linear_decls();

        // Pass 2b: resolve remaining consts and fn signatures (can now reference MMIO types, layout queries, and consts).
        for (item_idx, item) in self.ast.items.iter().enumerate() {
            let m = self.item_mod(item_idx);
            self.current_mod = m;
            match item {
                Item::Const(c) => {
                    if !self.consts_by_mod.contains_key(&(m, c.name)) {
                        self.collect_const(m, c);
                    }
                }
                Item::Fn(f) if f.generic_params.is_empty() => self.collect_fn(item_idx, m, f),
                Item::Impl(imp) if imp.generic_params.is_empty() && imp.target_args.is_empty() => {
                    self.collect_impl(item_idx, m, imp);
                }
                _ => {}
            }
        }

        // Pass 3: resolve static globals, extern linker symbols, and evaluate top-level static_asserts.
        for (item_idx, item) in self.ast.items.iter().enumerate() {
            let m = self.item_mod(item_idx);
            self.current_mod = m;
            match item {
                Item::Static(st) => self.collect_static(m, st),
                Item::ExternSymbol(es) => self.collect_extern_symbol(m, es),
                Item::StaticAssert(sa) => {
                    self.check_static_assert(sa.cond, sa.message.as_deref(), sa.span);
                }
                _ => {}
            }
        }
    }

    fn collect_extern_symbol(&mut self, mod_id: ModuleId, es: &ExternSymbolDecl) {
        let name_str = self.interner.resolve(es.name).to_owned();
        if self.extern_symbol_by_mod.contains_key(&(mod_id, es.name))
            || self.static_by_mod.contains_key(&(mod_id, es.name))
            || self.consts_by_mod.contains_key(&(mod_id, es.name))
        {
            self.diags.error(
                "E0030",
                es.name_span,
                format!("duplicate symbol/value definition '{name_str}'"),
            );
            return;
        }
        if let Some(known) = self.builtin_linker_symbols
            && !known.iter().any(|k| k == &name_str)
        {
            self.diags.warning(
                "W0003",
                es.name_span,
                format!(
                    "extern symbol '{name_str}' is not one of Mantle's auto-generated linker symbols ({}); pass '--linker-script' or '--link-obj' if defined externally",
                    known.join(", ")
                ),
            );
        }
        let id = self.extern_symbols.len();
        self.extern_symbol_by_mod.insert((mod_id, es.name), id);
        self.extern_symbols.push(ResolvedExternSymbol {
            id,
            module: mod_id,
            exported: es.exported,
            name: es.name,
            link_name: name_str,
            name_span: es.name_span,
            span: es.span,
        });
    }

    fn parse_enum_header_attrs(&mut self, e: &EnumDecl) -> bool {
        let mut linear = false;
        for a in &e.attrs {
            match a.kind {
                AttrKind::Linear => linear = true,
                _ => {
                    self.diags.error(
                        "E0014",
                        a.span,
                        "only '@linear' is supported on 'enum' declarations",
                    );
                }
            }
        }
        linear
    }

    fn parse_struct_header_attrs(
        &mut self,
        s: &StructDecl,
    ) -> (
        bool,
        bool,
        bool,
        Option<Endianness>,
        Option<u64>,
        Option<RegWidth>,
    ) {
        let mut packed = false;
        let mut transparent = false;
        let mut linear = false;
        let mut has_big_endian = false;
        let mut has_little_endian = false;
        let mut forced_align: Option<u64> = None;
        let mut bitfield_width: Option<RegWidth> = None;
        for a in &s.attrs {
            match a.kind {
                AttrKind::Packed => packed = true,
                AttrKind::Transparent => transparent = true,
                AttrKind::Linear => linear = true,
                AttrKind::BigEndian => has_big_endian = true,
                AttrKind::LittleEndian => has_little_endian = true,
                AttrKind::Align(al) => {
                    forced_align = Some(forced_align.map_or(al, |prev| prev.max(al)));
                }
                AttrKind::Bitfield(w) => {
                    bitfield_width = Some(w);
                }
                _ => {
                    self.diags.error(
                        "E0014",
                        a.span,
                        "only '@linear', '@packed', '@transparent', '@big_endian', '@little_endian', '@align(N)', and '@bitfield(T)' are supported on 'struct' declarations",
                    );
                }
            }
        }
        if has_big_endian && has_little_endian {
            self.diags.error(
                "E0014",
                s.name_span,
                "'@big_endian' and '@little_endian' cannot be combined on the same struct",
            );
        }
        let endian = if has_big_endian {
            Some(Endianness::Big)
        } else if has_little_endian {
            Some(Endianness::Little)
        } else {
            None
        };
        if packed && forced_align.is_some_and(|a| a > 1) {
            self.diags.error(
                "E0014",
                s.name_span,
                "'@packed' cannot be combined with '@align(N)' where N > 1",
            );
        }
        if transparent
            && (packed || forced_align.is_some() || bitfield_width.is_some() || endian.is_some())
        {
            self.diags.error(
                "E0014",
                s.name_span,
                "'@transparent' cannot be combined with '@packed', '@align(N)', '@bitfield(T)', '@big_endian', or '@little_endian'",
            );
        }
        (
            packed,
            transparent,
            linear,
            endian,
            forced_align,
            bitfield_width,
        )
    }

    fn is_linear_ty(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Struct(idx) => self.structs.get(*idx).is_some_and(|s| s.linear),
            Ty::Enum(idx) => self.enums.get(*idx).is_some_and(|e| e.linear),
            Ty::Array { elem, .. } => self.is_linear_ty(elem),
            _ => false,
        }
    }

    fn display_ty_named(&self, ty: &Ty) -> String {
        match ty {
            Ty::Struct(idx) => {
                let s = &self.structs[*idx];
                s.mono_name
                    .clone()
                    .unwrap_or_else(|| self.interner.resolve(s.name).to_owned())
            }
            Ty::Enum(idx) => {
                let e = &self.enums[*idx];
                e.mono_name
                    .clone()
                    .unwrap_or_else(|| self.interner.resolve(e.name).to_owned())
            }
            Ty::Array { elem, len } => format!("[{}; {len}]", self.display_ty_named(elem)),
            Ty::MaybeUninit(inner) => format!("MaybeUninit<{}>", self.display_ty_named(inner)),
            other => other.display(),
        }
    }

    fn ty_contains_linear_decl(&self, ty: &Ty, visited: &mut HashSet<ImplTarget>) -> bool {
        match ty {
            Ty::Struct(idx) => {
                if self.structs[*idx].linear {
                    return true;
                }
                if !visited.insert(ImplTarget::Struct(*idx)) {
                    return false;
                }
                let res = self.structs[*idx]
                    .fields
                    .iter()
                    .any(|(_, fty)| self.ty_contains_linear_decl(fty, visited));
                visited.remove(&ImplTarget::Struct(*idx));
                res
            }
            Ty::Enum(idx) => {
                if self.enums[*idx].linear {
                    return true;
                }
                if !visited.insert(ImplTarget::Enum(*idx)) {
                    return false;
                }
                let res = self.enums[*idx]
                    .variant_payloads
                    .values()
                    .any(|pty| self.ty_contains_linear_decl(pty, visited));
                visited.remove(&ImplTarget::Enum(*idx));
                res
            }
            Ty::Array { elem, .. } => self.ty_contains_linear_decl(elem, visited),
            _ => false,
        }
    }

    fn validate_concrete_linear_decls(&mut self) {
        let mut mark_structs = Vec::new();
        let mut mark_enums = Vec::new();
        for (item_idx, item) in self.ast.items.iter().enumerate() {
            let m = self.item_mod(item_idx);
            match item {
                Item::Struct(s) if s.generic_params.is_empty() => {
                    let Some(&idx) = self.struct_by_mod.get(&(m, s.name)) else {
                        continue;
                    };
                    if self.structs[idx].linear {
                        continue;
                    }
                    let fields = self.structs[idx].fields.clone();
                    for (fi, (fsym, fty)) in fields.iter().enumerate() {
                        let mut visited = HashSet::new();
                        visited.insert(ImplTarget::Struct(idx));
                        if self.ty_contains_linear_decl(fty, &mut visited) {
                            let fspan = s.fields.get(fi).map(|f| f.span).unwrap_or(s.name_span);
                            self.diags.push(
                                Diagnostic::error(
                                    "E0701",
                                    fspan,
                                    format!(
                                        "struct '{}' contains linear field '{}' of type '{}' and must be annotated '@linear'",
                                        self.interner.resolve(s.name),
                                        self.interner.resolve(*fsym),
                                        self.display_ty_named(fty)
                                    ),
                                )
                                .with_note("add '@linear' above the struct declaration"),
                            );
                            mark_structs.push(idx);
                            break;
                        }
                    }
                }
                Item::Enum(e) if e.generic_params.is_empty() => {
                    let Some(&idx) = self.enum_by_mod.get(&(m, e.name)) else {
                        continue;
                    };
                    if self.enums[idx].linear {
                        continue;
                    }
                    let payloads = self.enums[idx].variant_payloads.clone();
                    for v in &e.variants {
                        if let Some(pty) = payloads.get(&v.name) {
                            let mut visited = HashSet::new();
                            visited.insert(ImplTarget::Enum(idx));
                            if self.ty_contains_linear_decl(pty, &mut visited) {
                                self.diags.push(
                                    Diagnostic::error(
                                        "E0701",
                                        v.span,
                                        format!(
                                            "enum '{}' contains linear variant '{}' of type '{}' and must be annotated '@linear'",
                                            self.interner.resolve(e.name),
                                            self.interner.resolve(v.name),
                                            self.display_ty_named(pty)
                                        ),
                                    )
                                    .with_note("add '@linear' above the enum declaration"),
                                );
                                mark_enums.push(idx);
                                break;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        for idx in mark_structs {
            self.structs[idx].linear = true;
        }
        for idx in mark_enums {
            self.enums[idx].linear = true;
        }
    }

    fn compute_enum_payload_layout(&mut self, idx: usize) {
        if self.enums[idx].is_tagged {
            let payloads: Vec<Ty> = self.enums[idx].variant_payloads.values().cloned().collect();
            let mut max_sz = 1u64;
            let mut max_al = 1u64;
            for pt in &payloads {
                let (sz, al) = self.layout_of(pt, Span::default());
                max_sz = max_sz.max(sz);
                max_al = max_al.max(al);
            }
            self.enums[idx].payload_size = max_sz;
            self.enums[idx].payload_align = max_al;
        }
    }

    fn compute_struct_tail_pad(&mut self, idx: usize) {
        if !self.structs[idx].packed
            && let Some(forced) = self.structs[idx].align
        {
            let fields: Vec<Ty> = self.structs[idx]
                .fields
                .iter()
                .map(|(_, t)| t.clone())
                .collect();
            let mut offset = 0u64;
            let mut nat_align = 1u64;
            for ft in &fields {
                let (fs, fa) = self.layout_of(ft, Span::default());
                nat_align = nat_align.max(fa);
                offset = align_up(offset, fa).saturating_add(fs);
            }
            let nat_size = align_up(offset, nat_align);
            let final_align = nat_align.max(forced);
            let final_size = align_up(offset, final_align);
            self.structs[idx].tail_pad = final_size.saturating_sub(nat_size);
        }
    }

    fn collect_struct(&mut self, m: ModuleId, s: &StructDecl) {
        let Some(&idx) = self.struct_by_mod.get(&(m, s.name)) else {
            return;
        };
        self.collect_struct_by_idx(idx, s);
    }

    fn collect_struct_by_idx(&mut self, idx: usize, s: &StructDecl) {
        if let Some(bw) = self.structs[idx].bitfield_width {
            let width_bits = bw.bits();
            let mut bitfields = HashMap::new();
            let mut bitfield_exported = HashMap::new();
            for bf in &s.bitfields {
                if self.interner.resolve(bf.name) == "raw" {
                    self.diags.error(
                        "E0034",
                        bf.name_span,
                        "bitfield name 'raw' is reserved for the underlying integer value",
                    );
                    continue;
                }
                if bitfields.contains_key(&bf.name) {
                    self.diags.error(
                        "E0108",
                        bf.name_span,
                        format!(
                            "duplicate bitfield '{}' in struct '{}'",
                            self.interner.resolve(bf.name),
                            self.interner.resolve(s.name)
                        ),
                    );
                    continue;
                }
                if bf.lo > bf.hi || bf.hi >= width_bits {
                    self.diags.error(
                        "E0109",
                        bf.span,
                        format!(
                            "bitfield '{}' range {}..={} is out of bounds for {}-bit bitfield struct '{}'",
                            self.interner.resolve(bf.name),
                            bf.lo,
                            bf.hi,
                            width_bits,
                            self.interner.resolve(s.name)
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
                bitfield_exported.insert(bf.name, bf.exported);
            }
            self.structs[idx].bitfields = bitfields;
            self.structs[idx].bitfield_exported = bitfield_exported;
            self.structs[idx].fields = vec![(s.name, Ty::from_reg_width(bw))];
            self.structs[idx].field_exported = vec![true];
            self.structs[idx].field_index = HashMap::new();
            return;
        }
        let mut fields = Vec::with_capacity(s.fields.len());
        let mut field_exported = Vec::with_capacity(s.fields.len());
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
            field_exported.push(f.exported);
        }
        self.structs[idx].fields = fields;
        self.structs[idx].field_exported = field_exported;
        self.structs[idx].field_index = field_index;
    }

    fn validate_struct_layout_attrs(&mut self, m: ModuleId, s: &StructDecl) {
        let Some(&idx) = self.struct_by_mod.get(&(m, s.name)) else {
            return;
        };
        self.validate_struct_layout_attrs_by_idx(idx, s);
    }

    fn validate_struct_layout_attrs_by_idx(&mut self, idx: usize, s: &StructDecl) {
        let transparent = self.structs[idx].transparent;
        let endian = self.structs[idx].endian;
        let is_bitfield = self.structs[idx].bitfield_width.is_some();

        if transparent {
            let fields: Vec<Ty> = self.structs[idx]
                .fields
                .iter()
                .map(|(_, t)| t.clone())
                .collect();
            if fields.len() != 1 {
                self.diags.error(
                    "E0014",
                    s.name_span,
                    format!(
                        "'@transparent' struct '{}' must have exactly 1 field",
                        self.interner.resolve(s.name)
                    ),
                );
            } else if fields[0] != Ty::Error {
                let f_span = s.fields.first().map(|f| f.span).unwrap_or(s.name_span);
                let (sz, _) = self.layout_of(&fields[0], f_span);
                if sz == 0 {
                    self.diags.error(
                        "E0014",
                        f_span,
                        format!(
                            "'@transparent' struct '{}' must wrap a non-zero-sized field",
                            self.interner.resolve(s.name)
                        ),
                    );
                }
            }
        }

        if let Some(endian) = endian
            && !is_bitfield
        {
            let fields: Vec<(SymbolId, Ty)> = self.structs[idx].fields.clone();
            for (fi, (f_sym, f_ty)) in fields.iter().enumerate() {
                let f_span = s.fields.get(fi).map(|f| f.span).unwrap_or(s.name_span);
                self.validate_endian_field_ty(s.name, endian, *f_sym, f_ty, f_span);
            }
        }
    }

    fn validate_endian_field_ty(
        &mut self,
        struct_name: SymbolId,
        endian: Endianness,
        field_name: SymbolId,
        ty: &Ty,
        span: Span,
    ) {
        match ty {
            Ty::U8
            | Ty::I8
            | Ty::Bool
            | Ty::U16
            | Ty::I16
            | Ty::U32
            | Ty::I32
            | Ty::U64
            | Ty::I64
            | Ty::Error => {}
            Ty::Enum(eidx) => {
                let en = &self.enums[*eidx];
                if en.is_tagged
                    || !matches!(
                        en.backing_ty,
                        Ty::U8 | Ty::I8 | Ty::U16 | Ty::I16 | Ty::U32 | Ty::I32 | Ty::U64 | Ty::I64
                    )
                {
                    self.diags.error(
                        "E0014",
                        span,
                        format!(
                            "field '{}' in '{}' struct '{}' has unsupported enum type '{}' (only fixed-width unit enums are allowed)",
                            self.interner.resolve(field_name),
                            endian.attr_name(),
                            self.interner.resolve(struct_name),
                            self.interner.resolve(en.name)
                        ),
                    );
                }
            }
            Ty::Array { elem, .. } => {
                self.validate_endian_field_ty(struct_name, endian, field_name, elem, span);
            }
            Ty::Struct(sidx) => {
                if self.structs[*sidx].endian.is_some() {
                    return;
                }
                let mut visiting = HashSet::new();
                if self.struct_has_unannotated_endian_sensitive_fields(*sidx, &mut visiting) {
                    let nested_name = self.interner.resolve(self.structs[*sidx].name).to_owned();
                    self.diags.error(
                        "E0014",
                        span,
                        format!(
                            "field '{}' in '{}' struct '{}' has unannotated struct type '{}' with multi-byte or non-byte fields (annotate '{}' with '@big_endian' or '@little_endian')",
                            self.interner.resolve(field_name),
                            endian.attr_name(),
                            self.interner.resolve(struct_name),
                            nested_name,
                            nested_name
                        ),
                    );
                }
            }
            _ => {
                self.diags.error(
                    "E0014",
                    span,
                    format!(
                        "field '{}' in '{}' struct '{}' has unsupported type '{}' (only fixed-width integers, 'bool', fixed-width unit enums, arrays, and endian-annotated structs are allowed)",
                        self.interner.resolve(field_name),
                        endian.attr_name(),
                        self.interner.resolve(struct_name),
                        ty.display()
                    ),
                );
            }
        }
    }

    fn struct_has_unannotated_endian_sensitive_fields(
        &self,
        sidx: usize,
        visiting: &mut HashSet<usize>,
    ) -> bool {
        if !visiting.insert(sidx) {
            return false;
        }
        let st = &self.structs[sidx];
        if st.endian.is_some() {
            return false;
        }
        for (_, ft) in &st.fields {
            if self.ty_is_unannotated_endian_sensitive(ft, visiting) {
                return true;
            }
        }
        false
    }

    fn ty_is_unannotated_endian_sensitive(&self, ty: &Ty, visiting: &mut HashSet<usize>) -> bool {
        match ty {
            Ty::U8 | Ty::I8 | Ty::Bool | Ty::Error => false,
            Ty::Enum(eidx) => {
                let en = &self.enums[*eidx];
                en.is_tagged || !matches!(en.backing_ty, Ty::U8 | Ty::I8)
            }
            Ty::Array { elem, .. } => self.ty_is_unannotated_endian_sensitive(elem, visiting),
            Ty::Struct(sidx) => {
                self.struct_has_unannotated_endian_sensitive_fields(*sidx, visiting)
            }
            _ => true,
        }
    }

    fn ty_has_endian_sensitive_bytes(&self, ty: &Ty) -> bool {
        match ty {
            Ty::U16 | Ty::I16 | Ty::U32 | Ty::I32 | Ty::U64 | Ty::I64 => true,
            Ty::Enum(eidx) => {
                let en = &self.enums[*eidx];
                !en.is_tagged && self.ty_has_endian_sensitive_bytes(&en.backing_ty)
            }
            Ty::Array { elem, .. } => self.ty_has_endian_sensitive_bytes(elem),
            _ => false,
        }
    }

    fn place_strips_endian(&self, place: &ResolvedPlace) -> Option<(Endianness, SymbolId)> {
        for proj in place.projs.iter().rev() {
            if let PlaceProj::Field { struct_idx, .. } = proj {
                let st = &self.structs[*struct_idx];
                if let Some(endian) = st.endian
                    && self.ty_has_endian_sensitive_bytes(&place.ty)
                {
                    return Some((endian, st.name));
                }
                return None;
            }
        }
        None
    }

    fn collect_enum(&mut self, m: ModuleId, e: &EnumDecl) {
        let Some(&idx) = self.enum_by_mod.get(&(m, e.name)) else {
            return;
        };
        self.collect_enum_by_idx(idx, e);
    }

    fn collect_enum_by_idx(&mut self, idx: usize, e: &EnumDecl) {
        let is_tagged = e.variants.iter().any(|v| v.payload.is_some());
        let backing_ty = if let Some(bty_id) = e.backing_ty {
            let bty = self.resolve_type(bty_id);
            if !bty.is_int() || bty == Ty::IntLit {
                self.diags.error(
                    "E0035",
                    self.ast.ty(bty_id).span,
                    format!(
                        "enum '{}' backing type must be a fixed integer type, found '{}'",
                        self.interner.resolve(e.name),
                        bty.display()
                    ),
                );
                Ty::U8
            } else {
                bty
            }
        } else if e.variants.len() > 256 {
            Ty::U16
        } else {
            Ty::U8
        };

        enum NextDisc {
            Value(i128),
            OverflowPending,
            Suppressed,
        }

        let (min_v, max_v) =
            ty_int_bounds(&backing_ty, self.ptr_bits).unwrap_or((0, u8::MAX as i128));
        let mut variants = HashMap::new();
        let mut seen_values: HashMap<i128, SymbolId> = HashMap::new();
        let mut variant_payloads = HashMap::new();
        let mut next_disc = NextDisc::Value(0);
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
            let val = if let Some(explicit_val) = v.value {
                explicit_val
            } else {
                match next_disc {
                    NextDisc::Value(next) => next,
                    NextDisc::OverflowPending => {
                        self.diags.error(
                            "E0041",
                            v.span,
                            format!(
                                "enum variant '{}::{}' discriminant overflows '{}'",
                                self.interner.resolve(e.name),
                                self.interner.resolve(v.name),
                                backing_ty.display()
                            ),
                        );
                        next_disc = NextDisc::Suppressed;
                        if let Some(p_ty_id) = v.payload {
                            let pty = self.resolve_type(p_ty_id);
                            variant_payloads.insert(v.name, pty);
                        }
                        variants.insert(v.name, max_v);
                        continue;
                    }
                    NextDisc::Suppressed => {
                        if let Some(p_ty_id) = v.payload {
                            let pty = self.resolve_type(p_ty_id);
                            variant_payloads.insert(v.name, pty);
                        }
                        variants.insert(v.name, max_v);
                        continue;
                    }
                }
            };
            let in_range = if val < 0 && !backing_ty.is_signed() {
                let msg = if e.backing_ty.is_none() {
                    format!(
                        "negative discriminant {val} on enum variant '{}::{}' requires an explicit signed backing type (default backing type is '{}')",
                        self.interner.resolve(e.name),
                        self.interner.resolve(v.name),
                        backing_ty.display()
                    )
                } else {
                    format!(
                        "negative discriminant {val} on enum variant '{}::{}' is not allowed for unsigned backing type '{}'",
                        self.interner.resolve(e.name),
                        self.interner.resolve(v.name),
                        backing_ty.display()
                    )
                };
                self.diags.error("E0041", v.span, msg);
                false
            } else if val < min_v || val > max_v {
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
                false
            } else {
                true
            };
            if in_range {
                if let Some(&prev_sym) = seen_values.get(&val) {
                    self.diags.error(
                        "E0036",
                        v.span,
                        format!(
                            "duplicate discriminant {val} for variant '{}::{}' (already assigned to '{}::{}')",
                            self.interner.resolve(e.name),
                            self.interner.resolve(v.name),
                            self.interner.resolve(e.name),
                            self.interner.resolve(prev_sym)
                        ),
                    );
                } else {
                    seen_values.insert(val, v.name);
                }
            }
            if let Some(p_ty_id) = v.payload {
                let pty = self.resolve_type(p_ty_id);
                variant_payloads.insert(v.name, pty);
            }
            variants.insert(v.name, val);
            next_disc = if val > max_v {
                NextDisc::Suppressed
            } else {
                match val.checked_add(1) {
                    Some(next) => NextDisc::Value(next),
                    None => NextDisc::OverflowPending,
                }
            };
        }
        self.enums[idx].backing_ty = backing_ty;
        self.enums[idx].is_tagged = is_tagged;
        self.enums[idx].variants = variants;
        self.enums[idx].variant_payloads = variant_payloads;
    }

    fn collect_impl(&mut self, item_idx: usize, mod_id: ModuleId, imp: &ImplDecl) {
        let target = if let Some(sidx) = self.lookup_struct(Some(mod_id), imp.target) {
            ImplTarget::Struct(sidx)
        } else if let Some(eidx) = self.lookup_enum(Some(mod_id), imp.target) {
            ImplTarget::Enum(eidx)
        } else {
            self.diags.error(
                "E0076",
                imp.target_span,
                format!(
                    "'impl' target '{}' is not a struct or enum defined in this module",
                    self.interner.resolve(imp.target)
                ),
            );
            return;
        };
        let target_name = match target {
            ImplTarget::Struct(sidx) => self.interner.resolve(self.structs[sidx].name).to_owned(),
            ImplTarget::Enum(eidx) => self.interner.resolve(self.enums[eidx].name).to_owned(),
        };
        let mut has_generic_method = false;
        self.current_impl_target = Some(target);
        for (m_idx, f) in imp.methods.iter().enumerate() {
            if !f.generic_params.is_empty() {
                has_generic_method = true;
                continue;
            }
            let dup = match target {
                ImplTarget::Struct(sidx) => self.impl_methods.contains_key(&(sidx, f.name)),
                ImplTarget::Enum(eidx) => self.enum_impl_methods.contains_key(&(eidx, f.name)),
            };
            if dup {
                self.diags.error(
                    "E0030",
                    f.name_span,
                    format!(
                        "duplicate method '{}' in 'impl {}'",
                        self.interner.resolve(f.name),
                        target_name
                    ),
                );
                continue;
            }
            let fn_id = self.fn_sigs.len();
            let raw_name = self.interner.resolve(f.name);
            let mut meta = FnEffects::default();
            for attr in &f.attrs {
                match &attr.kind {
                    AttrKind::NoFp => {
                        meta.effects.no_fp = true;
                        meta.explicit_no_fp = true;
                    }
                    AttrKind::IrqSafe => {
                        meta.effects.irq_safe = true;
                        meta.effects.no_fp = true;
                        meta.effects.no_alloc = true;
                        meta.explicit_irq_safe = true;
                        meta.explicit_no_fp = true;
                    }
                    AttrKind::NoAlloc => {
                        meta.effects.no_alloc = true;
                        meta.explicit_no_alloc = true;
                    }
                    AttrKind::Alloc => meta.is_alloc = true,
                    AttrKind::Effect(tags) => {
                        for (t, _) in tags {
                            meta.custom_effects.insert(t.clone());
                        }
                    }
                    AttrKind::Forbid(tags) => {
                        for (t, _) in tags {
                            meta.custom_forbids.insert(t.clone());
                        }
                    }
                    AttrKind::Requires(tags) => {
                        for (t, _) in tags {
                            meta.custom_requires.insert(t.clone());
                            meta.explicit_custom_requires.insert(t.clone());
                        }
                    }
                    AttrKind::Provides(tags) => {
                        for (t, _) in tags {
                            meta.custom_provides.insert(t.clone());
                        }
                    }
                    AttrKind::NoMangle => meta.is_no_mangle = true,
                    AttrKind::Allow(AllowRule::Recursion { max_depth }) => {
                        meta.allow_recursion = true;
                        if let Some(d) = max_depth {
                            meta.recursion_max_depth = Some(*d);
                        }
                    }
                    AttrKind::Allow(AllowRule::IrqRace) => meta.allow_irq_race = true,
                    AttrKind::Section(s) => {
                        if !s.is_empty() {
                            meta.section = Some(s.clone());
                        }
                    }
                    _ => {
                        self.diags.error(
                            "E0014",
                            attr.span,
                            "unsupported attribute on 'impl' method",
                        );
                    }
                }
            }
            if meta.is_alloc && (meta.effects.no_alloc || meta.effects.irq_safe) {
                self.diags.error(
                    "E0303",
                    f.span,
                    format!(
                        "'@alloc' method '{}' cannot also be '@no_alloc' or '@irq_safe'",
                        self.interner.resolve(f.name)
                    ),
                );
            }
            self.validate_custom_effect_meta(&meta, raw_name, f.span);
            let receiver = if let Some(first) = f.params.first() {
                match self.ast.ty(first.ty).kind {
                    TypeKind::SelfVal => MethodReceiver::Value,
                    TypeKind::SelfRef { mutable: false } => MethodReceiver::RefConst,
                    TypeKind::SelfRef { mutable: true } => MethodReceiver::RefMut,
                    _ => MethodReceiver::None,
                }
            } else {
                MethodReceiver::None
            };
            let mut params = Vec::with_capacity(f.params.len());
            for p in &f.params {
                let p_ty = self.resolve_type(p.ty);
                if meta.effects.no_fp && self.ty_contains_float(&p_ty) {
                    self.diags.error(
                        "E0304",
                        p.span,
                        format!(
                            "floating-point parameter type '{}' is forbidden in '@no_fp' / '@irq_safe' method '{}'",
                            p_ty.display(),
                            raw_name
                        ),
                    );
                }
                params.push((p.name, p_ty));
            }
            let ret_ty = f.ret_ty.map(|id| self.resolve_type(id)).unwrap_or(Ty::Unit);
            if meta.effects.no_fp && self.ty_contains_float(&ret_ty) {
                self.diags.error(
                    "E0304",
                    f.name_span,
                    format!(
                        "floating-point return type '{}' is forbidden in '@no_fp' / '@irq_safe' method '{}'",
                        ret_ty.display(),
                        raw_name
                    ),
                );
            }
            let link_name = if meta.is_no_mangle {
                raw_name.to_owned()
            } else if mod_id == ModuleId(0) {
                format!("{target_name}__{raw_name}")
            } else {
                format!("m{}__{target_name}__{raw_name}", mod_id.0)
            };
            match target {
                ImplTarget::Struct(sidx) => {
                    self.impl_methods.insert((sidx, f.name), fn_id);
                }
                ImplTarget::Enum(eidx) => {
                    self.enum_impl_methods.insert((eidx, f.name), fn_id);
                }
            }
            self.item_impl_fn_ids.insert((item_idx, m_idx), fn_id);
            self.method_receivers.insert(fn_id, receiver);
            self.fn_sigs.push(FnSig {
                id: fn_id,
                module: mod_id,
                exported: f.exported,
                name: f.name,
                link_name,
                params,
                ret_ty,
                meta,
                span: f.span,
            });
        }
        if has_generic_method {
            self.generic_impls
                .entry((mod_id, imp.target))
                .or_default()
                .push(item_idx);
        }
        self.current_impl_target = None;
    }

    fn collect_mmio(&mut self, mod_id: ModuleId, m: &MmioDecl) {
        let Some(&block_idx) = self.mmio_by_mod.get(&(mod_id, m.name)) else {
            return;
        };

        let resolved_base = if let Some(base_expr) = m.base_addr {
            match self.eval_const_int(base_expr, &Ty::U64) {
                Some(v) => Some(v as u64),
                None => {
                    self.diags.error(
                        "E0042",
                        self.ast.expr(base_expr).span,
                        "MMIO base address must be a compile-time constant integer expression",
                    );
                    Some(0)
                }
            }
        } else {
            None
        };
        self.mmio_blocks[block_idx].base_addr = resolved_base;

        let mut regs = Vec::new();
        let mut reg_by_name = HashMap::new();
        let mut max_align = 1u64;
        let mut max_end_offset = 0u64;
        // Track (start, end, width_bytes, len, stride, access) for element-accurate overlap checks
        let mut ranges: Vec<(u64, u64, u64, u64, u64, MmioAccess)> = Vec::new();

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

            let Some(reg_offset) = self.eval_const_int(reg.offset, &Ty::U64).map(|v| v as u64)
            else {
                self.diags.error(
                    "E0042",
                    self.ast.expr(reg.offset).span,
                    "MMIO register offset must be a compile-time constant integer expression",
                );
                continue;
            };

            let align = reg.width.bytes();
            max_align = max_align.max(align);

            // Check offset alignment (relative to layout start)
            if reg_offset % align != 0 {
                self.diags.error(
                    "E0106",
                    reg.span,
                    format!(
                        "MMIO register '{}.{}' offset 0x{:x} is not {}-byte aligned",
                        self.interner.resolve(m.name),
                        self.interner.resolve(reg.name),
                        reg_offset,
                        align
                    ),
                );
            }

            let resolved_array = if let Some(arr_expr) = reg.array {
                let Some(arr_len) = self
                    .eval_const_int(arr_expr.len, &Ty::U64)
                    .map(|v| v as u64)
                else {
                    self.diags.error(
                        "E0042",
                        self.ast.expr(arr_expr.len).span,
                        "MMIO register array length must be a compile-time constant integer expression",
                    );
                    continue;
                };
                let arr_stride = if let Some(stride_expr) = arr_expr.stride {
                    match self.eval_const_int(stride_expr, &Ty::U64) {
                        Some(v) => v as u64,
                        None => {
                            self.diags.error(
                                "E0042",
                                self.ast.expr(stride_expr).span,
                                "MMIO register array stride must be a compile-time constant integer expression",
                            );
                            continue;
                        }
                    }
                } else {
                    align
                };
                Some(MmioArraySpec {
                    len: arr_len,
                    stride: arr_stride,
                })
            } else {
                None
            };

            let end_offset = if let Some(arr) = resolved_array {
                if arr.len == 0 {
                    self.diags.error(
                        "E0032",
                        reg.span,
                        "MMIO register array length must be at least 1",
                    );
                    continue;
                }
                if arr.stride < align || arr.stride % align != 0 {
                    self.diags.error(
                        "E0106",
                        reg.span,
                        format!(
                            "MMIO register array '{}.{}' stride 0x{:x} must be >= {align} and {align}-byte aligned",
                            self.interner.resolve(m.name),
                            self.interner.resolve(reg.name),
                            arr.stride
                        ),
                    );
                }
                match (arr.len - 1)
                    .checked_mul(arr.stride)
                    .and_then(|s| s.checked_add(align))
                    .and_then(|s| reg_offset.checked_add(s))
                {
                    Some(e) => e,
                    None => {
                        self.diags.error(
                            "E0105",
                            reg.span,
                            "MMIO register array address range overflows 64-bit address space",
                        );
                        continue;
                    }
                }
            } else {
                match reg_offset.checked_add(align) {
                    Some(e) => e,
                    None => {
                        self.diags.error(
                            "E0105",
                            reg.span,
                            "MMIO register address overflows 64-bit address space",
                        );
                        continue;
                    }
                }
            };
            max_end_offset = max_end_offset.max(end_offset);

            if let Some(base) = resolved_base {
                let Some(addr) = base.checked_add(reg_offset) else {
                    self.diags.error(
                        "E0105",
                        reg.span,
                        "MMIO register address overflows 64-bit address space",
                    );
                    continue;
                };
                if base.checked_add(end_offset).is_none() {
                    self.diags.error(
                        "E0105",
                        reg.span,
                        "MMIO register address range overflows 64-bit address space",
                    );
                    continue;
                }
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
            }

            let is_single = resolved_array.is_none();
            let cur_len = resolved_array.map(|a| a.len).unwrap_or(1);
            let cur_stride = resolved_array.map(|a| a.stride).unwrap_or(align);
            let conflict = ranges.iter().any(|&(ps, pe, pw, plen, pstride, pacc)| {
                let bbox_overlaps = reg_offset < pe && ps < end_offset;
                if !bbox_overlaps {
                    return false;
                }
                let psingle = plen == 1;
                let exact_same_ro_wo = is_single
                    && psingle
                    && ps == reg_offset
                    && pe == end_offset
                    && matches!(
                        (pacc, reg.access),
                        (MmioAccess::Ro, MmioAccess::Wo) | (MmioAccess::Wo, MmioAccess::Ro)
                    );
                if exact_same_ro_wo {
                    return false;
                }
                // Check true element-level overlap for sparse strided register arrays
                let sparse_a = cur_len > 1 && cur_stride > align;
                let sparse_b = plen > 1 && pstride > pw;
                if sparse_a || sparse_b {
                    if cur_stride == pstride && cur_stride > 0 {
                        let d =
                            (reg_offset as i128 - ps as i128).rem_euclid(cur_stride as i128) as u64;
                        let hit = d < pw || (cur_stride - d) < align;
                        return hit;
                    }
                    // General fallback: check concrete elements against the other array
                    let (a_s, a_w, a_n, a_st, b_s, b_w, b_n, b_st) = if cur_len <= plen {
                        (
                            reg_offset, align, cur_len, cur_stride, ps, pw, plen, pstride,
                        )
                    } else {
                        (
                            ps, pw, plen, pstride, reg_offset, align, cur_len, cur_stride,
                        )
                    };
                    if a_n <= 4096 {
                        for k in 0..a_n {
                            let es = a_s + k * a_st;
                            let ee = es + a_w;
                            if ee <= b_s {
                                continue;
                            }
                            let idx = (es.saturating_sub(b_s)) / b_st.max(1);
                            for j in idx..=(idx + 1).min(b_n.saturating_sub(1)) {
                                let bs = b_s + j * b_st;
                                let be = bs + b_w;
                                if es < be && bs < ee {
                                    return true;
                                }
                            }
                        }
                        return false;
                    }
                }
                true
            });
            if conflict {
                self.diags.error(
                    "E0107",
                    reg.span,
                    format!(
                        "overlapping register offset 0x{:x} in '{}' with incompatible access mode '{}'",
                        reg_offset,
                        self.interner.resolve(m.name),
                        reg.access.as_str()
                    ),
                );
            }
            ranges.push((
                reg_offset, end_offset, align, cur_len, cur_stride, reg.access,
            ));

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
                offset: reg_offset,
                array: resolved_array,
                bitfields,
            });
        }

        self.mmio_blocks[block_idx].max_align = max_align;
        self.mmio_blocks[block_idx].max_end_offset = max_end_offset;
        self.mmio_blocks[block_idx].regs = regs;
        self.mmio_blocks[block_idx].reg_by_name = reg_by_name;
    }

    fn collect_const(&mut self, mod_id: ModuleId, c: &ConstDecl) {
        let ty = self.resolve_type(c.ty);
        if let Ty::MmioHandle(block_idx) = ty {
            if let Some(addr) = self.eval_const_mmio_at(c.init, block_idx) {
                self.consts_by_mod
                    .insert((mod_id, c.name), (ty, addr as u128));
            }
            return;
        }
        if !ty.is_int() {
            self.diags.error(
                "E0040",
                c.span,
                "'const' declarations support integer and MMIO handle types",
            );
            return;
        }
        match self.eval_const_int(c.init, &ty) {
            Some(val) => {
                self.consts_by_mod.insert((mod_id, c.name), (ty, val));
            }
            None => {
                self.diags.error(
                    "E0042",
                    self.ast.expr(c.init).span,
                    "'const' initializer must be a compile-time constant integer expression",
                );
            }
        }
    }

    fn eval_const_mmio_at(&mut self, init: ExprId, expected_block: usize) -> Option<u64> {
        let node = self.ast.expr(init);
        let span = node.span;
        let ExprKind::MmioAt {
            ns,
            name,
            name_span,
            addr,
        } = &node.kind
        else {
            self.diags.error(
                "E0042",
                span,
                "MMIO handle initializer must use '<MmioType> @ <addr>' (e.g. 'Uart @ 0x1000_0000')",
            );
            return None;
        };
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
                    return None;
                }
            },
            None => None,
        };
        let Some(found_idx) = self.lookup_mmio_checked(target_mod, *name, *name_span) else {
            self.diags.error(
                "E0117",
                *name_span,
                format!("unknown MMIO type '{}'", self.interner.resolve(*name)),
            );
            return None;
        };
        if self.mmio_blocks[found_idx].base_addr.is_some() {
            self.diags.error(
                "E0116",
                *name_span,
                format!(
                    "'{}' is a singleton MMIO block, not a reusable MMIO type",
                    self.interner.resolve(*name)
                ),
            );
            return None;
        }
        if found_idx != expected_block {
            self.diags.error(
                "E0073",
                span,
                format!(
                    "type mismatch: expected '{}', found '{}'",
                    self.interner.resolve(self.mmio_blocks[expected_block].name),
                    self.interner.resolve(self.mmio_blocks[found_idx].name)
                ),
            );
            return None;
        }
        let Some(base) = self.eval_const_int(*addr, &Ty::Usize) else {
            self.diags.error(
                "E0042",
                self.ast.expr(*addr).span,
                "MMIO 'const' base address must be a compile-time constant integer",
            );
            return None;
        };
        let base_u64 = base as u64;
        let max_align = self.mmio_blocks[found_idx].max_align;
        let max_end = self.mmio_blocks[found_idx].max_end_offset;
        if !base_u64.is_multiple_of(max_align) {
            self.diags.error(
                "E0106",
                span,
                format!(
                    "MMIO base address 0x{base_u64:x} for '{}' is not {max_align}-byte aligned",
                    self.interner.resolve(*name)
                ),
            );
        }
        if base_u64.checked_add(max_end).is_none() {
            self.diags.error(
                "E0105",
                span,
                "MMIO instance address range overflows 64-bit address space",
            );
        }
        Some(base_u64)
    }

    fn collect_static(&mut self, mod_id: ModuleId, s: &StaticDecl) {
        if self.static_by_mod.contains_key(&(mod_id, s.name)) {
            self.diags.error(
                "E0037",
                s.name_span,
                format!("duplicate static '{}'", self.interner.resolve(s.name)),
            );
            return;
        }

        let mut section = None;
        let mut align = None;
        let mut is_no_mangle = false;
        let mut allow_irq_race = false;
        let mut per_core = false;
        for attr in &s.attrs {
            match &attr.kind {
                AttrKind::Section(sec) => {
                    if sec.is_empty() {
                        self.diags
                            .error("E0304", attr.span, "section name cannot be empty");
                    } else {
                        section = Some(sec.clone());
                    }
                }
                AttrKind::Align(al) => {
                    align = Some(align.map_or(*al, |prev: u64| prev.max(*al)));
                }
                AttrKind::NoMangle => is_no_mangle = true,
                AttrKind::PerCore => per_core = true,
                AttrKind::Allow(AllowRule::IrqRace) => allow_irq_race = true,
                _ => {
                    self.diags.error(
                        "E0014",
                        attr.span,
                        "only '@section(...)', '@align(N)', '@per_core', '@no_mangle', and '@allow(irq_race)' attributes are supported on 'static' declarations",
                    );
                }
            }
        }
        if per_core && section.is_none() {
            section = Some(".percpu".to_owned());
        }

        let ty = self.resolve_type(s.ty);
        if ty == Ty::Error {
            return;
        }
        if s.mutable && matches!(ty, Ty::Atomic(_)) {
            self.diags.push(
                Diagnostic::error(
                    "E0606",
                    s.span,
                    format!(
                        "atomic static '{}' cannot be declared 'static mut'",
                        self.interner.resolve(s.name)
                    ),
                )
                .with_note("atomic types use interior mutability; declare with 'static' instead"),
            );
            return;
        }
        if matches!(ty, Ty::Unit | Ty::Never) {
            self.diags.error(
                "E0043",
                s.span,
                format!("'static' cannot have type '{}'", ty.display()),
            );
            return;
        }
        if self.is_linear_ty(&ty) {
            self.diags.push(
                Diagnostic::error(
                    "E0702",
                    s.span,
                    format!(
                        "linear type '{}' cannot be stored in a 'static' global",
                        self.display_ty_named(&ty)
                    ),
                )
                .with_note("linear handles must be owned on the stack and consumed once"),
            );
            return;
        }

        let init = if let Some(init_expr) = s.init {
            let Some(cv) = self.eval_const_value(init_expr, &ty) else {
                return;
            };
            Some(cv)
        } else {
            None
        };

        let id = self.statics.len();
        let raw_name = self.interner.resolve(s.name);
        let link_name = if s.is_extern || mod_id == ModuleId(0) || is_no_mangle {
            raw_name.to_owned()
        } else {
            format!("m{}__{raw_name}", mod_id.0)
        };
        self.static_by_mod.insert((mod_id, s.name), id);
        self.statics.push(ResolvedStatic {
            id,
            module: mod_id,
            exported: s.exported,
            name: s.name,
            link_name,
            is_extern: s.is_extern,
            mutable: s.mutable,
            per_core,
            allow_irq_race,
            ty,
            init,
            section,
            align,
            is_no_mangle,
            span: s.span,
        });
    }

    fn eval_const_int(&mut self, id: ExprId, expected: &Ty) -> Option<u128> {
        self.eval_const_int_inner(id, expected, true)
    }

    fn try_eval_const_int(&mut self, id: ExprId, expected: &Ty) -> Option<u128> {
        self.eval_const_int_inner(id, expected, false)
    }

    fn eval_const_int_inner(&mut self, id: ExprId, expected: &Ty, emit_diag: bool) -> Option<u128> {
        let node = self.ast.expr(id);
        let span = node.span;
        let bits = expected.int_bits_for(self.ptr_bits).unwrap_or(64);
        let mask = if bits == 64 {
            u64::MAX as u128
        } else {
            (1u128 << bits) - 1
        };
        match &node.kind {
            ExprKind::IntLit(v) => {
                if !self.int_fits(*v, expected) {
                    if emit_diag {
                        self.diags.error(
                            "E0041",
                            span,
                            format!(
                                "constant value {v} does not fit in type '{}'",
                                expected.display()
                            ),
                        );
                    }
                    return None;
                }
                Some(*v)
            }
            ExprKind::Unary {
                op: UnaryOp::Neg,
                expr,
            } => {
                if let ExprKind::IntLit(val) = self.ast.expr(*expr).kind {
                    let max_neg = 1u128 << (bits - 1);
                    if expected.is_signed() && val > max_neg {
                        if emit_diag {
                            self.diags.error(
                                "E0041",
                                span,
                                format!(
                                    "constant value -{val} does not fit in type '{}'",
                                    expected.display()
                                ),
                            );
                        }
                        return None;
                    }
                    return Some(0u128.wrapping_sub(val) & mask);
                }
                let inner = self.eval_const_int_inner(*expr, expected, emit_diag)?;
                if expected.is_signed() {
                    let s = raw_bits_to_i128(inner, bits);
                    let min_s = -(1i128 << (bits - 1));
                    if s == min_s {
                        return None;
                    }
                    return Some(((-s) as u128) & mask);
                }
                Some(0u128.wrapping_sub(inner) & mask)
            }
            ExprKind::Unary {
                op: UnaryOp::BitNot,
                expr,
            } => {
                let inner = self.eval_const_int_inner(*expr, expected, emit_diag)?;
                Some((!inner) & mask)
            }
            ExprKind::Ident(sym) => {
                if let Some(&v) = self.active_const_params.get(sym) {
                    Some(v as u128 & mask)
                } else if emit_diag {
                    self.lookup_const_checked(None, *sym, span).map(|(_, v)| v)
                } else {
                    self.lookup_const(None, *sym).map(|(_, v)| v)
                }
            }
            ExprKind::Field {
                base,
                field,
                field_span,
            } => {
                if let ExprKind::Ident(ns) = self.ast.expr(*base).kind
                    && let Some(target_mod) = self.resolve_ns_alias(ns)
                {
                    return if emit_diag {
                        self.lookup_const_checked(Some(target_mod), *field, *field_span)
                            .map(|(_, v)| v)
                    } else {
                        self.lookup_const(Some(target_mod), *field).map(|(_, v)| v)
                    };
                }
                None
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let l = self.eval_const_int_inner(*lhs, expected, emit_diag)?;
                let r = self.eval_const_int_inner(*rhs, expected, emit_diag)?;
                if expected.is_signed() {
                    let ls = raw_bits_to_i128(l, bits);
                    let rs = raw_bits_to_i128(r, bits);
                    let min_s = -(1i128 << (bits - 1));
                    let max_s = (1i128 << (bits - 1)) - 1;
                    let res_u = match op {
                        BinaryOp::Add => {
                            let v = ls.checked_add(rs)?;
                            if v < min_s || v > max_s {
                                return None;
                            }
                            (v as u128) & mask
                        }
                        BinaryOp::Sub => {
                            let v = ls.checked_sub(rs)?;
                            if v < min_s || v > max_s {
                                return None;
                            }
                            (v as u128) & mask
                        }
                        BinaryOp::Mul => {
                            let v = ls.checked_mul(rs)?;
                            if v < min_s || v > max_s {
                                return None;
                            }
                            (v as u128) & mask
                        }
                        BinaryOp::WrapAdd => (ls.wrapping_add(rs) as u128) & mask,
                        BinaryOp::WrapSub => (ls.wrapping_sub(rs) as u128) & mask,
                        BinaryOp::WrapMul => (ls.wrapping_mul(rs) as u128) & mask,
                        BinaryOp::SatAdd => {
                            (ls.saturating_add(rs).clamp(min_s, max_s) as u128) & mask
                        }
                        BinaryOp::SatSub => {
                            (ls.saturating_sub(rs).clamp(min_s, max_s) as u128) & mask
                        }
                        BinaryOp::SatMul => {
                            (ls.saturating_mul(rs).clamp(min_s, max_s) as u128) & mask
                        }
                        BinaryOp::Div => {
                            if rs == 0 || (ls == min_s && rs == -1) {
                                return None;
                            }
                            ((ls / rs) as u128) & mask
                        }
                        BinaryOp::Rem => {
                            if rs == 0 || (ls == min_s && rs == -1) {
                                return None;
                            }
                            ((ls % rs) as u128) & mask
                        }
                        BinaryOp::BitAnd => (l & r) & mask,
                        BinaryOp::BitOr => (l | r) & mask,
                        BinaryOp::BitXor => (l ^ r) & mask,
                        BinaryOp::Shl => {
                            if r >= bits as u128 {
                                return None;
                            }
                            l.wrapping_shl(r as u32) & mask
                        }
                        BinaryOp::Shr => {
                            if r >= bits as u128 {
                                return None;
                            }
                            ((ls >> (r as u32)) as u128) & mask
                        }
                        _ => return None,
                    };
                    return Some(res_u);
                }
                let res = match op {
                    BinaryOp::Add => l.checked_add(r).filter(|&v| v <= mask)?,
                    BinaryOp::Sub => l.checked_sub(r)?,
                    BinaryOp::Mul => l.checked_mul(r).filter(|&v| v <= mask)?,
                    BinaryOp::WrapAdd => l.wrapping_add(r),
                    BinaryOp::WrapSub => l.wrapping_sub(r),
                    BinaryOp::WrapMul => l.wrapping_mul(r),
                    BinaryOp::SatAdd => l.saturating_add(r).min(mask),
                    BinaryOp::SatSub => l.saturating_sub(r),
                    BinaryOp::SatMul => l.saturating_mul(r).min(mask),
                    BinaryOp::Div => l.checked_div(r)?,
                    BinaryOp::Rem => l.checked_rem(r)?,
                    BinaryOp::BitAnd => l & r,
                    BinaryOp::BitOr => l | r,
                    BinaryOp::BitXor => l ^ r,
                    BinaryOp::Shl => {
                        if r >= bits as u128 {
                            return None;
                        }
                        l.wrapping_shl(r as u32)
                    }
                    BinaryOp::Shr => {
                        if r >= bits as u128 {
                            return None;
                        }
                        l.wrapping_shr(r as u32)
                    }
                    _ => return None,
                };
                Some(res & mask)
            }
            ExprKind::SizeOf(ty_id) => {
                let ty = self.resolve_type(*ty_id);
                let (sz, _) = self.layout_of(&ty, span);
                Some(sz as u128 & mask)
            }
            ExprKind::AlignOf(ty_id) => {
                let ty = self.resolve_type(*ty_id);
                let (_, al) = self.layout_of(&ty, span);
                Some(al as u128 & mask)
            }
            ExprKind::OffsetOf {
                ty: ty_id,
                field,
                field_span,
            } => {
                let ty = self.resolve_type(*ty_id);
                let Ty::Struct(sidx) = ty else {
                    if emit_diag && ty != Ty::Error {
                        self.diags.error(
                            "E0063",
                            span,
                            format!(
                                "'offset_of' requires a struct type, found '{}'",
                                ty.display()
                            ),
                        );
                    }
                    return None;
                };
                let Some(&fidx) = self.structs[sidx].field_index.get(field) else {
                    if emit_diag {
                        self.diags.error(
                            "E0063",
                            *field_span,
                            format!(
                                "struct '{}' has no field '{}'",
                                self.interner.resolve(self.structs[sidx].name),
                                self.interner.resolve(*field)
                            ),
                        );
                    }
                    return None;
                };
                if emit_diag {
                    self.check_struct_field_vis(sidx, fidx, *field_span);
                }
                let off = self.field_offset_of(sidx, fidx, span);
                Some(off as u128 & mask)
            }
            ExprKind::Cast { expr, .. } => self.eval_const_int_inner(*expr, expected, emit_diag),
            _ => None,
        }
    }

    fn eval_const_bool(&mut self, id: ExprId) -> Option<bool> {
        let node = self.ast.expr(id);
        match &node.kind {
            ExprKind::BoolLit(b) => Some(*b),
            ExprKind::Unary {
                op: UnaryOp::Not,
                expr,
            } => Some(!self.eval_const_bool(*expr)?),
            ExprKind::Binary { op, lhs, rhs } => match op {
                BinaryOp::And => Some(self.eval_const_bool(*lhs)? && self.eval_const_bool(*rhs)?),
                BinaryOp::Or => Some(self.eval_const_bool(*lhs)? || self.eval_const_bool(*rhs)?),
                BinaryOp::Eq | BinaryOp::Ne => {
                    if let (Some(lb), Some(rb)) =
                        (self.eval_const_bool(*lhs), self.eval_const_bool(*rhs))
                    {
                        return Some(if *op == BinaryOp::Eq {
                            lb == rb
                        } else {
                            lb != rb
                        });
                    }
                    let l = self.try_eval_const_int(*lhs, &Ty::Usize)?;
                    let r = self.try_eval_const_int(*rhs, &Ty::Usize)?;
                    Some(if *op == BinaryOp::Eq { l == r } else { l != r })
                }
                BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                    let l = self.try_eval_const_int(*lhs, &Ty::Usize)?;
                    let r = self.try_eval_const_int(*rhs, &Ty::Usize)?;
                    Some(match op {
                        BinaryOp::Lt => l < r,
                        BinaryOp::Le => l <= r,
                        BinaryOp::Gt => l > r,
                        BinaryOp::Ge => l >= r,
                        _ => unreachable!(),
                    })
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn check_static_assert(&mut self, cond: ExprId, message: Option<&str>, span: Span) {
        match self.eval_const_bool(cond) {
            Some(true) => {}
            Some(false) => {
                let msg = match message {
                    Some(m) => format!("static assertion failed: {m}"),
                    None => "static assertion failed".to_owned(),
                };
                self.diags.error("E0504", span, msg);
            }
            None => {
                self.diags.error(
                    "E0042",
                    self.ast.expr(cond).span,
                    "'static_assert' condition must be a compile-time constant boolean expression",
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_const_struct_ctor(
        &mut self,
        struct_idx: usize,
        ns: Option<(SymbolId, Span)>,
        base: SymbolId,
        base_span: Span,
        base_generic_args: &[GenericArg],
        member: SymbolId,
        member_span: Span,
        args: &[ExprId],
        span: Span,
    ) -> Option<ConstValue> {
        let target_mod = match ns {
            Some((ns_sym, ns_span)) => match self.resolve_ns_alias(ns_sym) {
                Some(m) => Some(m),
                None => {
                    self.diags.error(
                        "E0081",
                        ns_span,
                        format!(
                            "unknown import namespace '{}'",
                            self.interner.resolve(ns_sym)
                        ),
                    );
                    return None;
                }
            },
            None => None,
        };
        let resolved_idx = if !base_generic_args.is_empty() {
            let tmpl = self.lookup_generic_struct_checked(target_mod, base, base_span)?;
            self.instantiate_struct_from_ast_args(tmpl, base_generic_args, span)?
        } else if let Some(idx) = self.lookup_struct(target_mod, base) {
            idx
        } else if let Some(tmpl) = self.lookup_generic_struct_checked(target_mod, base, base_span)
            && self
                .mono_struct_origin
                .get(&struct_idx)
                .is_some_and(|(t, _)| *t == tmpl)
        {
            struct_idx
        } else {
            self.lookup_struct_checked(target_mod, base, base_span)?
        };
        if resolved_idx != struct_idx {
            self.diags.error(
                "E0073",
                span,
                format!(
                    "type mismatch: expected '{}', found '{}'",
                    Ty::Struct(struct_idx).display(),
                    Ty::Struct(resolved_idx).display()
                ),
            );
            return None;
        }

        // Locate matching `impl` method (concrete or generic template)
        struct ConstCtor {
            method_mod: ModuleId,
            decl: FnDecl,
            tparams: Vec<(SymbolId, Ty)>,
            cparams: Vec<(SymbolId, u64)>,
        }
        let st_mod = self.structs[struct_idx].module;
        let st_name = self.structs[struct_idx].name;
        let mut found_method: Option<ConstCtor> = None;

        if let Some((tmpl_idx, mono_args)) = self.mono_struct_origin.get(&struct_idx).cloned()
            && let Item::Struct(s_tmpl) = &self.ast.items[tmpl_idx]
        {
            let tmpl_name = s_tmpl.name;
            let tmpl_mod = self.item_mod(tmpl_idx);
            let impl_indices = self
                .generic_impls
                .get(&(tmpl_mod, tmpl_name))
                .cloned()
                .unwrap_or_default();
            for imp_idx in impl_indices {
                let imp_mod = self.item_mod(imp_idx);
                if let Item::Impl(imp) = &self.ast.items[imp_idx]
                    && let Some(m) = imp.methods.iter().find(|m| m.name == member)
                {
                    let mut tparams = Vec::new();
                    let mut cparams = Vec::new();
                    for (gp, arg) in imp.generic_params.iter().zip(mono_args.iter()) {
                        match arg {
                            MonoArg::Ty(t) => tparams.push((gp.name, t.clone())),
                            MonoArg::Const(v) => cparams.push((gp.name, *v)),
                        }
                    }
                    found_method = Some(ConstCtor {
                        method_mod: imp_mod,
                        decl: m.clone(),
                        tparams,
                        cparams,
                    });
                    break;
                }
            }
        }
        if found_method.is_none() {
            for (item_idx, item) in self.ast.items.iter().enumerate() {
                if self.item_mod(item_idx) == st_mod
                    && let Item::Impl(imp) = item
                    && imp.target == st_name
                    && imp.generic_params.is_empty()
                    && let Some(m) = imp.methods.iter().find(|m| m.name == member)
                {
                    found_method = Some(ConstCtor {
                        method_mod: st_mod,
                        decl: m.clone(),
                        tparams: Vec::new(),
                        cparams: Vec::new(),
                    });
                    break;
                }
            }
        }

        let Some(ConstCtor {
            method_mod,
            decl: method_decl,
            tparams,
            cparams,
        }) = found_method
        else {
            self.diags.error(
                "E0065",
                member_span,
                format!(
                    "struct '{}' has no associated function '{}'",
                    self.interner.resolve(st_name),
                    self.interner.resolve(member)
                ),
            );
            return None;
        };
        if !method_decl.exported && method_mod != self.current_mod {
            self.diags.error(
                "E0085",
                member_span,
                format!(
                    "associated function '{}::{}' is private to module '{}'",
                    self.interner.resolve(st_name),
                    self.interner.resolve(member),
                    self.ast.module_names[method_mod.0 as usize]
                ),
            );
            return None;
        }
        if !method_decl.is_const {
            self.diags.error(
                "E0042",
                member_span,
                format!(
                    "'{}::{}' is not a 'const fn' and cannot be called in a static initializer",
                    self.interner.resolve(st_name),
                    self.interner.resolve(member)
                ),
            );
            return None;
        }
        for attr in &method_decl.attrs {
            if let AttrKind::Requires(tags) = &attr.kind {
                for (r, _) in tags {
                    self.diags.error(
                        "E0713",
                        member_span,
                        format!(
                            "static initializer cannot call '{}::{}' without required effect '{r}'",
                            self.interner.resolve(st_name),
                            self.interner.resolve(member)
                        ),
                    );
                }
                return None;
            }
        }
        if args.len() != method_decl.params.len() {
            self.diags.error(
                "E0066",
                span,
                format!(
                    "'{}::{}' expects {} argument(s), found {}",
                    self.interner.resolve(st_name),
                    self.interner.resolve(member),
                    method_decl.params.len(),
                    args.len()
                ),
            );
            return None;
        }

        // Resolve parameter types in the method's module + generic parameter environment
        let prev_mod = self.current_mod;
        let prev_impl = self.current_impl_target;
        let prev_ty = std::mem::take(&mut self.active_type_params);
        let prev_const = std::mem::take(&mut self.active_const_params);
        self.current_mod = method_mod;
        self.current_impl_target = Some(ImplTarget::Struct(struct_idx));
        for (k, v) in &tparams {
            self.active_type_params.insert(*k, v.clone());
        }
        for (k, v) in &cparams {
            self.active_const_params.insert(*k, *v);
        }
        let param_tys: Vec<(SymbolId, Ty)> = method_decl
            .params
            .iter()
            .map(|p| (p.name, self.resolve_type(p.ty)))
            .collect();

        // Evaluate call arguments in the CALLER's module & environment
        let saved_t = std::mem::replace(&mut self.active_type_params, prev_ty);
        let saved_c = std::mem::replace(&mut self.active_const_params, prev_const);
        self.current_mod = prev_mod;
        self.current_impl_target = prev_impl;

        let mut new_env: HashMap<SymbolId, ConstValue> = HashMap::new();
        for ((pname, pty), &arg_expr) in param_tys.iter().zip(args.iter()) {
            let cv = self.eval_const_value(arg_expr, pty)?;
            new_env.insert(*pname, cv);
        }

        // Now evaluate the `const fn` body inside the method's module
        let prev_env = std::mem::replace(&mut self.const_env, new_env);
        let prev_ty2 = std::mem::replace(&mut self.active_type_params, saved_t);
        let prev_const2 = std::mem::replace(&mut self.active_const_params, saved_c);
        self.current_mod = method_mod;
        self.current_impl_target = Some(ImplTarget::Struct(struct_idx));

        let mut result: Option<ConstValue> = None;
        for &sid in &method_decl.body {
            match self.ast.stmt(sid).kind.clone() {
                StmtKind::StaticAssert { cond, message } => {
                    self.check_static_assert(cond, message.as_deref(), self.ast.stmt(sid).span);
                }
                StmtKind::Let { name, ty, init, .. } => {
                    let Some(ty_id) = ty else {
                        self.diags.error(
                            "E0042",
                            self.ast.stmt(sid).span,
                            "'let' binding inside 'const fn' requires an explicit type annotation",
                        );
                        break;
                    };
                    let l_ty = self.resolve_type(ty_id);
                    let Some(cv) = self.eval_const_value(init, &l_ty) else {
                        break;
                    };
                    self.const_env.insert(name, cv);
                }
                StmtKind::Return(Some(ret_expr)) => {
                    result = self.eval_const_value(ret_expr, &Ty::Struct(struct_idx));
                    break;
                }
                _ => {
                    self.diags.error(
                        "E0042",
                        self.ast.stmt(sid).span,
                        "unsupported statement in 'const fn' static initializer (supported: 'static_assert', typed 'let', 'return')",
                    );
                    break;
                }
            }
        }

        self.const_env = prev_env;
        self.active_type_params = prev_ty2;
        self.active_const_params = prev_const2;
        self.current_mod = prev_mod;
        self.current_impl_target = prev_impl;
        result
    }

    fn eval_const_value(&mut self, id: ExprId, expected: &Ty) -> Option<ConstValue> {
        let node = self.ast.expr(id);
        let span = node.span;
        if let ExprKind::Ident(sym) = node.kind
            && let Some(cv) = self.const_env.get(&sym).cloned()
        {
            return Some(cv);
        }
        match expected {
            t if t.is_int() && *t != Ty::IntLit => match self.eval_const_int(id, t) {
                Some(v) => Some(ConstValue::Int(v, t.clone())),
                None => {
                    self.diags.error(
                        "E0042",
                        span,
                        format!(
                            "static initializer must be a compile-time constant of type '{}'",
                            t.display()
                        ),
                    );
                    None
                }
            },
            Ty::Atomic(ak) => self.eval_const_value(id, &ak.inner_ty()),
            Ty::MmioHandle(block_idx) => self
                .eval_const_mmio_at(id, *block_idx)
                .map(|addr| ConstValue::Int(addr as u128, Ty::MmioHandle(*block_idx))),
            Ty::F32 | Ty::F64 => {
                self.check_fp_allowed(expected, span);
                match &node.kind {
                    ExprKind::FloatLit(v) => Some(ConstValue::Float(*v, expected.clone())),
                    ExprKind::Unary {
                        op: UnaryOp::Neg,
                        expr,
                    } => {
                        if let ExprKind::FloatLit(v) = self.ast.expr(*expr).kind {
                            Some(ConstValue::Float(-v, expected.clone()))
                        } else {
                            self.diags.error(
                                "E0042",
                                span,
                                format!(
                                    "static initializer must be a compile-time constant of type '{}'",
                                    expected.display()
                                ),
                            );
                            None
                        }
                    }
                    _ => {
                        self.diags.error(
                            "E0042",
                            span,
                            format!(
                                "static initializer must be a compile-time constant of type '{}'",
                                expected.display()
                            ),
                        );
                        None
                    }
                }
            }
            Ty::Bool => {
                if let ExprKind::BoolLit(b) = node.kind {
                    Some(ConstValue::Bool(b))
                } else {
                    self.diags.error(
                        "E0042",
                        span,
                        "static 'bool' initializer must be 'true' or 'false'",
                    );
                    None
                }
            }
            Ty::Enum(enum_idx) => {
                if let ExprKind::Path {
                    ns,
                    base,
                    base_span,
                    base_generic_args,
                    member,
                    member_span,
                } = &node.kind
                {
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
                                return None;
                            }
                        },
                        None => None,
                    };
                    let found_idx = if !base_generic_args.is_empty() {
                        let Some(tmpl) =
                            self.lookup_generic_enum_checked(target_mod, *base, *base_span)
                        else {
                            self.diags.error(
                                "E0074",
                                *base_span,
                                format!("unknown enum '{}'", self.interner.resolve(*base)),
                            );
                            return None;
                        };
                        self.instantiate_enum_from_ast_args(tmpl, base_generic_args, span)?
                    } else if let Some(idx) = self.lookup_enum(target_mod, *base) {
                        idx
                    } else if let Some(tmpl) =
                        self.lookup_generic_enum_checked(target_mod, *base, *base_span)
                        && self
                            .mono_enum_origin
                            .get(enum_idx)
                            .is_some_and(|(t, _)| *t == tmpl)
                    {
                        *enum_idx
                    } else if let Some(idx) =
                        self.lookup_enum_checked(target_mod, *base, *base_span)
                    {
                        idx
                    } else {
                        self.diags.error(
                            "E0074",
                            *base_span,
                            format!("unknown enum '{}'", self.interner.resolve(*base)),
                        );
                        return None;
                    };
                    if found_idx != *enum_idx {
                        self.diags.error(
                            "E0073",
                            span,
                            format!(
                                "type mismatch: expected '{}', found '{}'",
                                expected.display(),
                                Ty::Enum(found_idx).display()
                            ),
                        );
                        return None;
                    }
                    let en = &self.enums[found_idx];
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
                        return None;
                    };
                    let raw = i128_to_raw_bits(val, &en.backing_ty, self.ptr_bits);
                    Some(ConstValue::Int(raw, Ty::Enum(found_idx)))
                } else {
                    self.diags.error(
                        "E0042",
                        span,
                        "static enum initializer must be an enum variant",
                    );
                    None
                }
            }
            Ty::Slice {
                mutable,
                volatile,
                elem,
            } if !*mutable && !*volatile && **elem == Ty::U8 => {
                if let ExprKind::StrLit(bytes) = &node.kind {
                    Some(ConstValue::Str(bytes.clone()))
                } else {
                    self.diags.error(
                        "E0042",
                        span,
                        "static '[]const u8' initializer must be a string literal",
                    );
                    None
                }
            }
            Ty::MaybeUninit(inner) => {
                if let ExprKind::PathCall {
                    ns: None,
                    base,
                    base_generic_args,
                    member,
                    args,
                    ..
                } = &node.kind
                    && self.interner.resolve(*base) == "MaybeUninit"
                    && matches!(self.interner.resolve(*member), "uninit" | "zeroed")
                    && args.is_empty()
                {
                    if !base_generic_args.is_empty() {
                        if base_generic_args.len() != 1 {
                            self.diags.error(
                                "E0039",
                                span,
                                "MaybeUninit expects exactly 1 type argument",
                            );
                            return None;
                        }
                        if let GenericArg::Type(tid) = base_generic_args[0] {
                            let explicit_inner = self.resolve_type(tid);
                            if explicit_inner != **inner && explicit_inner != Ty::Error {
                                self.diags.error(
                                    "E0073",
                                    span,
                                    format!(
                                        "type mismatch: expected 'MaybeUninit<{}>', found 'MaybeUninit<{}>'",
                                        inner.display(),
                                        explicit_inner.display()
                                    ),
                                );
                                return None;
                            }
                        }
                    }
                    return Some(ConstValue::Zero);
                }
                self.diags.error(
                    "E0042",
                    span,
                    "static 'MaybeUninit<T>' initializer must be 'MaybeUninit::uninit()' or 'MaybeUninit::zeroed()'",
                );
                None
            }
            Ty::FnPtr { .. } => {
                let fid_opt = match &node.kind {
                    ExprKind::Ident(sym) => self.lookup_fn_checked(None, *sym, span),
                    ExprKind::Field {
                        base,
                        field,
                        field_span,
                    } => {
                        if let ExprKind::Ident(ns_sym) = self.ast.expr(*base).kind
                            && let Some(target_mod) = self.resolve_ns_alias(ns_sym)
                        {
                            self.lookup_fn_checked(Some(target_mod), *field, *field_span)
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                let Some(fid) = fid_opt else {
                    self.diags.error(
                        "E0042",
                        span,
                        format!(
                            "static initializer for '{}' must be a function name",
                            expected.display()
                        ),
                    );
                    return None;
                };
                let actual = self.build_fn_value_ty(fid, Some(expected), span);
                self.expect_assignable(expected, &actual, span);
                Some(ConstValue::FnPtr(fid))
            }
            Ty::Struct(struct_idx) => {
                if let ExprKind::PathCall {
                    ns,
                    base,
                    base_span,
                    base_generic_args,
                    member,
                    member_span,
                    args,
                    ..
                } = &node.kind
                {
                    return self.eval_const_struct_ctor(
                        *struct_idx,
                        *ns,
                        *base,
                        *base_span,
                        base_generic_args,
                        *member,
                        *member_span,
                        args,
                        span,
                    );
                }
                let ExprKind::StructLit {
                    ns,
                    name,
                    name_span,
                    generic_args,
                    fields,
                } = &node.kind
                else {
                    self.diags.error(
                        "E0042",
                        span,
                        "static struct initializer must be a struct literal or 'const fn' constructor call",
                    );
                    return None;
                };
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
                            return None;
                        }
                    },
                    None => None,
                };
                let found_idx = if !generic_args.is_empty() {
                    let Some(tmpl) =
                        self.lookup_generic_struct_checked(target_mod, *name, *name_span)
                    else {
                        self.diags.error(
                            "E0076",
                            *name_span,
                            format!("unknown struct '{}'", self.interner.resolve(*name)),
                        );
                        return None;
                    };
                    self.instantiate_struct_from_ast_args(tmpl, generic_args, span)?
                } else if let Some(idx) = self.lookup_struct(target_mod, *name) {
                    idx
                } else if let Some(tmpl) =
                    self.lookup_generic_struct_checked(target_mod, *name, *name_span)
                    && self
                        .mono_struct_origin
                        .get(struct_idx)
                        .is_some_and(|(t, _)| *t == tmpl)
                {
                    *struct_idx
                } else if let Some(idx) = self.lookup_struct_checked(target_mod, *name, *name_span)
                {
                    idx
                } else {
                    self.diags.error(
                        "E0076",
                        *name_span,
                        format!("unknown struct '{}'", self.interner.resolve(*name)),
                    );
                    return None;
                };
                self.check_struct_lit_vis(found_idx, *name_span);
                if found_idx != *struct_idx {
                    self.diags.error(
                        "E0073",
                        span,
                        format!(
                            "type mismatch: expected '{}', found '{}'",
                            expected.display(),
                            Ty::Struct(found_idx).display()
                        ),
                    );
                    return None;
                }
                if let Some(bw) = self.structs[found_idx].bitfield_width {
                    let reg_ty = Ty::from_reg_width(bw);
                    let width_mask = if bw.bits() == 64 {
                        u64::MAX as u128
                    } else {
                        (1u128 << bw.bits()) - 1
                    };
                    if fields.len() == 1 && self.interner.resolve(fields[0].0) == "raw" {
                        let fval = self.eval_const_value(fields[0].2, &reg_ty)?;
                        return Some(ConstValue::Struct {
                            struct_idx: found_idx,
                            fields: vec![fval],
                        });
                    }
                    let bfs = self.structs[found_idx].bitfields.clone();
                    let mut packed_val: u128 = 0;
                    let mut seen_bf: HashSet<SymbolId> = HashSet::new();
                    for &(f_sym, f_span, f_expr) in fields {
                        let Some(bf) = bfs.get(&f_sym) else {
                            self.diags.error(
                                "E0063",
                                f_span,
                                format!(
                                    "bitfield struct '{}' has no field '{}'",
                                    self.interner.resolve(*name),
                                    self.interner.resolve(f_sym)
                                ),
                            );
                            return None;
                        };
                        if !seen_bf.insert(f_sym) {
                            self.diags.error(
                                "E0077",
                                f_span,
                                format!(
                                    "duplicate field '{}' in bitfield struct literal",
                                    self.interner.resolve(f_sym)
                                ),
                            );
                            return None;
                        }
                        let fval_u = if bf.is_single_bit {
                            match self.eval_const_value(f_expr, &Ty::Bool)? {
                                ConstValue::Bool(b) => u128::from(b),
                                _ => return None,
                            }
                        } else {
                            match self.eval_const_value(f_expr, &reg_ty)? {
                                ConstValue::Int(v, _) => v,
                                _ => return None,
                            }
                        };
                        let bf_width = (bf.hi - bf.lo) as u32 + 1;
                        let bf_mask = if bf_width >= 64 {
                            u64::MAX as u128
                        } else {
                            (1u128 << bf_width) - 1
                        };
                        packed_val |= ((fval_u & bf_mask) << bf.lo) & width_mask;
                    }
                    return Some(ConstValue::Struct {
                        struct_idx: found_idx,
                        fields: vec![ConstValue::Int(packed_val, reg_ty)],
                    });
                }
                let st_fields = self.structs[found_idx].fields.clone();
                let st_index = self.structs[found_idx].field_index.clone();
                let mut resolved: Vec<Option<ConstValue>> = vec![None; st_fields.len()];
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
                        return None;
                    };
                    if resolved[fi].is_some() {
                        self.diags.error(
                            "E0077",
                            f_span,
                            format!(
                                "duplicate field '{}' in struct literal",
                                self.interner.resolve(f_sym)
                            ),
                        );
                        return None;
                    }
                    let fval = self.eval_const_value(f_expr, &st_fields[fi].1)?;
                    resolved[fi] = Some(fval);
                }
                let mut out_fields = Vec::with_capacity(st_fields.len());
                for (i, item) in resolved.into_iter().enumerate() {
                    let Some(v) = item else {
                        self.diags.error(
                            "E0078",
                            span,
                            format!(
                                "missing field '{}' in struct '{}' literal",
                                self.interner.resolve(st_fields[i].0),
                                self.interner.resolve(*name)
                            ),
                        );
                        return None;
                    };
                    out_fields.push(v);
                }
                Some(ConstValue::Struct {
                    struct_idx: found_idx,
                    fields: out_fields,
                })
            }
            Ty::Array { elem, len } => match &node.kind {
                ExprKind::ArrayLit(elems) => {
                    if elems.len() as u64 != *len {
                        self.diags.error(
                            "E0073",
                            span,
                            format!(
                                "type mismatch: expected array of length {len}, found {}",
                                elems.len()
                            ),
                        );
                        return None;
                    }
                    let mut out = Vec::with_capacity(elems.len());
                    for &e in elems {
                        out.push(self.eval_const_value(e, elem)?);
                    }
                    Some(ConstValue::Array {
                        elem_ty: (**elem).clone(),
                        elems: out,
                    })
                }
                ExprKind::ArrayRepeat {
                    value,
                    len: rlen_expr,
                } => {
                    let Some(rlen_val) = self.eval_const_int(*rlen_expr, &Ty::Usize) else {
                        self.diags.error(
                            "E0042",
                            self.ast.expr(*rlen_expr).span,
                            "array repeat length must be a compile-time constant integer expression",
                        );
                        return None;
                    };
                    let rlen = rlen_val as u64;
                    if rlen != *len {
                        self.diags.error(
                            "E0073",
                            span,
                            format!("type mismatch: expected array of length {len}, found {rlen}"),
                        );
                        return None;
                    }
                    let val = self.eval_const_value(*value, elem)?;
                    Some(ConstValue::ArrayRepeat {
                        elem_ty: (**elem).clone(),
                        value: Box::new(val),
                        len: *len,
                    })
                }
                _ => {
                    self.diags.error(
                        "E0042",
                        span,
                        "static array initializer must be an array literal or repeat '[val; N]'",
                    );
                    None
                }
            },
            Ty::Ptr { .. } => {
                // Allow null / fixed-address integer cast: `0 as *u8`
                if let ExprKind::Cast { expr, .. } = &node.kind
                    && let Some(addr) = self.eval_const_int(*expr, &Ty::Usize)
                {
                    return Some(ConstValue::Int(addr, expected.clone()));
                }
                self.diags.error(
                    "E0042",
                    span,
                    "static pointer initializer must be a constant address cast (e.g. '0 as *u8')",
                );
                None
            }
            _ => {
                self.diags.error(
                    "E0042",
                    span,
                    format!(
                        "unsupported static initializer for type '{}'",
                        expected.display()
                    ),
                );
                None
            }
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
            is_task: false,
            task_stack_budget: None,
            is_extern: f.is_extern,
            is_test: false,
            test_should_trap: false,
            is_irq: false,
            irq_priority: 0,
            irq_vector: None,
            is_no_mangle: f.is_extern,
            allow_recursion: false,
            allow_irq_race: false,
            recursion_max_depth: None,
            section: None,
            effects: Effects {
                no_fp: false,
                irq_safe: false,
                no_alloc: false,
            },
            is_alloc: false,
            explicit_no_alloc: false,
            is_mono_generic: false,
            explicit_no_fp: false,
            explicit_irq_safe: false,
            custom_effects: BTreeSet::new(),
            custom_forbids: BTreeSet::new(),
            custom_requires: BTreeSet::new(),
            explicit_custom_requires: BTreeSet::new(),
            custom_provides: BTreeSet::new(),
        };

        for attr in &f.attrs {
            match &attr.kind {
                AttrKind::Entry => meta.is_entry = true,
                AttrKind::Naked => meta.is_naked = true,
                AttrKind::Task { stack_bytes } => {
                    meta.is_task = true;
                    meta.task_stack_budget = Some(*stack_bytes);
                }
                AttrKind::Test { should_trap } => {
                    meta.is_test = true;
                    meta.test_should_trap = *should_trap;
                }
                AttrKind::Irq { priority, vector } => {
                    meta.is_irq = true;
                    meta.irq_priority = *priority;
                    if vector.is_some() {
                        meta.irq_vector = *vector;
                    }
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
                AttrKind::NoAlloc => {
                    meta.effects.no_alloc = true;
                    meta.explicit_no_alloc = true;
                }
                AttrKind::Alloc => meta.is_alloc = true,
                AttrKind::Effect(tags) => {
                    for (t, _) in tags {
                        meta.custom_effects.insert(t.clone());
                    }
                }
                AttrKind::Forbid(tags) => {
                    for (t, _) in tags {
                        meta.custom_forbids.insert(t.clone());
                    }
                }
                AttrKind::Requires(tags) => {
                    for (t, _) in tags {
                        meta.custom_requires.insert(t.clone());
                        meta.explicit_custom_requires.insert(t.clone());
                    }
                }
                AttrKind::Provides(tags) => {
                    for (t, _) in tags {
                        meta.custom_provides.insert(t.clone());
                    }
                }
                AttrKind::NoMangle => meta.is_no_mangle = true,
                AttrKind::Allow(AllowRule::Recursion { max_depth }) => {
                    meta.allow_recursion = true;
                    if max_depth.is_some() {
                        meta.recursion_max_depth = *max_depth;
                    }
                }
                AttrKind::Allow(AllowRule::IrqRace) => {
                    meta.allow_irq_race = true;
                }
                AttrKind::Section(s) => {
                    if s.is_empty() {
                        self.diags
                            .error("E0304", attr.span, "section name cannot be empty");
                    } else {
                        meta.section = Some(s.clone());
                    }
                }
                AttrKind::PerCore
                | AttrKind::Packed
                | AttrKind::Transparent
                | AttrKind::Linear
                | AttrKind::BigEndian
                | AttrKind::LittleEndian
                | AttrKind::Align(_)
                | AttrKind::Bitfield(_) => {
                    self.diags.error(
                        "E0014",
                        attr.span,
                        "'@per_core', '@packed', '@transparent', '@linear', '@big_endian', '@little_endian', '@align(N)', and '@bitfield(T)' are not valid on 'fn' declarations",
                    );
                }
            }
        }
        if meta.is_alloc && (meta.effects.no_alloc || meta.is_irq || meta.effects.irq_safe) {
            self.diags.error(
                "E0303",
                f.span,
                format!(
                    "'@alloc' function '{}' cannot also be '@no_alloc', '@irq', or '@irq_safe'",
                    self.interner.resolve(f.name)
                ),
            );
        }
        let fn_name_str = self.interner.resolve(f.name).to_owned();
        self.validate_custom_effect_meta(&meta, &fn_name_str, f.span);

        let mut params = Vec::with_capacity(f.params.len());
        for p in &f.params {
            let p_ty = self.resolve_type(p.ty);
            if meta.effects.no_fp && self.ty_contains_float(&p_ty) {
                self.diags.error(
                    "E0304",
                    p.span,
                    format!(
                        "floating-point parameter type '{}' is forbidden in '@no_fp' / '@irq' / '@irq_safe' function '{}'",
                        p_ty.display(),
                        self.interner.resolve(f.name)
                    ),
                );
            }
            params.push((p.name, p_ty));
        }
        let ret_ty = f.ret_ty.map(|id| self.resolve_type(id)).unwrap_or(Ty::Unit);
        if meta.effects.no_fp && self.ty_contains_float(&ret_ty) {
            self.diags.error(
                "E0304",
                f.name_span,
                format!(
                    "floating-point return type '{}' is forbidden in '@no_fp' / '@irq' / '@irq_safe' function '{}'",
                    ret_ty.display(),
                    self.interner.resolve(f.name)
                ),
            );
        }

        let fn_id = self.fn_sigs.len();
        let raw_name = self.interner.resolve(f.name);
        let link_name =
            if mod_id == ModuleId(0) || meta.is_entry || meta.is_irq || meta.is_no_mangle {
                raw_name.to_owned()
            } else {
                format!("m{}__{raw_name}", mod_id.0)
            };

        if f.is_extern && (meta.is_entry || meta.is_naked || meta.is_test || meta.is_irq) {
            self.diags.error(
                "E0014",
                f.name_span,
                "'extern fn' cannot be combined with '@entry', '@naked', '@test', or '@irq'",
            );
        }
        if f.is_extern {
            for (pi, (_, p_ty)) in params.iter().enumerate() {
                if self.is_linear_ty(p_ty) {
                    let pspan = f.params.get(pi).map(|p| p.span).unwrap_or(f.name_span);
                    self.diags.push(
                        Diagnostic::error(
                            "E0702",
                            pspan,
                            format!(
                                "linear type '{}' cannot cross an 'extern' FFI boundary",
                                self.display_ty_named(p_ty)
                            ),
                        )
                        .with_note("wrap external C/assembly calls in a Mantle function that constructs or consumes the linear handle"),
                    );
                }
            }
            if self.is_linear_ty(&ret_ty) {
                self.diags.push(
                    Diagnostic::error(
                        "E0702",
                        f.name_span,
                        format!(
                            "linear return type '{}' cannot cross an 'extern' FFI boundary",
                            self.display_ty_named(&ret_ty)
                        ),
                    )
                    .with_note("wrap external C/assembly calls in a Mantle function that constructs the linear handle"),
                );
            }
        }

        if meta.is_task {
            if meta.section.is_none() {
                meta.section = Some(".text.task".to_owned());
            }
            if meta.is_entry || meta.is_irq || meta.is_test || meta.is_naked || f.is_extern {
                self.diags.error(
                    "E0302",
                    f.name_span,
                    "'@task' cannot be combined with '@entry', '@irq', '@test', '@naked', or 'extern fn'",
                );
            }
            if ret_ty != Ty::Never {
                self.diags.error(
                    "E0302",
                    f.name_span,
                    format!(
                        "'@task' function '{}' must return '!' (never), found '{}'",
                        self.interner.resolve(f.name),
                        ret_ty.display()
                    ),
                );
            }
        }

        if meta.is_test {
            if !params.is_empty() {
                self.diags.error(
                    "E0308",
                    f.name_span,
                    "'@test' function cannot take parameters",
                );
            }
            if ret_ty != Ty::Unit {
                self.diags.error(
                    "E0308",
                    f.name_span,
                    "'@test' function must return '()' (omit return type)",
                );
            }
            if meta.is_entry || meta.is_irq || meta.is_naked {
                self.diags.error(
                    "E0308",
                    f.name_span,
                    "'@test' cannot be combined with '@entry', '@irq', or '@naked'",
                );
            }
        }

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
            if let Some(vec_slot) = meta.irq_vector
                && let Some(prev) = self
                    .fn_sigs
                    .iter()
                    .find(|s| s.meta.irq_vector == Some(vec_slot))
            {
                self.diags.error(
                    "E0307",
                    f.name_span,
                    format!(
                        "duplicate interrupt vector slot {vec_slot} (already assigned to '{}')",
                        self.interner.resolve(prev.name)
                    ),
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
            if meta.is_naked && !params.is_empty() {
                self.diags.error(
                    "E0302",
                    f.name_span,
                    "'@entry @naked' function cannot take parameters",
                );
            } else if params.len() > 4 {
                self.diags.error(
                    "E0302",
                    f.name_span,
                    format!(
                        "'@entry' function supports at most 4 register-passed boot parameters, found {}",
                        params.len()
                    ),
                );
            } else {
                for (idx, (_, p_ty)) in params.iter().enumerate() {
                    let mut unwrapped = p_ty;
                    for _ in 0..8 {
                        if let Ty::Struct(sidx) = unwrapped
                            && let Some(st) = self.structs.get(*sidx)
                            && st.transparent
                            && st.fields.len() == 1
                        {
                            unwrapped = &st.fields[0].1;
                        } else {
                            break;
                        }
                    }
                    let fits_single_reg = unwrapped
                        .int_bits_for(self.ptr_bits)
                        .is_none_or(|bits| bits <= self.ptr_bits as u32);
                    if *unwrapped != Ty::Error
                        && (!unwrapped.is_scalar_asm_ty() || !fits_single_reg)
                    {
                        self.diags.error(
                            "E0302",
                            f.params[idx].span,
                            format!(
                                "'@entry' boot parameter must be a single-register scalar or pointer type, found '{}'",
                                p_ty.display()
                            ),
                        );
                    }
                }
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
            exported: f.exported,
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
            TypeKind::Slice {
                mutable,
                volatile,
                elem,
            } => Ty::Slice {
                mutable: *mutable,
                volatile: *volatile,
                elem: Box::new(self.resolve_type(*elem)),
            },
            TypeKind::Array { elem, len } => {
                let resolved_len = match self.eval_const_int(*len, &Ty::Usize) {
                    Some(v) => v as u64,
                    None => {
                        self.diags.error(
                            "E0042",
                            self.ast.expr(*len).span,
                            "array length must be a compile-time constant integer expression",
                        );
                        1
                    }
                };
                if resolved_len == 0 {
                    self.diags
                        .error("E0032", node.span, "array length must be at least 1");
                }
                let elem_ty = self.resolve_type(*elem);
                if self.is_linear_ty(&elem_ty) {
                    self.diags.push(
                        Diagnostic::error(
                            "E0702",
                            node.span,
                            format!(
                                "fixed-size array of linear type '{}' is not supported",
                                self.display_ty_named(&elem_ty)
                            ),
                        )
                        .with_note(
                            "store linear handles in named fields of a '@linear struct' instead",
                        ),
                    );
                }
                Ty::Array {
                    elem: Box::new(elem_ty),
                    len: resolved_len,
                }
            }
            TypeKind::Ptr {
                mutable,
                volatile,
                elem,
            } => Ty::Ptr {
                mutable: *mutable,
                volatile: *volatile,
                elem: Box::new(self.resolve_type(*elem)),
            },
            TypeKind::FnPtr {
                effects,
                is_extern_c,
                max_stack,
                params,
                ret_ty,
            } => {
                let resolved_params: Vec<Ty> =
                    params.iter().map(|&p| self.resolve_type(p)).collect();
                let resolved_ret = ret_ty.map(|r| self.resolve_type(r)).unwrap_or(Ty::Unit);
                if effects.no_fp {
                    for p in &resolved_params {
                        if self.ty_contains_float(p) {
                            self.diags.error(
                                "E0304",
                                node.span,
                                format!(
                                    "floating-point parameter type '{}' is forbidden in '@no_fp' / '@irq_safe' function pointer type",
                                    p.display()
                                ),
                            );
                        }
                    }
                    if self.ty_contains_float(&resolved_ret) {
                        self.diags.error(
                            "E0304",
                            node.span,
                            format!(
                                "floating-point return type '{}' is forbidden in '@no_fp' / '@irq_safe' function pointer type",
                                resolved_ret.display()
                            ),
                        );
                    }
                }
                if *is_extern_c {
                    for p in &resolved_params {
                        if self.is_linear_ty(p) {
                            self.diags.error(
                                "E0702",
                                node.span,
                                format!(
                                    "linear type '{}' cannot cross an 'extern \"C\"' function pointer boundary",
                                    self.display_ty_named(p)
                                ),
                            );
                        }
                    }
                    if self.is_linear_ty(&resolved_ret) {
                        self.diags.error(
                            "E0702",
                            node.span,
                            format!(
                                "linear return type '{}' cannot cross an 'extern \"C\"' function pointer boundary",
                                self.display_ty_named(&resolved_ret)
                            ),
                        );
                    }
                }
                Ty::FnPtr {
                    params: resolved_params,
                    ret: Box::new(resolved_ret),
                    no_fp: effects.no_fp,
                    irq_safe: effects.irq_safe,
                    no_alloc: effects.no_alloc,
                    custom: CustomFnPtrEffects::into_opt(
                        effects.forbids.clone(),
                        effects.requires.clone(),
                    ),
                    is_extern_c: *is_extern_c,
                    max_stack: *max_stack,
                }
            }
            TypeKind::SelfVal => match self.current_impl_target {
                Some(ImplTarget::Struct(sidx)) => Ty::Struct(sidx),
                Some(ImplTarget::Enum(eidx)) => Ty::Enum(eidx),
                None => {
                    self.diags.error(
                        "E0031",
                        node.span,
                        "'self' is only valid inside 'impl' methods",
                    );
                    Ty::Error
                }
            },
            TypeKind::SelfRef { mutable } => match self.current_impl_target {
                Some(ImplTarget::Struct(sidx)) => Ty::Ptr {
                    mutable: *mutable,
                    volatile: false,
                    elem: Box::new(Ty::Struct(sidx)),
                },
                Some(ImplTarget::Enum(eidx)) => Ty::Ptr {
                    mutable: *mutable,
                    volatile: false,
                    elem: Box::new(Ty::Enum(eidx)),
                },
                None => {
                    self.diags.error(
                        "E0031",
                        node.span,
                        "'&self' / '&mut self' is only valid inside 'impl' methods",
                    );
                    Ty::Error
                }
            },
            TypeKind::Generic {
                ns,
                name,
                name_span,
                args,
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
                self.resolve_generic_type_ref(target_mod, *name, *name_span, args, node.span)
            }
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
                if let Some(alias_ty) = self.lookup_type_alias(Some(target_mod), *name) {
                    alias_ty
                } else if let Some(idx) = self.lookup_struct(Some(target_mod), *name) {
                    Ty::Struct(idx)
                } else if let Some(idx) = self.lookup_enum(Some(target_mod), *name) {
                    Ty::Enum(idx)
                } else if let Some(idx) = self.lookup_mmio(Some(target_mod), *name) {
                    if self.mmio_blocks[idx].base_addr.is_some() {
                        self.diags.error(
                            "E0116",
                            *name_span,
                            format!(
                                "singleton MMIO block '{}' cannot be used as a type; omit '@ <addr>' to define a reusable MMIO type",
                                self.interner.resolve(*name)
                            ),
                        );
                        Ty::Error
                    } else {
                        Ty::MmioHandle(idx)
                    }
                } else if let Some(alias_ty) =
                    self.lookup_type_alias_checked(Some(target_mod), *name, *name_span)
                {
                    alias_ty
                } else if let Some(idx) =
                    self.lookup_struct_checked(Some(target_mod), *name, *name_span)
                {
                    Ty::Struct(idx)
                } else if let Some(idx) =
                    self.lookup_enum_checked(Some(target_mod), *name, *name_span)
                {
                    Ty::Enum(idx)
                } else if let Some(idx) =
                    self.lookup_mmio_checked(Some(target_mod), *name, *name_span)
                {
                    if self.mmio_blocks[idx].base_addr.is_some() {
                        Ty::Error
                    } else {
                        Ty::MmioHandle(idx)
                    }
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
                "f32" => {
                    self.check_fp_allowed(&Ty::F32, node.span);
                    Ty::F32
                }
                "f64" => {
                    self.check_fp_allowed(&Ty::F64, node.span);
                    Ty::F64
                }
                "bool" => Ty::Bool,
                "AtomicBool" => Ty::Atomic(AtomicKind::Bool),
                "AtomicU8" => Ty::Atomic(AtomicKind::U8),
                "AtomicU16" => Ty::Atomic(AtomicKind::U16),
                "AtomicU32" => Ty::Atomic(AtomicKind::U32),
                "AtomicU64" => {
                    if self.ptr_bits < 64 {
                        self.diags.push(
                            Diagnostic::error(
                                "E0605",
                                node.span,
                                "'AtomicU64' is not natively supported on 32-bit targets (would require runtime libcalls)",
                            )
                            .with_note("use 'AtomicU32', 'AtomicUsize', or guard a 'static mut u64' with 'critical { ... }'"),
                        );
                        Ty::Error
                    } else {
                        Ty::Atomic(AtomicKind::U64)
                    }
                }
                "AtomicUsize" => Ty::Atomic(AtomicKind::Usize),
                "Self" => match self.current_impl_target {
                    Some(ImplTarget::Struct(sidx)) => Ty::Struct(sidx),
                    Some(ImplTarget::Enum(eidx)) => Ty::Enum(eidx),
                    None => {
                        self.diags.error(
                            "E0031",
                            node.span,
                            "'Self' is only valid inside an 'impl' block",
                        );
                        Ty::Error
                    }
                },
                other => {
                    if let Some(bound) = self.active_type_params.get(sym).cloned() {
                        self.check_fp_allowed(&bound, node.span);
                        bound
                    } else if let Some(alias_ty) = self.lookup_type_alias(None, *sym) {
                        alias_ty
                    } else if let Some(idx) = self.lookup_struct(None, *sym) {
                        Ty::Struct(idx)
                    } else if let Some(idx) = self.lookup_enum(None, *sym) {
                        Ty::Enum(idx)
                    } else if let Some(idx) = self.lookup_mmio(None, *sym) {
                        if self.mmio_blocks[idx].base_addr.is_some() {
                            self.diags.error(
                                "E0116",
                                node.span,
                                format!(
                                    "singleton MMIO block '{other}' cannot be used as a type; omit '@ <addr>' to define a reusable MMIO type"
                                ),
                            );
                            Ty::Error
                        } else {
                            Ty::MmioHandle(idx)
                        }
                    } else if self.lookup_generic_struct(None, *sym).is_some()
                        || self.lookup_generic_enum(None, *sym).is_some()
                        || self.lookup_generic_type_alias(None, *sym).is_some()
                    {
                        self.diags.error(
                            "E0039",
                            node.span,
                            format!(
                                "generic type '{other}' requires explicit type/const arguments (e.g. '{other}<...>')"
                            ),
                        );
                        Ty::Error
                    } else if let Some(alias_ty) =
                        self.lookup_type_alias_checked(None, *sym, node.span)
                    {
                        alias_ty
                    } else if let Some(idx) = self.lookup_struct_checked(None, *sym, node.span) {
                        Ty::Struct(idx)
                    } else if let Some(idx) = self.lookup_enum_checked(None, *sym, node.span) {
                        Ty::Enum(idx)
                    } else if let Some(idx) = self.lookup_mmio_checked(None, *sym, node.span) {
                        if self.mmio_blocks[idx].base_addr.is_some() {
                            Ty::Error
                        } else {
                            Ty::MmioHandle(idx)
                        }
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
            match &self.ast.items[i] {
                Item::Fn(f) => {
                    let Some(&fn_id) = self.item_fn_ids.get(&i) else {
                        continue;
                    };
                    self.check_single_fn(f, fn_id);
                }
                Item::Impl(imp) => {
                    let m = self.item_mod(i);
                    self.current_impl_target = self
                        .lookup_struct(Some(m), imp.target)
                        .map(ImplTarget::Struct)
                        .or_else(|| self.lookup_enum(Some(m), imp.target).map(ImplTarget::Enum));
                    for (m_idx, f) in imp.methods.iter().enumerate() {
                        if let Some(&fn_id) = self.item_impl_fn_ids.get(&(i, m_idx)) {
                            self.check_single_fn(f, fn_id);
                        }
                    }
                    self.current_impl_target = None;
                }
                _ => continue,
            }
        }
    }

    fn check_mono_fn(&mut self, item_idx: usize, task: PendingMonoFn) {
        let prev_ty = std::mem::take(&mut self.active_type_params);
        let prev_const = std::mem::take(&mut self.active_const_params);
        let prev_impl = self.current_impl_target;
        let prev_mod = self.current_mod;

        for (k, v) in task.type_params {
            self.active_type_params.insert(k, v);
        }
        for (k, v) in task.const_params {
            self.active_const_params.insert(k, v);
        }
        self.current_impl_target = task.impl_target;
        self.current_mod = task.module;

        if let Item::Fn(f) = &self.ast.items[item_idx] {
            self.check_single_fn(f, task.fn_id);
        }

        self.active_type_params = prev_ty;
        self.active_const_params = prev_const;
        self.current_impl_target = prev_impl;
        self.current_mod = prev_mod;
    }

    fn current_scope_provides(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for s in &self.scope_provides_stack {
            out.extend(s.iter().cloned());
        }
        out
    }

    fn current_scope_forbids(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for s in &self.scope_forbids_stack {
            out.extend(s.iter().cloned());
        }
        out
    }

    fn validate_custom_effect_meta(&mut self, meta: &FnEffects, fn_name: &str, span: Span) {
        for e in meta.custom_effects.intersection(&meta.custom_forbids) {
            self.diags.error(
                "E0711",
                span,
                format!("function '{fn_name}' cannot both '@effect({e})' and '@forbid({e})'"),
            );
        }
        for r in meta.custom_requires.intersection(&meta.custom_provides) {
            self.diags.error(
                "E0711",
                span,
                format!("function '{fn_name}' cannot both '@requires({r})' and '@provides({r})'"),
            );
        }
        if (meta.is_entry || meta.is_irq || meta.is_task || meta.is_test)
            && !meta.custom_requires.is_empty()
        {
            let tags: Vec<&str> = meta.custom_requires.iter().map(String::as_str).collect();
            let list = tags.join(", ");
            self.diags.error(
                "E0711",
                span,
                format!(
                    "root function '{fn_name}' ('@entry'/'@irq'/'@task'/'@test') cannot declare '@requires({list})'; use '@provides({list})' to establish the root context"
                ),
            );
        }
        if meta.is_extern && !meta.custom_provides.is_empty() {
            let tags: Vec<&str> = meta.custom_provides.iter().map(String::as_str).collect();
            let list = tags.join(", ");
            self.diags.error(
                "E0711",
                span,
                format!("'extern fn {fn_name}' has no body and cannot declare '@provides({list})'"),
            );
        }
    }

    fn build_fn_value_ty(&mut self, fid: usize, expected: Option<&Ty>, span: Span) -> Ty {
        let sig = self.fn_sigs[fid].clone();
        if sig.meta.is_naked || sig.meta.is_entry || sig.meta.is_irq {
            self.diags.error(
                "E0302",
                span,
                format!(
                    "cannot take function pointer to '@entry'/'@naked'/'@irq' function '{}'",
                    self.interner.resolve(sig.name)
                ),
            );
            return Ty::Error;
        }
        self.address_taken_fns.insert(fid);
        let (exp_no_alloc, exp_extern_c, exp_stack, exp_forbids, exp_requires) = match expected {
            Some(Ty::FnPtr {
                no_alloc,
                is_extern_c,
                max_stack,
                custom,
                ..
            }) => {
                let (fb, rq) = match custom {
                    Some(c) => (c.forbids.clone(), c.requires.clone()),
                    None => (BTreeSet::new(), BTreeSet::new()),
                };
                (*no_alloc, *is_extern_c, *max_stack, fb, Some(rq))
            }
            _ => (false, false, None, BTreeSet::new(), None),
        };
        if exp_no_alloc {
            self.fn_value_no_alloc_checks.push((fid, span));
        }
        if let Some(cap) = exp_stack {
            self.fn_ptr_stack_caps.push((fid, cap, span));
        }
        let mut ptr_forbids = sig.meta.custom_forbids.clone();
        for f in &exp_forbids {
            ptr_forbids.insert(f.clone());
        }
        let target_requires = exp_requires.unwrap_or_else(|| sig.meta.custom_requires.clone());
        if !exp_forbids.is_empty() || sig.meta.is_mono_generic {
            self.fn_value_custom_effect_checks
                .push(FnValueCustomEffectCheck {
                    fid,
                    exp_forbids,
                    exp_requires: target_requires,
                    span,
                });
        }
        Ty::FnPtr {
            params: sig.params.iter().map(|(_, t)| t.clone()).collect(),
            ret: Box::new(sig.ret_ty.clone()),
            no_fp: sig.meta.effects.no_fp,
            irq_safe: sig.meta.effects.irq_safe,
            no_alloc: sig.meta.effects.no_alloc || !sig.meta.is_alloc,
            custom: CustomFnPtrEffects::into_opt(ptr_forbids, sig.meta.custom_requires.clone()),
            is_extern_c: sig.meta.is_extern || exp_extern_c,
            max_stack: exp_stack,
        }
    }

    fn check_indirect_call(
        &mut self,
        id: ExprId,
        target: IndirectCallTarget,
        callee_ty: Ty,
        args: &[ExprId],
        span: Span,
    ) -> Ty {
        let Ty::FnPtr {
            ref params,
            ref ret,
            no_fp,
            irq_safe,
            no_alloc,
            ..
        } = callee_ty
        else {
            for &a in args {
                self.check_expr(a, None);
            }
            if callee_ty != Ty::Error {
                self.diags.error(
                    "E0065",
                    span,
                    format!(
                        "cannot call value of non-function-pointer type '{}'",
                        callee_ty.display()
                    ),
                );
            }
            return Ty::Error;
        };
        let params = params.clone();
        let ret_ty = ret.as_ref().clone();
        if args.len() != params.len() {
            self.diags.error(
                "E0066",
                span,
                format!(
                    "function pointer expects {} argument(s), found {}",
                    params.len(),
                    args.len()
                ),
            );
            for &a in args {
                self.check_expr(a, None);
            }
            return ret_ty;
        }
        for (&arg, pty) in args.iter().zip(params.iter()) {
            let aty = self.check_expr(arg, Some(pty));
            self.expect_assignable(pty, &aty, self.ast.expr(arg).span);
        }
        if let Some(cur) = self.current_fn {
            let cur_meta = &self.fn_sigs[cur].meta;
            let cur_name = self.interner.resolve(self.fn_sigs[cur].name);
            if cur_meta.effects.irq_safe && !irq_safe {
                self.diags.error(
                    "E0303",
                    span,
                    format!(
                        "'@irq_safe' function '{cur_name}' cannot perform indirect call through non-'@irq_safe' function pointer '{}'",
                        callee_ty.display()
                    ),
                );
            } else if cur_meta.effects.no_fp && !no_fp {
                self.diags.error(
                    "E0303",
                    span,
                    format!(
                        "'@no_fp' function '{cur_name}' cannot perform indirect call through non-'@no_fp' function pointer '{}'",
                        callee_ty.display()
                    ),
                );
            } else if cur_meta.effects.no_alloc && !no_alloc {
                self.diags.error(
                    "E0303",
                    span,
                    format!(
                        "'@no_alloc' function '{cur_name}' cannot perform indirect call through non-'@no_alloc' function pointer '{}'",
                        callee_ty.display()
                    ),
                );
            }
            self.indirect_call_sites
                .push((cur, callee_ty.clone(), self.critical_depth > 0, span));
            self.custom_indirect_calls.push(CustomIndirectCall {
                caller: cur,
                fp_ty: callee_ty.clone(),
                scope_provides: self.current_scope_provides(),
                scope_forbids: self.current_scope_forbids(),
                span,
            });
            self.indirect_call_expr_types.insert(id, callee_ty);
        }
        self.expr_res[id.0 as usize] = ExprResolution::IndirectCall {
            target,
            params,
            ret_ty: ret_ty.clone(),
        };
        ret_ty
    }

    fn matching_address_taken_targets(&self, fp_ty: &Ty) -> Vec<usize> {
        let Ty::FnPtr {
            params,
            ret,
            no_fp,
            irq_safe,
            no_alloc,
            custom,
            ..
        } = fp_ty
        else {
            return Vec::new();
        };
        let empty = BTreeSet::new();
        let (forbids, requires) = match custom {
            Some(c) => (&c.forbids, &c.requires),
            None => (&empty, &empty),
        };
        let mut out = Vec::new();
        for &fid in &self.address_taken_fns {
            let sig = &self.fn_sigs[fid];
            if sig.params.len() != params.len() || sig.ret_ty != **ret {
                continue;
            }
            if !sig
                .params
                .iter()
                .zip(params.iter())
                .all(|((_, st), pt)| st == pt)
            {
                continue;
            }
            if *irq_safe && !sig.meta.effects.irq_safe {
                continue;
            }
            if *no_fp && !sig.meta.effects.no_fp {
                continue;
            }
            if *no_alloc && sig.meta.is_alloc {
                continue;
            }
            if forbids.iter().any(|f| sig.meta.custom_effects.contains(f)) {
                continue;
            }
            if !sig.meta.custom_requires.is_subset(requires) {
                continue;
            }
            out.push(fid);
        }
        out.sort_unstable();
        out
    }

    fn infer_mono_custom_requires(&mut self) {
        loop {
            let mut changed = false;
            for call in &self.custom_indirect_calls {
                if !self.fn_sigs[call.caller].meta.is_mono_generic {
                    continue;
                }
                if let Ty::FnPtr {
                    custom: Some(c), ..
                } = &call.fp_ty
                {
                    for r in &c.requires {
                        if !self.fn_sigs[call.caller].meta.custom_provides.contains(r)
                            && !call.scope_provides.contains(r)
                            && self.fn_sigs[call.caller]
                                .meta
                                .custom_requires
                                .insert(r.clone())
                        {
                            changed = true;
                        }
                    }
                }
            }
            for call in &self.custom_direct_calls {
                if !self.fn_sigs[call.caller].meta.is_mono_generic {
                    continue;
                }
                let callee_reqs: Vec<String> = self.fn_sigs[call.callee]
                    .meta
                    .custom_requires
                    .iter()
                    .cloned()
                    .collect();
                for r in callee_reqs {
                    if !self.fn_sigs[call.caller].meta.custom_provides.contains(&r)
                        && !call.scope_provides.contains(&r)
                        && self.fn_sigs[call.caller].meta.custom_requires.insert(r)
                    {
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }

    fn link_indirect_call_edges(&mut self) {
        let sites = self.indirect_call_sites.clone();
        for (caller, fp_ty, in_critical, span) in sites {
            let max_stack = match &fp_ty {
                Ty::FnPtr { max_stack, .. } => *max_stack,
                _ => None,
            };
            let targets = self.matching_address_taken_targets(&fp_ty);
            if let Some(cap) = max_stack {
                self.indirect_stack_caps
                    .entry(caller)
                    .or_default()
                    .push(cap);
            }
            for fid in targets {
                self.call_graph.entry(caller).or_default().push((fid, span));
                self.call_edges_crit
                    .entry(caller)
                    .or_default()
                    .push((fid, in_critical, span));
                if max_stack.is_none() {
                    let list = self.indirect_call_targets.entry(caller).or_default();
                    if !list.contains(&fid) {
                        list.push(fid);
                    }
                }
            }
        }
    }

    fn indirect_call_expr_reads_volatile(&self, id: ExprId) -> bool {
        let Some(fp_ty) = self.indirect_call_expr_types.get(&id) else {
            return false;
        };
        let targets = self.matching_address_taken_targets(fp_ty);
        !targets.is_empty()
            && targets
                .iter()
                .all(|fid| self.fn_reads_volatile.get(fid).copied().unwrap_or(false))
    }

    fn compute_allocating_fns(&self) -> HashSet<usize> {
        let mut allocs: HashSet<usize> = self
            .fn_sigs
            .iter()
            .filter(|s| s.meta.is_alloc)
            .map(|s| s.id)
            .collect();
        loop {
            let mut changed = false;
            for (&caller, callees) in &self.call_graph {
                if allocs.contains(&caller) {
                    continue;
                }
                if callees.iter().any(|&(callee, _)| allocs.contains(&callee)) {
                    allocs.insert(caller);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        allocs
    }

    fn infer_mono_effects(&mut self) {
        let allocs = self.compute_allocating_fns();
        for fid in 0..self.fn_sigs.len() {
            let sig = &mut self.fn_sigs[fid];
            if !sig.meta.is_mono_generic {
                continue;
            }
            let own_fp = self.fn_uses_fp.contains(&fid);
            let does_alloc = allocs.contains(&fid);
            if !sig.meta.explicit_no_fp {
                sig.meta.effects.no_fp = !own_fp;
            }
            if !sig.meta.explicit_irq_safe {
                sig.meta.effects.irq_safe = !own_fp && !does_alloc;
            }
        }
        loop {
            let mut changed = false;
            for fid in 0..self.fn_sigs.len() {
                if !self.fn_sigs[fid].meta.is_mono_generic {
                    continue;
                }
                let explicit_no_fp = self.fn_sigs[fid].meta.explicit_no_fp;
                let explicit_irq_safe = self.fn_sigs[fid].meta.explicit_irq_safe;
                let Some(callees) = self.call_graph.get(&fid) else {
                    continue;
                };
                let mut drop_no_fp = false;
                let mut drop_irq_safe = false;
                for &(callee, _) in callees {
                    if let Some(csig) = self.fn_sigs.get(callee) {
                        if !csig.meta.effects.no_fp {
                            drop_no_fp = true;
                        }
                        if !csig.meta.effects.irq_safe {
                            drop_irq_safe = true;
                        }
                    }
                }
                if !explicit_no_fp && drop_no_fp && self.fn_sigs[fid].meta.effects.no_fp {
                    self.fn_sigs[fid].meta.effects.no_fp = false;
                    changed = true;
                }
                if !explicit_irq_safe && drop_irq_safe && self.fn_sigs[fid].meta.effects.irq_safe {
                    self.fn_sigs[fid].meta.effects.irq_safe = false;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    // -------------------------------------------------------------------------
    // Generic template lookups, monomorphization, and type/const inference
    // -------------------------------------------------------------------------

    fn lookup_generic_struct(&self, target_mod: Option<ModuleId>, sym: SymbolId) -> Option<usize> {
        for m in self.candidate_mods(target_mod) {
            if let Some(&item_idx) = self.generic_structs.get(&(m, sym))
                && let Item::Struct(s) = &self.ast.items[item_idx]
                && self.is_visible(m, s.exported)
            {
                return Some(item_idx);
            }
        }
        None
    }

    fn lookup_generic_struct_checked(
        &mut self,
        target_mod: Option<ModuleId>,
        sym: SymbolId,
        span: Span,
    ) -> Option<usize> {
        if let Some(idx) = self.lookup_generic_struct(target_mod, sym) {
            return Some(idx);
        }
        for m in self.candidate_mods(target_mod) {
            if let Some(&item_idx) = self.generic_structs.get(&(m, sym)) {
                self.emit_private_item("struct", sym, m, span);
                return Some(item_idx);
            }
        }
        None
    }

    fn lookup_generic_enum(&self, target_mod: Option<ModuleId>, sym: SymbolId) -> Option<usize> {
        for m in self.candidate_mods(target_mod) {
            if let Some(&item_idx) = self.generic_enums.get(&(m, sym))
                && let Item::Enum(e) = &self.ast.items[item_idx]
                && self.is_visible(m, e.exported)
            {
                return Some(item_idx);
            }
        }
        None
    }

    fn lookup_generic_enum_checked(
        &mut self,
        target_mod: Option<ModuleId>,
        sym: SymbolId,
        span: Span,
    ) -> Option<usize> {
        if let Some(idx) = self.lookup_generic_enum(target_mod, sym) {
            return Some(idx);
        }
        for m in self.candidate_mods(target_mod) {
            if let Some(&item_idx) = self.generic_enums.get(&(m, sym)) {
                self.emit_private_item("enum", sym, m, span);
                return Some(item_idx);
            }
        }
        None
    }

    fn lookup_generic_type_alias(
        &self,
        target_mod: Option<ModuleId>,
        sym: SymbolId,
    ) -> Option<usize> {
        for m in self.candidate_mods(target_mod) {
            if let Some(&item_idx) = self.generic_type_aliases.get(&(m, sym))
                && let Item::TypeAlias(ta) = &self.ast.items[item_idx]
                && self.is_visible(m, ta.exported)
            {
                return Some(item_idx);
            }
        }
        None
    }

    fn lookup_generic_type_alias_checked(
        &mut self,
        target_mod: Option<ModuleId>,
        sym: SymbolId,
        span: Span,
    ) -> Option<usize> {
        if let Some(idx) = self.lookup_generic_type_alias(target_mod, sym) {
            return Some(idx);
        }
        for m in self.candidate_mods(target_mod) {
            if let Some(&item_idx) = self.generic_type_aliases.get(&(m, sym)) {
                self.emit_private_item("type alias", sym, m, span);
                return Some(item_idx);
            }
        }
        None
    }

    fn lookup_generic_fn(&self, target_mod: Option<ModuleId>, sym: SymbolId) -> Option<usize> {
        for m in self.candidate_mods(target_mod) {
            if let Some(&item_idx) = self.generic_fns.get(&(m, sym))
                && let Item::Fn(f) = &self.ast.items[item_idx]
                && self.is_visible(m, f.exported)
            {
                return Some(item_idx);
            }
        }
        None
    }

    fn lookup_generic_fn_checked(
        &mut self,
        target_mod: Option<ModuleId>,
        sym: SymbolId,
        span: Span,
    ) -> Option<usize> {
        if let Some(idx) = self.lookup_generic_fn(target_mod, sym) {
            return Some(idx);
        }
        for m in self.candidate_mods(target_mod) {
            if let Some(&item_idx) = self.generic_fns.get(&(m, sym)) {
                self.emit_private_item("function", sym, m, span);
                return Some(item_idx);
            }
        }
        None
    }

    fn mangle_ty(&self, ty: &Ty) -> String {
        match ty {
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
            Ty::F32 => "f32".into(),
            Ty::F64 => "f64".into(),
            Ty::Bool => "bool".into(),
            Ty::Unit => "unit".into(),
            Ty::Never => "never".into(),
            Ty::Atomic(ak) => ak.display().into(),
            Ty::Ptr {
                mutable,
                volatile,
                elem,
            } => {
                let m = if *mutable { "m" } else { "c" };
                let v = if *volatile { "v" } else { "" };
                format!("p{m}{v}_{}", self.mangle_ty(elem))
            }
            Ty::Slice {
                mutable,
                volatile,
                elem,
            } => {
                let m = if *mutable { "m" } else { "c" };
                let v = if *volatile { "v" } else { "" };
                format!("s{m}{v}_{}", self.mangle_ty(elem))
            }
            Ty::Array { elem, len } => format!("a{len}_{}", self.mangle_ty(elem)),
            Ty::MaybeUninit(inner) => format!("mu_{}", self.mangle_ty(inner)),
            Ty::Struct(si) => self.structs[*si]
                .mono_name
                .clone()
                .unwrap_or_else(|| self.interner.resolve(self.structs[*si].name).to_owned()),
            Ty::Enum(ei) => self.enums[*ei]
                .mono_name
                .clone()
                .unwrap_or_else(|| self.interner.resolve(self.enums[*ei].name).to_owned()),
            Ty::MmioHandle(bi) => self.interner.resolve(self.mmio_blocks[*bi].name).to_owned(),
            Ty::FnPtr {
                params,
                ret,
                no_fp,
                irq_safe,
                no_alloc,
                custom,
                is_extern_c,
                max_stack,
            } => {
                let mut s = String::from("fn");
                if *irq_safe {
                    s.push_str("_iq");
                } else {
                    if *no_fp {
                        s.push_str("_nf");
                    }
                    if *no_alloc {
                        s.push_str("_na");
                    }
                }
                if *is_extern_c {
                    s.push_str("_ec");
                }
                if let Some(cap) = max_stack {
                    s.push_str(&format!("_st{cap}"));
                }
                if let Some(c) = custom {
                    for f in &c.forbids {
                        s.push_str("_fb_");
                        s.push_str(f);
                    }
                    for r in &c.requires {
                        s.push_str("_rq_");
                        s.push_str(r);
                    }
                }
                s.push_str(&format!("_p{}", params.len()));
                for p in params {
                    s.push('_');
                    s.push_str(&self.mangle_ty(p));
                }
                s.push_str("_r_");
                s.push_str(&self.mangle_ty(ret));
                s
            }
            _ => "err".into(),
        }
    }

    fn mangle_mono_name(&self, base: &str, args: &[MonoArg]) -> String {
        let mut out = base.to_owned();
        for a in args {
            out.push_str("__");
            match a {
                MonoArg::Ty(t) => out.push_str(&self.mangle_ty(t)),
                MonoArg::Const(n) => out.push_str(&n.to_string()),
            }
        }
        out
    }

    fn resolve_generic_args(
        &mut self,
        params: &[GenericParam],
        args: &[GenericArg],
        owner_name: &str,
        span: Span,
    ) -> Option<Vec<MonoArg>> {
        if params.len() != args.len() {
            self.diags.error(
                "E0039",
                span,
                format!(
                    "generic '{}' expects {} argument(s), found {}",
                    owner_name,
                    params.len(),
                    args.len()
                ),
            );
            return None;
        }
        let mut resolved = Vec::with_capacity(params.len());
        for (p, a) in params.iter().zip(args.iter()) {
            match p.kind {
                GenericParamKind::Type => match a {
                    GenericArg::Type(tid) => {
                        resolved.push(MonoArg::Ty(self.resolve_type(*tid)));
                    }
                    GenericArg::Const(eid) => {
                        self.diags.error(
                            "E0039",
                            self.ast.expr(*eid).span,
                            format!(
                                "expected type argument for generic parameter '{}', found constant expression",
                                self.interner.resolve(p.name)
                            ),
                        );
                        resolved.push(MonoArg::Ty(Ty::Error));
                    }
                },
                GenericParamKind::ConstUsize => match a {
                    GenericArg::Const(eid) => {
                        if let Some(v) = self.eval_const_int(*eid, &Ty::Usize) {
                            resolved.push(MonoArg::Const(v as u64));
                        } else {
                            self.diags.error(
                                "E0042",
                                self.ast.expr(*eid).span,
                                format!(
                                    "const generic argument for '{}' must be a compile-time 'usize' constant",
                                    self.interner.resolve(p.name)
                                ),
                            );
                            resolved.push(MonoArg::Const(0));
                        }
                    }
                    GenericArg::Type(tid) => {
                        let tnode = self.ast.ty(*tid);
                        let val_opt = match &tnode.kind {
                            TypeKind::Named(sym) => {
                                if let Some(&v) = self.active_const_params.get(sym) {
                                    Some(v)
                                } else {
                                    self.lookup_const_checked(None, *sym, tnode.span)
                                        .map(|(_, v)| v as u64)
                                }
                            }
                            TypeKind::Qualified {
                                ns,
                                ns_span,
                                name,
                                name_span,
                            } => match self.resolve_ns_alias(*ns) {
                                Some(tm) => self
                                    .lookup_const_checked(Some(tm), *name, *name_span)
                                    .map(|(_, v)| v as u64),
                                None => {
                                    self.diags.error(
                                        "E0081",
                                        *ns_span,
                                        format!(
                                            "unknown import namespace '{}'",
                                            self.interner.resolve(*ns)
                                        ),
                                    );
                                    None
                                }
                            },
                            _ => None,
                        };
                        if let Some(v) = val_opt {
                            resolved.push(MonoArg::Const(v));
                        } else {
                            self.diags.error(
                                "E0039",
                                tnode.span,
                                format!(
                                    "expected 'usize' constant for const generic parameter '{}'",
                                    self.interner.resolve(p.name)
                                ),
                            );
                            resolved.push(MonoArg::Const(0));
                        }
                    }
                },
            }
        }
        Some(resolved)
    }

    fn resolve_generic_type_ref(
        &mut self,
        target_mod: Option<ModuleId>,
        name: SymbolId,
        name_span: Span,
        args: &[GenericArg],
        span: Span,
    ) -> Ty {
        if target_mod.is_none() && self.interner.resolve(name) == "MaybeUninit" {
            if args.len() != 1 {
                self.diags.error(
                    "E0039",
                    span,
                    format!(
                        "'MaybeUninit' expects 1 type argument, found {}",
                        args.len()
                    ),
                );
                return Ty::Error;
            }
            return match args[0] {
                GenericArg::Type(tid) => {
                    let inner = self.resolve_type(tid);
                    if self.is_linear_ty(&inner) {
                        self.diags.push(
                            Diagnostic::error(
                                "E0702",
                                span,
                                format!(
                                    "linear type '{}' cannot be wrapped in 'MaybeUninit'",
                                    self.display_ty_named(&inner)
                                ),
                            )
                            .with_note("'MaybeUninit' bypasses linear consumption tracking"),
                        );
                    }
                    Ty::MaybeUninit(Box::new(inner))
                }
                GenericArg::Const(eid) => {
                    self.diags.error(
                        "E0039",
                        self.ast.expr(eid).span,
                        "expected type argument for 'MaybeUninit<T>'",
                    );
                    Ty::Error
                }
            };
        }
        if let Some(ta_idx) = self.lookup_generic_type_alias(target_mod, name) {
            return self.instantiate_type_alias(ta_idx, args, span);
        }
        if let Some(s_idx) = self.lookup_generic_struct(target_mod, name) {
            return self
                .instantiate_struct_from_ast_args(s_idx, args, span)
                .map(Ty::Struct)
                .unwrap_or(Ty::Error);
        }
        if let Some(e_idx) = self.lookup_generic_enum(target_mod, name) {
            return self
                .instantiate_enum_from_ast_args(e_idx, args, span)
                .map(Ty::Enum)
                .unwrap_or(Ty::Error);
        }
        if let Some(ta_idx) = self.lookup_generic_type_alias_checked(target_mod, name, name_span) {
            return self.instantiate_type_alias(ta_idx, args, span);
        }
        if let Some(s_idx) = self.lookup_generic_struct_checked(target_mod, name, name_span) {
            return self
                .instantiate_struct_from_ast_args(s_idx, args, span)
                .map(Ty::Struct)
                .unwrap_or(Ty::Error);
        }
        if let Some(e_idx) = self.lookup_generic_enum_checked(target_mod, name, name_span) {
            return self
                .instantiate_enum_from_ast_args(e_idx, args, span)
                .map(Ty::Enum)
                .unwrap_or(Ty::Error);
        }
        self.diags.error(
            "E0031",
            name_span,
            format!("unknown generic type '{}'", self.interner.resolve(name)),
        );
        Ty::Error
    }

    fn instantiate_type_alias(
        &mut self,
        template_idx: usize,
        args: &[GenericArg],
        span: Span,
    ) -> Ty {
        if self.mono_depth >= 64 {
            self.diags.error(
                "E0039",
                span,
                "generic instantiation recursion limit exceeded",
            );
            return Ty::Error;
        }
        let Item::TypeAlias(ta) = &self.ast.items[template_idx] else {
            return Ty::Error;
        };
        let params = ta.generic_params.clone();
        let ta_ty = ta.ty;
        let owner = self.interner.resolve(ta.name).to_owned();
        let Some(mono_args) = self.resolve_generic_args(&params, args, &owner, span) else {
            return Ty::Error;
        };
        let prev_mod = self.current_mod;
        let prev_ty = std::mem::take(&mut self.active_type_params);
        let prev_const = std::mem::take(&mut self.active_const_params);
        self.current_mod = self.item_mod(template_idx);
        self.mono_depth += 1;
        for (p, a) in params.iter().zip(mono_args.iter()) {
            match a {
                MonoArg::Ty(t) => {
                    self.active_type_params.insert(p.name, t.clone());
                }
                MonoArg::Const(v) => {
                    self.active_const_params.insert(p.name, *v);
                }
            }
        }
        let resolved = self.resolve_type(ta_ty);
        self.mono_depth -= 1;
        self.active_type_params = prev_ty;
        self.active_const_params = prev_const;
        self.current_mod = prev_mod;
        resolved
    }

    fn instantiate_struct_from_ast_args(
        &mut self,
        template_idx: usize,
        args: &[GenericArg],
        span: Span,
    ) -> Option<usize> {
        let Item::Struct(s) = &self.ast.items[template_idx] else {
            return None;
        };
        let params = s.generic_params.clone();
        let owner = self.interner.resolve(s.name).to_owned();
        let mono_args = self.resolve_generic_args(&params, args, &owner, span)?;
        Some(self.instantiate_struct(template_idx, mono_args, span))
    }

    fn instantiate_struct(
        &mut self,
        template_idx: usize,
        mono_args: Vec<MonoArg>,
        span: Span,
    ) -> usize {
        let key = (template_idx, mono_args.clone());
        if let Some(&idx) = self.mono_structs.get(&key) {
            return idx;
        }
        if self.mono_depth >= 64 {
            self.diags.error(
                "E0039",
                span,
                "generic instantiation recursion limit exceeded",
            );
            return 0;
        }
        let Item::Struct(s) = &self.ast.items[template_idx] else {
            return 0;
        };
        let s_clone = s.clone();
        let mod_id = self.item_mod(template_idx);
        let base_name = self.interner.resolve(s_clone.name).to_owned();
        let mangled = self.mangle_mono_name(&base_name, &mono_args);
        let (packed, transparent, linear, endian, forced_align, bitfield_width) =
            self.parse_struct_header_attrs(&s_clone);

        let idx = self.structs.len();
        self.structs.push(ResolvedStruct {
            module: mod_id,
            exported: s_clone.exported,
            name: s_clone.name,
            mono_name: Some(mangled),
            packed,
            transparent,
            linear,
            endian,
            align: forced_align,
            tail_pad: 0,
            bitfield_width,
            bitfields: HashMap::new(),
            bitfield_exported: HashMap::new(),
            fields: Vec::new(),
            field_exported: Vec::new(),
            field_index: HashMap::new(),
        });
        self.mono_structs.insert(key, idx);
        self.mono_struct_origin
            .insert(idx, (template_idx, mono_args.clone()));

        let prev_mod = self.current_mod;
        let prev_ty = std::mem::take(&mut self.active_type_params);
        let prev_const = std::mem::take(&mut self.active_const_params);
        self.current_mod = mod_id;
        self.mono_depth += 1;
        for (p, a) in s_clone.generic_params.iter().zip(mono_args.iter()) {
            match a {
                MonoArg::Ty(t) => {
                    self.active_type_params.insert(p.name, t.clone());
                }
                MonoArg::Const(v) => {
                    self.active_const_params.insert(p.name, *v);
                }
            }
        }

        self.collect_struct_by_idx(idx, &s_clone);
        self.compute_struct_tail_pad(idx);
        self.validate_struct_layout_attrs_by_idx(idx, &s_clone);

        if !self.structs[idx].linear {
            let lin_field = self.structs[idx]
                .fields
                .iter()
                .enumerate()
                .find(|(_, (_, ft))| self.is_linear_ty(ft))
                .map(|(fi, (fs, ft))| (fi, *fs, ft.clone()));
            if let Some((fi, fsym, fty)) = lin_field {
                let has_linear_arg = mono_args
                    .iter()
                    .any(|a| matches!(a, MonoArg::Ty(t) if self.is_linear_ty(t)));
                if !has_linear_arg {
                    let fspan = s_clone
                        .fields
                        .get(fi)
                        .map(|f| f.span)
                        .unwrap_or(s_clone.name_span);
                    self.diags.push(
                        Diagnostic::error(
                            "E0701",
                            fspan,
                            format!(
                                "struct '{}' contains linear field '{}' of type '{}' and must be annotated '@linear'",
                                self.interner.resolve(s_clone.name),
                                self.interner.resolve(fsym),
                                self.display_ty_named(&fty)
                            ),
                        )
                        .with_note("add '@linear' above the struct declaration"),
                    );
                }
                self.structs[idx].linear = true;
            }
        }

        self.mono_depth -= 1;
        self.active_type_params = prev_ty;
        self.active_const_params = prev_const;
        self.current_mod = prev_mod;
        idx
    }

    fn instantiate_enum_from_ast_args(
        &mut self,
        template_idx: usize,
        args: &[GenericArg],
        span: Span,
    ) -> Option<usize> {
        let Item::Enum(e) = &self.ast.items[template_idx] else {
            return None;
        };
        let params = e.generic_params.clone();
        let owner = self.interner.resolve(e.name).to_owned();
        let mono_args = self.resolve_generic_args(&params, args, &owner, span)?;
        Some(self.instantiate_enum(template_idx, mono_args, span))
    }

    fn instantiate_enum(
        &mut self,
        template_idx: usize,
        mono_args: Vec<MonoArg>,
        span: Span,
    ) -> usize {
        let key = (template_idx, mono_args.clone());
        if let Some(&idx) = self.mono_enums.get(&key) {
            return idx;
        }
        if self.mono_depth >= 64 {
            self.diags.error(
                "E0039",
                span,
                "generic instantiation recursion limit exceeded",
            );
            return 0;
        }
        let Item::Enum(e) = &self.ast.items[template_idx] else {
            return 0;
        };
        let e_clone = e.clone();
        let mod_id = self.item_mod(template_idx);
        let base_name = self.interner.resolve(e_clone.name).to_owned();
        let mangled = self.mangle_mono_name(&base_name, &mono_args);

        let linear = self.parse_enum_header_attrs(&e_clone);
        let idx = self.enums.len();
        self.enums.push(ResolvedEnum {
            module: mod_id,
            exported: e_clone.exported,
            name: e_clone.name,
            mono_name: Some(mangled),
            linear,
            backing_ty: Ty::U8,
            is_tagged: false,
            payload_size: 0,
            payload_align: 1,
            variants: HashMap::new(),
            variant_payloads: HashMap::new(),
        });
        self.mono_enums.insert(key, idx);
        self.mono_enum_origin
            .insert(idx, (template_idx, mono_args.clone()));

        let prev_mod = self.current_mod;
        let prev_ty = std::mem::take(&mut self.active_type_params);
        let prev_const = std::mem::take(&mut self.active_const_params);
        self.current_mod = mod_id;
        self.mono_depth += 1;
        for (p, a) in e_clone.generic_params.iter().zip(mono_args.iter()) {
            match a {
                MonoArg::Ty(t) => {
                    self.active_type_params.insert(p.name, t.clone());
                }
                MonoArg::Const(v) => {
                    self.active_const_params.insert(p.name, *v);
                }
            }
        }

        self.collect_enum_by_idx(idx, &e_clone);
        self.compute_enum_payload_layout(idx);

        if !self.enums[idx].linear {
            let lin_var = e_clone.variants.iter().find_map(|v| {
                self.enums[idx]
                    .variant_payloads
                    .get(&v.name)
                    .filter(|pt| self.is_linear_ty(pt))
                    .map(|pt| (v.name, v.span, pt.clone()))
            });
            if let Some((vsym, vspan, pty)) = lin_var {
                let has_linear_arg = mono_args
                    .iter()
                    .any(|a| matches!(a, MonoArg::Ty(t) if self.is_linear_ty(t)));
                if !has_linear_arg {
                    self.diags.push(
                        Diagnostic::error(
                            "E0701",
                            vspan,
                            format!(
                                "enum '{}' contains linear variant '{}' of type '{}' and must be annotated '@linear'",
                                self.interner.resolve(e_clone.name),
                                self.interner.resolve(vsym),
                                self.display_ty_named(&pty)
                            ),
                        )
                        .with_note("add '@linear' above the enum declaration"),
                    );
                }
                self.enums[idx].linear = true;
            }
        }

        self.mono_depth -= 1;
        self.active_type_params = prev_ty;
        self.active_const_params = prev_const;
        self.current_mod = prev_mod;
        idx
    }

    fn instantiate_fn(
        &mut self,
        template_idx: usize,
        mono_args: Vec<MonoArg>,
        span: Span,
    ) -> usize {
        let key = (template_idx, mono_args.clone());
        if let Some(&fid) = self.mono_fns.get(&key) {
            return fid;
        }
        if self.mono_depth >= 64 {
            self.diags.error(
                "E0039",
                span,
                "generic instantiation recursion limit exceeded",
            );
            return 0;
        }
        let Item::Fn(f) = &self.ast.items[template_idx] else {
            return 0;
        };
        let f_clone = f.clone();
        let mod_id = self.item_mod(template_idx);
        let raw_name = self.interner.resolve(f_clone.name).to_owned();
        let mangled = self.mangle_mono_name(&raw_name, &mono_args);
        let link_name = if mod_id == ModuleId(0) {
            mangled
        } else {
            format!("m{}__{mangled}", mod_id.0)
        };

        let mut meta = FnEffects {
            is_mono_generic: true,
            ..FnEffects::default()
        };
        for attr in &f_clone.attrs {
            match &attr.kind {
                AttrKind::NoFp => {
                    meta.effects.no_fp = true;
                    meta.explicit_no_fp = true;
                }
                AttrKind::IrqSafe => {
                    meta.effects.irq_safe = true;
                    meta.effects.no_fp = true;
                    meta.effects.no_alloc = true;
                    meta.explicit_irq_safe = true;
                    meta.explicit_no_fp = true;
                }
                AttrKind::NoAlloc => {
                    meta.effects.no_alloc = true;
                    meta.explicit_no_alloc = true;
                }
                AttrKind::Alloc => meta.is_alloc = true,
                AttrKind::Effect(tags) => {
                    for (t, _) in tags {
                        meta.custom_effects.insert(t.clone());
                    }
                }
                AttrKind::Forbid(tags) => {
                    for (t, _) in tags {
                        meta.custom_forbids.insert(t.clone());
                    }
                }
                AttrKind::Requires(tags) => {
                    for (t, _) in tags {
                        meta.custom_requires.insert(t.clone());
                        meta.explicit_custom_requires.insert(t.clone());
                    }
                }
                AttrKind::Provides(tags) => {
                    for (t, _) in tags {
                        meta.custom_provides.insert(t.clone());
                    }
                }
                AttrKind::Allow(AllowRule::Recursion { max_depth }) => {
                    meta.allow_recursion = true;
                    if max_depth.is_some() {
                        meta.recursion_max_depth = *max_depth;
                    }
                }
                AttrKind::Allow(AllowRule::IrqRace) => meta.allow_irq_race = true,
                AttrKind::Section(s) if !s.is_empty() => meta.section = Some(s.clone()),
                _ => {
                    self.diags.error(
                        "E0014",
                        attr.span,
                        "unsupported attribute on generic function",
                    );
                }
            }
        }
        if meta.is_alloc && (meta.effects.no_alloc || meta.effects.irq_safe) {
            self.diags.error(
                "E0303",
                f_clone.span,
                format!(
                    "'@alloc' function '{}' cannot also be '@no_alloc' or '@irq_safe'",
                    self.interner.resolve(f_clone.name)
                ),
            );
        }
        self.validate_custom_effect_meta(&meta, &raw_name, f_clone.span);

        let prev_mod = self.current_mod;
        let prev_ty = std::mem::take(&mut self.active_type_params);
        let prev_const = std::mem::take(&mut self.active_const_params);
        self.current_mod = mod_id;
        self.mono_depth += 1;
        let mut type_params = Vec::new();
        let mut const_params = Vec::new();
        for (p, a) in f_clone.generic_params.iter().zip(mono_args.iter()) {
            match a {
                MonoArg::Ty(t) => {
                    self.active_type_params.insert(p.name, t.clone());
                    type_params.push((p.name, t.clone()));
                }
                MonoArg::Const(v) => {
                    self.active_const_params.insert(p.name, *v);
                    const_params.push((p.name, *v));
                }
            }
        }

        let mut params = Vec::with_capacity(f_clone.params.len());
        let mut sig_has_fp = false;
        for p in &f_clone.params {
            let p_ty = self.resolve_type(p.ty);
            if self.ty_contains_float(&p_ty) {
                sig_has_fp = true;
                if meta.explicit_no_fp {
                    self.diags.error(
                        "E0304",
                        p.span,
                        format!(
                            "floating-point parameter type '{}' is forbidden in '@no_fp' / '@irq_safe' function '{}'",
                            p_ty.display(),
                            raw_name
                        ),
                    );
                }
            }
            params.push((p.name, p_ty));
        }
        let ret_ty = f_clone
            .ret_ty
            .map(|id| self.resolve_type(id))
            .unwrap_or(Ty::Unit);
        if self.ty_contains_float(&ret_ty) {
            sig_has_fp = true;
            if meta.explicit_no_fp {
                self.diags.error(
                    "E0304",
                    f_clone.name_span,
                    format!(
                        "floating-point return type '{}' is forbidden in '@no_fp' / '@irq_safe' function '{}'",
                        ret_ty.display(),
                        raw_name
                    ),
                );
            }
        }

        self.mono_depth -= 1;
        self.active_type_params = prev_ty;
        self.active_const_params = prev_const;
        self.current_mod = prev_mod;

        let fn_id = self.fn_sigs.len();
        if sig_has_fp {
            self.fn_uses_fp.insert(fn_id);
        }
        self.fn_sigs.push(FnSig {
            id: fn_id,
            module: mod_id,
            exported: f_clone.exported,
            name: f_clone.name,
            link_name,
            params,
            ret_ty,
            meta,
            span: f_clone.span,
        });
        self.mono_fns.insert(key, fn_id);
        self.pending_mono_fns.push(PendingMonoFn {
            template_item_idx: template_idx,
            method_idx: None,
            fn_id,
            module: mod_id,
            type_params,
            const_params,
            impl_target: None,
        });
        fn_id
    }

    fn resolve_or_instantiate_impl_method(
        &mut self,
        target: ImplTarget,
        method: SymbolId,
        explicit_method_args: &[GenericArg],
        arg_tys: &[Ty],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<usize> {
        // Fast path: non-generic method already registered on this concrete target.
        if explicit_method_args.is_empty() {
            let existing = match target {
                ImplTarget::Struct(si) => self.impl_methods.get(&(si, method)).copied(),
                ImplTarget::Enum(ei) => self.enum_impl_methods.get(&(ei, method)).copied(),
            };
            if let Some(fid) = existing {
                return Some(fid);
            }
        }

        // Look up defining module, base type name, and target generic arguments (if monomorphized).
        let (decl_mod, target_sym, target_mangled, target_mono_args): (
            ModuleId,
            SymbolId,
            String,
            Vec<MonoArg>,
        ) = match target {
            ImplTarget::Struct(si) => {
                let st = &self.structs[si];
                let tname = st
                    .mono_name
                    .clone()
                    .unwrap_or_else(|| self.interner.resolve(st.name).to_owned());
                let targs = self
                    .mono_struct_origin
                    .get(&si)
                    .map(|(_, a)| a.clone())
                    .unwrap_or_default();
                (st.module, st.name, tname, targs)
            }
            ImplTarget::Enum(ei) => {
                let en = &self.enums[ei];
                let tname = en
                    .mono_name
                    .clone()
                    .unwrap_or_else(|| self.interner.resolve(en.name).to_owned());
                let targs = self
                    .mono_enum_origin
                    .get(&ei)
                    .map(|(_, a)| a.clone())
                    .unwrap_or_default();
                (en.module, en.name, tname, targs)
            }
        };

        let impl_indices = self.generic_impls.get(&(decl_mod, target_sym))?.clone();
        let mut found: Option<(usize, usize)> = None;
        for imp_idx in impl_indices {
            if let Item::Impl(imp) = &self.ast.items[imp_idx] {
                for (m_idx, m) in imp.methods.iter().enumerate() {
                    if m.name == method {
                        found = Some((imp_idx, m_idx));
                        break;
                    }
                }
            }
            if found.is_some() {
                break;
            }
        }
        let (imp_idx, m_idx) = found?;
        let Item::Impl(imp) = &self.ast.items[imp_idx] else {
            return None;
        };
        let imp_params = imp.generic_params.clone();
        let f_clone = imp.methods[m_idx].clone();
        let method_params = f_clone.generic_params.clone();

        // Bind impl generic params positionally from target's concrete mono args.
        let mut type_params: Vec<(SymbolId, Ty)> = Vec::new();
        let mut const_params: Vec<(SymbolId, u64)> = Vec::new();
        let mut combined_args: Vec<MonoArg> = Vec::new();
        for (p, a) in imp_params.iter().zip(target_mono_args.iter()) {
            combined_args.push(a.clone());
            match a {
                MonoArg::Ty(t) => type_params.push((p.name, t.clone())),
                MonoArg::Const(v) => const_params.push((p.name, *v)),
            }
        }

        // Bind method-level generic params (explicit turbofish or inferred from args/expected).
        if !method_params.is_empty() {
            let mname = self.interner.resolve(method).to_owned();
            let method_mono_args = if !explicit_method_args.is_empty() {
                self.resolve_generic_args(&method_params, explicit_method_args, &mname, span)?
            } else {
                // Skip receiver param when unifying explicit call args
                let has_recv = f_clone.params.first().is_some_and(|p| {
                    matches!(
                        self.ast.ty(p.ty).kind,
                        TypeKind::SelfVal | TypeKind::SelfRef { .. }
                    )
                });
                let param_slice = if has_recv {
                    &f_clone.params[1..]
                } else {
                    &f_clone.params[..]
                };
                self.infer_generic_params_from_call(
                    &method_params,
                    param_slice,
                    f_clone.ret_ty,
                    arg_tys,
                    expected,
                    &mname,
                    span,
                )?
            };
            for (p, a) in method_params.iter().zip(method_mono_args.iter()) {
                combined_args.push(a.clone());
                match a {
                    MonoArg::Ty(t) => type_params.push((p.name, t.clone())),
                    MonoArg::Const(v) => const_params.push((p.name, *v)),
                }
            }
        } else if !explicit_method_args.is_empty() {
            self.diags.error(
                "E0039",
                span,
                format!(
                    "method '{}' takes no generic arguments",
                    self.interner.resolve(method)
                ),
            );
            return None;
        }

        let cache_key = (imp_idx, m_idx, combined_args.clone());
        if let Some(&fid) = self.mono_methods.get(&cache_key) {
            return Some(fid);
        }

        let raw_name = self.interner.resolve(f_clone.name).to_owned();
        let method_suffix = if method_params.is_empty() {
            raw_name.clone()
        } else {
            let m_only = &combined_args[imp_params.len()..];
            self.mangle_mono_name(&raw_name, m_only)
        };
        let link_name = if decl_mod == ModuleId(0) {
            format!("{target_mangled}__{method_suffix}")
        } else {
            format!("m{}__{target_mangled}__{method_suffix}", decl_mod.0)
        };

        let mut meta = FnEffects {
            is_mono_generic: true,
            ..FnEffects::default()
        };
        for attr in &f_clone.attrs {
            match &attr.kind {
                AttrKind::NoFp => {
                    meta.effects.no_fp = true;
                    meta.explicit_no_fp = true;
                }
                AttrKind::IrqSafe => {
                    meta.effects.irq_safe = true;
                    meta.effects.no_fp = true;
                    meta.effects.no_alloc = true;
                    meta.explicit_irq_safe = true;
                    meta.explicit_no_fp = true;
                }
                AttrKind::NoAlloc => {
                    meta.effects.no_alloc = true;
                    meta.explicit_no_alloc = true;
                }
                AttrKind::Alloc => meta.is_alloc = true,
                AttrKind::Effect(tags) => {
                    for (t, _) in tags {
                        meta.custom_effects.insert(t.clone());
                    }
                }
                AttrKind::Forbid(tags) => {
                    for (t, _) in tags {
                        meta.custom_forbids.insert(t.clone());
                    }
                }
                AttrKind::Requires(tags) => {
                    for (t, _) in tags {
                        meta.custom_requires.insert(t.clone());
                        meta.explicit_custom_requires.insert(t.clone());
                    }
                }
                AttrKind::Provides(tags) => {
                    for (t, _) in tags {
                        meta.custom_provides.insert(t.clone());
                    }
                }
                AttrKind::Allow(AllowRule::Recursion { max_depth }) => {
                    meta.allow_recursion = true;
                    if max_depth.is_some() {
                        meta.recursion_max_depth = *max_depth;
                    }
                }
                AttrKind::Allow(AllowRule::IrqRace) => meta.allow_irq_race = true,
                AttrKind::Section(s) if !s.is_empty() => meta.section = Some(s.clone()),
                _ => {
                    self.diags
                        .error("E0014", attr.span, "unsupported attribute on 'impl' method");
                }
            }
        }
        if meta.is_alloc && (meta.effects.no_alloc || meta.effects.irq_safe) {
            self.diags.error(
                "E0303",
                f_clone.span,
                format!(
                    "'@alloc' method '{}' cannot also be '@no_alloc' or '@irq_safe'",
                    self.interner.resolve(f_clone.name)
                ),
            );
        }
        self.validate_custom_effect_meta(&meta, &raw_name, f_clone.span);

        let receiver = if let Some(first) = f_clone.params.first() {
            match self.ast.ty(first.ty).kind {
                TypeKind::SelfVal => MethodReceiver::Value,
                TypeKind::SelfRef { mutable: false } => MethodReceiver::RefConst,
                TypeKind::SelfRef { mutable: true } => MethodReceiver::RefMut,
                _ => MethodReceiver::None,
            }
        } else {
            MethodReceiver::None
        };

        let prev_mod = self.current_mod;
        let prev_impl = self.current_impl_target;
        let prev_ty = std::mem::take(&mut self.active_type_params);
        let prev_const = std::mem::take(&mut self.active_const_params);
        self.current_mod = decl_mod;
        self.current_impl_target = Some(target);
        for (k, v) in &type_params {
            self.active_type_params.insert(*k, v.clone());
        }
        for (k, v) in &const_params {
            self.active_const_params.insert(*k, *v);
        }

        let mut params = Vec::with_capacity(f_clone.params.len());
        let mut sig_has_fp = false;
        for p in &f_clone.params {
            let p_ty = self.resolve_type(p.ty);
            if self.ty_contains_float(&p_ty) {
                sig_has_fp = true;
                if meta.explicit_no_fp {
                    self.diags.error(
                        "E0304",
                        p.span,
                        format!(
                            "floating-point parameter type '{}' is forbidden in '@no_fp' / '@irq_safe' method '{}'",
                            p_ty.display(),
                            raw_name
                        ),
                    );
                }
            }
            params.push((p.name, p_ty));
        }
        let ret_ty = f_clone
            .ret_ty
            .map(|id| self.resolve_type(id))
            .unwrap_or(Ty::Unit);
        if self.ty_contains_float(&ret_ty) {
            sig_has_fp = true;
            if meta.explicit_no_fp {
                self.diags.error(
                    "E0304",
                    f_clone.name_span,
                    format!(
                        "floating-point return type '{}' is forbidden in '@no_fp' / '@irq_safe' method '{}'",
                        ret_ty.display(),
                        raw_name
                    ),
                );
            }
        }

        self.active_type_params = prev_ty;
        self.active_const_params = prev_const;
        self.current_impl_target = prev_impl;
        self.current_mod = prev_mod;

        let fn_id = self.fn_sigs.len();
        if sig_has_fp {
            self.fn_uses_fp.insert(fn_id);
        }
        self.fn_sigs.push(FnSig {
            id: fn_id,
            module: decl_mod,
            exported: f_clone.exported,
            name: f_clone.name,
            link_name,
            params,
            ret_ty,
            meta,
            span: f_clone.span,
        });
        self.method_receivers.insert(fn_id, receiver);
        self.mono_methods.insert(cache_key, fn_id);
        if method_params.is_empty() {
            match target {
                ImplTarget::Struct(si) => {
                    self.impl_methods.insert((si, method), fn_id);
                }
                ImplTarget::Enum(ei) => {
                    self.enum_impl_methods.insert((ei, method), fn_id);
                }
            }
        }
        self.pending_mono_fns.push(PendingMonoFn {
            template_item_idx: imp_idx,
            method_idx: Some(m_idx),
            fn_id,
            module: decl_mod,
            type_params,
            const_params,
            impl_target: Some(target),
        });
        Some(fn_id)
    }

    fn unify_ast_ty(
        &self,
        ast_ty: TypeId,
        concrete: &Ty,
        param_map: &HashMap<SymbolId, (usize, GenericParamKind)>,
        inferred: &mut [Option<MonoArg>],
    ) {
        if matches!(concrete, Ty::Error | Ty::IntLit | Ty::FloatLit) {
            return;
        }
        match &self.ast.ty(ast_ty).kind {
            TypeKind::Named(sym) => {
                if let Some(&(idx, GenericParamKind::Type)) = param_map.get(sym)
                    && inferred[idx].is_none()
                {
                    inferred[idx] = Some(MonoArg::Ty(concrete.clone()));
                }
            }
            TypeKind::Ptr { elem, .. } => {
                if let Ty::Ptr { elem: ce, .. } = concrete {
                    self.unify_ast_ty(*elem, ce, param_map, inferred);
                }
            }
            TypeKind::Slice { elem, .. } => {
                if let Ty::Slice { elem: ce, .. } = concrete {
                    self.unify_ast_ty(*elem, ce, param_map, inferred);
                }
            }
            TypeKind::FnPtr { params, ret_ty, .. } => {
                if let Ty::FnPtr {
                    params: cp,
                    ret: cr,
                    ..
                } = concrete
                    && params.len() == cp.len()
                {
                    for (ap, cparam) in params.iter().zip(cp.iter()) {
                        self.unify_ast_ty(*ap, cparam, param_map, inferred);
                    }
                    if let Some(rt) = ret_ty {
                        self.unify_ast_ty(*rt, cr, param_map, inferred);
                    }
                }
            }
            TypeKind::Array { elem, len } => {
                if let Ty::Array {
                    elem: ce,
                    len: clen,
                } = concrete
                {
                    self.unify_ast_ty(*elem, ce, param_map, inferred);
                    if let ExprKind::Ident(sym) = self.ast.expr(*len).kind
                        && let Some(&(idx, GenericParamKind::ConstUsize)) = param_map.get(&sym)
                        && inferred[idx].is_none()
                    {
                        inferred[idx] = Some(MonoArg::Const(*clen));
                    }
                }
            }
            TypeKind::Generic { name, args, .. } => {
                if self.interner.resolve(*name) == "MaybeUninit"
                    && args.len() == 1
                    && let GenericArg::Type(tid) = args[0]
                    && let Ty::MaybeUninit(ci) = concrete
                {
                    self.unify_ast_ty(tid, ci, param_map, inferred);
                    return;
                }
                let origin_args = match concrete {
                    Ty::Struct(si) => self.mono_struct_origin.get(si).map(|(_, a)| a.as_slice()),
                    Ty::Enum(ei) => self.mono_enum_origin.get(ei).map(|(_, a)| a.as_slice()),
                    _ => None,
                };
                if let Some(oargs) = origin_args {
                    for (ga, oa) in args.iter().zip(oargs.iter()) {
                        match (ga, oa) {
                            (GenericArg::Type(tid), MonoArg::Ty(ct)) => {
                                self.unify_ast_ty(*tid, ct, param_map, inferred);
                            }
                            (GenericArg::Type(tid), MonoArg::Const(cv)) => {
                                if let TypeKind::Named(sym) = self.ast.ty(*tid).kind
                                    && let Some(&(idx, GenericParamKind::ConstUsize)) =
                                        param_map.get(&sym)
                                    && inferred[idx].is_none()
                                {
                                    inferred[idx] = Some(MonoArg::Const(*cv));
                                }
                            }
                            (GenericArg::Const(eid), MonoArg::Const(cv)) => {
                                if let ExprKind::Ident(sym) = self.ast.expr(*eid).kind
                                    && let Some(&(idx, GenericParamKind::ConstUsize)) =
                                        param_map.get(&sym)
                                    && inferred[idx].is_none()
                                {
                                    inferred[idx] = Some(MonoArg::Const(*cv));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn infer_generic_params_from_call(
        &mut self,
        generic_params: &[GenericParam],
        formal_params: &[Param],
        formal_ret: Option<TypeId>,
        arg_tys: &[Ty],
        expected: Option<&Ty>,
        owner_name: &str,
        span: Span,
    ) -> Option<Vec<MonoArg>> {
        let mut param_map: HashMap<SymbolId, (usize, GenericParamKind)> = HashMap::new();
        for (i, p) in generic_params.iter().enumerate() {
            param_map.insert(p.name, (i, p.kind));
        }
        let mut inferred: Vec<Option<MonoArg>> = vec![None; generic_params.len()];
        for (fp, aty) in formal_params.iter().zip(arg_tys.iter()) {
            self.unify_ast_ty(fp.ty, aty, &param_map, &mut inferred);
        }
        if let (Some(ret_id), Some(exp)) = (formal_ret, expected) {
            self.unify_ast_ty(ret_id, exp, &param_map, &mut inferred);
        }
        let mut out = Vec::with_capacity(generic_params.len());
        for (i, slot) in inferred.into_iter().enumerate() {
            match slot {
                Some(a) => out.push(a),
                None => {
                    self.diags.push(
                        Diagnostic::error(
                            "E0039",
                            span,
                            format!(
                                "cannot infer generic parameter '{}' for '{owner_name}'",
                                self.interner.resolve(generic_params[i].name)
                            ),
                        )
                        .with_note("specify explicit generic arguments using '::<...>' or add a type annotation"),
                    );
                    return None;
                }
            }
        }
        Some(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn check_generic_fn_call(
        &mut self,
        id: ExprId,
        template_idx: usize,
        callee_span: Span,
        generic_args: &[GenericArg],
        args: &[ExprId],
        expected: Option<&Ty>,
        span: Span,
    ) -> Ty {
        let Item::Fn(f) = &self.ast.items[template_idx] else {
            return Ty::Error;
        };
        let gparams = f.generic_params.clone();
        let fparams = f.params.clone();
        let fret = f.ret_ty;
        let fname = self.interner.resolve(f.name).to_owned();

        let mono_args = if !generic_args.is_empty() {
            match self.resolve_generic_args(&gparams, generic_args, &fname, span) {
                Some(a) => a,
                None => {
                    for a in args {
                        self.check_expr(*a, None);
                    }
                    return Ty::Error;
                }
            }
        } else {
            let atys: Vec<Ty> = args.iter().map(|&a| self.check_expr(a, None)).collect();
            match self.infer_generic_params_from_call(
                &gparams, &fparams, fret, &atys, expected, &fname, span,
            ) {
                Some(a) => a,
                None => return Ty::Error,
            }
        };

        let fn_id = self.instantiate_fn(template_idx, mono_args, span);
        self.check_call_target(id, fn_id, callee_span, args, span)
    }

    #[allow(clippy::too_many_arguments)]
    fn check_path_call_expr(
        &mut self,
        id: ExprId,
        ns: Option<&(SymbolId, Span)>,
        base: SymbolId,
        base_span: Span,
        base_generic_args: &[GenericArg],
        member: SymbolId,
        member_span: Span,
        member_generic_args: &[GenericArg],
        args: &[ExprId],
        expected: Option<&Ty>,
        span: Span,
    ) -> Ty {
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
                    for a in args {
                        self.check_expr(*a, None);
                    }
                    return Ty::Error;
                }
            },
            None => None,
        };

        // Helper closure-style check for tagged enum variant constructor `Enum::Variant(payload)`
        let resolve_enum_variant_ctor = |this: &mut Self, enum_idx: usize| -> Option<Ty> {
            let ename = this.enums[enum_idx].name;
            let &val = this.enums[enum_idx].variants.get(&member)?;
            let tag = i128_to_raw_bits(val, &this.enums[enum_idx].backing_ty, this.ptr_bits);
            let Some(payload_ty) = this.enums[enum_idx].variant_payloads.get(&member).cloned()
            else {
                this.diags.error(
                    "E0075",
                    member_span,
                    format!(
                        "unit variant '{}::{}' does not take a payload",
                        this.interner.resolve(ename),
                        this.interner.resolve(member)
                    ),
                );
                for a in args {
                    this.check_expr(*a, None);
                }
                return Some(Ty::Error);
            };
            if args.len() != 1 {
                this.diags.error(
                    "E0066",
                    span,
                    format!(
                        "variant '{}::{}' expects 1 payload argument, found {}",
                        this.interner.resolve(ename),
                        this.interner.resolve(member),
                        args.len()
                    ),
                );
                for a in args {
                    this.check_expr(*a, None);
                }
                return Some(Ty::Error);
            }
            let aty = this.check_expr(args[0], Some(&payload_ty));
            this.expect_assignable(&payload_ty, &aty, this.ast.expr(args[0]).span);
            this.expr_volatile[id.0 as usize] = this.expr_volatile[args[0].0 as usize];
            this.expr_res[id.0 as usize] = ExprResolution::TaggedEnumInit {
                enum_idx,
                tag,
                payload_ty,
            };
            this.expr_types[id.0 as usize] = Ty::Enum(enum_idx);
            Some(Ty::Enum(enum_idx))
        };

        // -1. Built-in `MaybeUninit::uninit()` / `MaybeUninit::zeroed()`
        if ns.is_none() && self.interner.resolve(base) == "MaybeUninit" {
            let mname = self.interner.resolve(member);
            if !matches!(mname, "uninit" | "zeroed") {
                self.diags.error(
                    "E0065",
                    member_span,
                    format!("'MaybeUninit' has no associated function '{mname}' (expected 'uninit' or 'zeroed')"),
                );
                for a in args {
                    self.check_expr(*a, None);
                }
                return Ty::Error;
            }
            if !args.is_empty() {
                self.diags.error(
                    "E0066",
                    span,
                    format!(
                        "'MaybeUninit::{mname}' takes 0 arguments, found {}",
                        args.len()
                    ),
                );
                for a in args {
                    self.check_expr(*a, None);
                }
                return Ty::Error;
            }
            let inner_ty = if !base_generic_args.is_empty() {
                if base_generic_args.len() != 1 {
                    self.diags.error(
                        "E0039",
                        span,
                        format!(
                            "'MaybeUninit' expects 1 type argument, found {}",
                            base_generic_args.len()
                        ),
                    );
                    return Ty::Error;
                }
                match base_generic_args[0] {
                    GenericArg::Type(tid) => self.resolve_type(tid),
                    GenericArg::Const(eid) => {
                        self.diags.error(
                            "E0039",
                            self.ast.expr(eid).span,
                            "expected type argument for 'MaybeUninit<T>'",
                        );
                        return Ty::Error;
                    }
                }
            } else if let Some(Ty::MaybeUninit(inner)) = expected {
                inner.as_ref().clone()
            } else {
                self.diags.push(
                    Diagnostic::error(
                        "E0039",
                        span,
                        format!("cannot infer type parameter 'T' for 'MaybeUninit::{mname}()'"),
                    )
                    .with_note("specify 'MaybeUninit::<T>::uninit()' or add a type annotation"),
                );
                return Ty::Error;
            };
            self.check_fp_allowed(&inner_ty, span);
            if self.is_linear_ty(&inner_ty) {
                self.diags.push(
                    Diagnostic::error(
                        "E0702",
                        span,
                        format!(
                            "linear type '{}' cannot be wrapped in 'MaybeUninit'",
                            self.display_ty_named(&inner_ty)
                        ),
                    )
                    .with_note("'MaybeUninit' bypasses linear consumption tracking"),
                );
            }
            self.expr_res[id.0 as usize] = if mname == "uninit" {
                ExprResolution::MaybeUninitUninit(inner_ty.clone())
            } else {
                ExprResolution::MaybeUninitZeroed(inner_ty.clone())
            };
            let full = Ty::MaybeUninit(Box::new(inner_ty));
            self.expr_types[id.0 as usize] = full.clone();
            return full;
        }

        // 0. `Self::member(...)` inside an `impl` block
        if ns.is_none()
            && base_generic_args.is_empty()
            && self.interner.resolve(base) == "Self"
            && let Some(target) = self.current_impl_target
        {
            if let ImplTarget::Enum(eidx) = target
                && self.enums[eidx].variants.contains_key(&member)
                && let Some(ty) = resolve_enum_variant_ctor(self, eidx)
            {
                return ty;
            }
            return self.check_assoc_fn_call(
                id,
                target,
                member,
                member_span,
                member_generic_args,
                args,
                expected,
                span,
            );
        }

        // 1. Concrete enum variant constructor or enum associated function
        if base_generic_args.is_empty()
            && let Some(enum_idx) = self.lookup_enum(target_mod, base)
        {
            if self.enums[enum_idx].variants.contains_key(&member)
                && let Some(ty) = resolve_enum_variant_ctor(self, enum_idx)
            {
                return ty;
            }
            if self.enum_impl_methods.contains_key(&(enum_idx, member))
                || self.has_generic_impl_method(ImplTarget::Enum(enum_idx), member)
            {
                return self.check_assoc_fn_call(
                    id,
                    ImplTarget::Enum(enum_idx),
                    member,
                    member_span,
                    member_generic_args,
                    args,
                    expected,
                    span,
                );
            }
            self.diags.error(
                "E0075",
                member_span,
                format!(
                    "enum '{}' has no variant or associated function '{}'",
                    self.interner.resolve(self.enums[enum_idx].name),
                    self.interner.resolve(member)
                ),
            );
            for a in args {
                self.check_expr(*a, None);
            }
            return Ty::Error;
        }

        // 2. Generic enum variant constructor or generic enum associated function
        if let Some(enum_tmpl) = self.lookup_generic_enum_checked(target_mod, base, base_span) {
            let enum_idx_opt = if !base_generic_args.is_empty() {
                self.instantiate_enum_from_ast_args(enum_tmpl, base_generic_args, span)
            } else if let Some(Ty::Enum(exp_ei)) = expected
                && self
                    .mono_enum_origin
                    .get(exp_ei)
                    .is_some_and(|(t, _)| *t == enum_tmpl)
            {
                Some(*exp_ei)
            } else {
                // Try inferring generic args from variant payload argument
                let Item::Enum(e) = &self.ast.items[enum_tmpl] else {
                    return Ty::Error;
                };
                let gparams = e.generic_params.clone();
                let payload_tid = e
                    .variants
                    .iter()
                    .find(|v| v.name == member)
                    .and_then(|v| v.payload);
                if let (Some(ptid), Some(&arg0)) = (payload_tid, args.first()) {
                    let aty = self.check_expr(arg0, None);
                    let mut pmap = HashMap::new();
                    for (i, p) in gparams.iter().enumerate() {
                        pmap.insert(p.name, (i, p.kind));
                    }
                    let mut inf = vec![None; gparams.len()];
                    self.unify_ast_ty(ptid, &aty, &pmap, &mut inf);
                    if inf.iter().all(Option::is_some) {
                        let margs: Vec<MonoArg> = inf.into_iter().map(Option::unwrap).collect();
                        Some(self.instantiate_enum(enum_tmpl, margs, span))
                    } else {
                        self.diags.push(
                            Diagnostic::error(
                                "E0039",
                                span,
                                format!(
                                    "cannot infer generic arguments for '{}::{}'",
                                    self.interner.resolve(base),
                                    self.interner.resolve(member)
                                ),
                            )
                            .with_note("specify explicit arguments like 'Result::<u32, Err>::Ok(...)' or add a type annotation"),
                        );
                        return Ty::Error;
                    }
                } else {
                    self.diags.push(
                        Diagnostic::error(
                            "E0039",
                            span,
                            format!(
                                "cannot infer generic arguments for '{}::{}'",
                                self.interner.resolve(base),
                                self.interner.resolve(member)
                            ),
                        )
                        .with_note("specify explicit generic arguments using '::<...>' or add a type annotation"),
                    );
                    for a in args {
                        self.check_expr(*a, None);
                    }
                    return Ty::Error;
                }
            };
            let Some(enum_idx) = enum_idx_opt else {
                for a in args {
                    self.check_expr(*a, None);
                }
                return Ty::Error;
            };
            if self.enums[enum_idx].variants.contains_key(&member)
                && let Some(ty) = resolve_enum_variant_ctor(self, enum_idx)
            {
                return ty;
            }
            return self.check_assoc_fn_call(
                id,
                ImplTarget::Enum(enum_idx),
                member,
                member_span,
                member_generic_args,
                args,
                expected,
                span,
            );
        }

        // 3. Generic struct associated function `Ring::<u8, 64>::new()` or `let r: Ring<u8, 64> = Ring::new()`
        if let Some(st_tmpl) = self.lookup_generic_struct_checked(target_mod, base, base_span) {
            let sidx_opt = if !base_generic_args.is_empty() {
                self.instantiate_struct_from_ast_args(st_tmpl, base_generic_args, span)
            } else if let Some(Ty::Struct(exp_si)) = expected
                && self
                    .mono_struct_origin
                    .get(exp_si)
                    .is_some_and(|(t, _)| *t == st_tmpl)
            {
                Some(*exp_si)
            } else {
                // Try inferring struct's generic args from associated function parameters + args
                self.infer_generic_struct_from_assoc_call(st_tmpl, member, args, expected, span)
            };
            let Some(sidx) = sidx_opt else {
                for a in args {
                    self.check_expr(*a, None);
                }
                return Ty::Error;
            };
            return self.check_assoc_fn_call(
                id,
                ImplTarget::Struct(sidx),
                member,
                member_span,
                member_generic_args,
                args,
                expected,
                span,
            );
        }

        // 4. Concrete struct associated function (also via type alias)
        let target_opt = self
            .lookup_struct(target_mod, base)
            .map(ImplTarget::Struct)
            .or_else(|| match self.lookup_type_alias(target_mod, base) {
                Some(Ty::Struct(si)) => Some(ImplTarget::Struct(si)),
                Some(Ty::Enum(ei)) => Some(ImplTarget::Enum(ei)),
                _ => None,
            })
            .or_else(|| {
                self.lookup_struct_checked(target_mod, base, base_span)
                    .map(ImplTarget::Struct)
            })
            .or_else(|| {
                self.lookup_enum_checked(target_mod, base, base_span)
                    .map(ImplTarget::Enum)
            })
            .or_else(
                || match self.lookup_type_alias_checked(target_mod, base, base_span) {
                    Some(Ty::Struct(si)) => Some(ImplTarget::Struct(si)),
                    Some(Ty::Enum(ei)) => Some(ImplTarget::Enum(ei)),
                    _ => None,
                },
            );
        if let Some(target) = target_opt {
            if let ImplTarget::Enum(eidx) = target
                && self.enums[eidx].variants.contains_key(&member)
                && let Some(ty) = resolve_enum_variant_ctor(self, eidx)
            {
                return ty;
            }
            return self.check_assoc_fn_call(
                id,
                target,
                member,
                member_span,
                member_generic_args,
                args,
                expected,
                span,
            );
        }

        self.diags.error(
            "E0074",
            base_span,
            format!("unknown enum or struct '{}'", self.interner.resolve(base)),
        );
        for a in args {
            self.check_expr(*a, None);
        }
        Ty::Error
    }

    fn has_generic_impl_method(&self, target: ImplTarget, method: SymbolId) -> bool {
        let (decl_mod, target_sym) = match target {
            ImplTarget::Struct(si) => (self.structs[si].module, self.structs[si].name),
            ImplTarget::Enum(ei) => (self.enums[ei].module, self.enums[ei].name),
        };
        let Some(indices) = self.generic_impls.get(&(decl_mod, target_sym)) else {
            return false;
        };
        indices.iter().any(|&idx| {
            matches!(&self.ast.items[idx], Item::Impl(imp) if imp.methods.iter().any(|m| m.name == method))
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn check_assoc_fn_call(
        &mut self,
        id: ExprId,
        target: ImplTarget,
        member: SymbolId,
        member_span: Span,
        member_generic_args: &[GenericArg],
        args: &[ExprId],
        expected: Option<&Ty>,
        span: Span,
    ) -> Ty {
        let fn_id_opt = self
            .resolve_or_instantiate_impl_method(
                target,
                member,
                member_generic_args,
                &[],
                expected,
                member_span,
            )
            .or_else(|| {
                if member_generic_args.is_empty() && !args.is_empty() {
                    let atys: Vec<Ty> = args.iter().map(|&a| self.check_expr(a, None)).collect();
                    self.resolve_or_instantiate_impl_method(
                        target,
                        member,
                        member_generic_args,
                        &atys,
                        expected,
                        member_span,
                    )
                } else {
                    None
                }
            });
        if let Some(fn_id) = fn_id_opt {
            self.check_method_vis_target(target, fn_id, member_span);
            let rty = self.check_call_target(id, fn_id, member_span, args, span);
            self.expr_types[id.0 as usize] = rty.clone();
            return rty;
        }
        let tname = match target {
            ImplTarget::Struct(si) => self.interner.resolve(self.structs[si].name),
            ImplTarget::Enum(ei) => self.interner.resolve(self.enums[ei].name),
        };
        self.diags.error(
            "E0065",
            member_span,
            format!(
                "type '{tname}' has no associated function '{}'",
                self.interner.resolve(member)
            ),
        );
        for a in args {
            self.check_expr(*a, None);
        }
        Ty::Error
    }

    fn infer_generic_struct_from_lit(
        &mut self,
        tmpl_idx: usize,
        fields: &[(SymbolId, Span, ExprId)],
        span: Span,
    ) -> Option<usize> {
        let Item::Struct(s) = &self.ast.items[tmpl_idx] else {
            return None;
        };
        let gparams = s.generic_params.clone();
        let sfields = s.fields.clone();
        let sname = self.interner.resolve(s.name).to_owned();
        let mut pmap: HashMap<SymbolId, (usize, GenericParamKind)> = HashMap::new();
        for (i, p) in gparams.iter().enumerate() {
            pmap.insert(p.name, (i, p.kind));
        }
        let mut inferred: Vec<Option<MonoArg>> = vec![None; gparams.len()];
        for &(f_sym, _, f_expr) in fields {
            if let Some(sf) = sfields.iter().find(|f| f.name == f_sym) {
                let aty = self.check_expr(f_expr, None);
                self.unify_ast_ty(sf.ty, &aty, &pmap, &mut inferred);
            }
        }
        if inferred.iter().all(Option::is_some) {
            let margs: Vec<MonoArg> = inferred.into_iter().map(Option::unwrap).collect();
            Some(self.instantiate_struct(tmpl_idx, margs, span))
        } else {
            self.diags.push(
                Diagnostic::error(
                    "E0039",
                    span,
                    format!("cannot infer generic arguments for struct '{sname}' literal"),
                )
                .with_note("specify explicit generic arguments like 'Pair::<u8, u32> { ... }' or add a type annotation"),
            );
            None
        }
    }

    fn infer_generic_struct_from_assoc_call(
        &mut self,
        tmpl_idx: usize,
        member: SymbolId,
        args: &[ExprId],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<usize> {
        let Item::Struct(s) = &self.ast.items[tmpl_idx] else {
            return None;
        };
        let mod_id = self.item_mod(tmpl_idx);
        let sname_sym = s.name;
        let sname = self.interner.resolve(sname_sym).to_owned();
        let impl_indices = self.generic_impls.get(&(mod_id, sname_sym))?.clone();
        for imp_idx in impl_indices {
            let Item::Impl(imp) = &self.ast.items[imp_idx] else {
                continue;
            };
            let Some(m) = imp.methods.iter().find(|m| m.name == member) else {
                continue;
            };
            let gparams = imp.generic_params.clone();
            let fparams = m.params.clone();
            let fret = m.ret_ty;
            let atys: Vec<Ty> = args.iter().map(|&a| self.check_expr(a, None)).collect();
            let margs = self.infer_generic_params_from_call(
                &gparams, &fparams, fret, &atys, expected, &sname, span,
            )?;
            return Some(self.instantiate_struct(tmpl_idx, margs, span));
        }
        self.diags.push(
            Diagnostic::error(
                "E0039",
                span,
                format!(
                    "cannot infer generic arguments for '{sname}::{}'",
                    self.interner.resolve(member)
                ),
            )
            .with_note(
                "specify explicit generic arguments using '::<...>' or add a type annotation",
            ),
        );
        None
    }

    fn check_method_vis_target(&mut self, target: ImplTarget, fn_id: usize, span: Span) {
        let sig = &self.fn_sigs[fn_id];
        if sig.module != self.current_mod && !sig.exported {
            let mname = self.interner.resolve(sig.name).to_owned();
            let tname = match target {
                ImplTarget::Struct(si) => self.interner.resolve(self.structs[si].name).to_owned(),
                ImplTarget::Enum(ei) => self.interner.resolve(self.enums[ei].name).to_owned(),
            };
            let mod_name = self.module_display(sig.module).to_owned();
            self.diags.push(
                Diagnostic::error(
                    "E0085",
                    span,
                    format!("method '{mname}' of '{tname}' is private to module '{mod_name}'"),
                )
                .with_note("add 'pub' to the method to call it across modules"),
            );
        }
    }

    fn check_single_fn(&mut self, f: &FnDecl, fn_id: usize) {
        if f.is_extern {
            return;
        }
        {
            let sig = self.fn_sigs[fn_id].clone();

            self.current_mod = sig.module;
            self.current_fn = Some(fn_id);
            self.current_ret_ty = sig.ret_ty.clone();
            self.call_graph.entry(fn_id).or_default();
            self.fn_reads_volatile.entry(fn_id).or_insert(false);

            // @naked rule: body may only contain operand-free asm(...) statements
            if sig.meta.is_naked {
                let mut has_asm = false;
                for &stmt_id in &f.body {
                    match &self.ast.stmt(stmt_id).kind {
                        StmtKind::Asm { operands, .. } => {
                            has_asm = true;
                            if !operands.is_empty() {
                                self.diags.error(
                                    "E0301",
                                    self.ast.stmt(stmt_id).span,
                                    format!(
                                        "'@naked' function '{}' cannot use 'asm' operands (must emit zero allocas)",
                                        self.interner.resolve(f.name)
                                    ),
                                );
                            }
                        }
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
        if let Some(scope) = self.scopes.pop() {
            let mut unused: Vec<(Span, SymbolId)> = scope
                .into_iter()
                .filter(|(sym, info)| {
                    info.warn_unused
                        && !info.used
                        && !self.is_linear_ty(&info.ty)
                        && !self.interner.resolve(*sym).starts_with('_')
                })
                .map(|(sym, info)| (info.decl_span, sym))
                .collect();
            unused.sort_by_key(|(sp, _)| sp.start);
            for (sp, sym) in unused {
                self.diags.warning(
                    "W0001",
                    sp,
                    format!(
                        "unused local variable '{}' (prefix with '_' to silence)",
                        self.interner.resolve(sym)
                    ),
                );
            }
        }
    }

    fn define_var(&mut self, name: SymbolId, ty: Ty, mutable: bool) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(
                name,
                VarInfo {
                    ty,
                    mutable,
                    decl_critical_depth: self.critical_depth,
                    decl_span: Span::new(0, 0),
                    used: false,
                    warn_unused: false,
                },
            );
        }
    }

    fn define_local_var(&mut self, name: SymbolId, name_span: Span, ty: Ty, mutable: bool) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(
                name,
                VarInfo {
                    ty,
                    mutable,
                    decl_critical_depth: self.critical_depth,
                    decl_span: name_span,
                    used: false,
                    warn_unused: true,
                },
            );
        }
    }

    fn mark_var_used(&mut self, name: SymbolId) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(v) = scope.get_mut(&name) {
                v.used = true;
                return;
            }
        }
    }

    fn ty_contains_float(&self, ty: &Ty) -> bool {
        match ty {
            Ty::F32 | Ty::F64 | Ty::FloatLit => true,
            Ty::Array { elem, .. }
            | Ty::Slice { elem, .. }
            | Ty::Ptr { elem, .. }
            | Ty::MaybeUninit(elem) => self.ty_contains_float(elem),
            Ty::Struct(idx) => self.structs[*idx]
                .fields
                .iter()
                .any(|(_, fty)| self.ty_contains_float(fty)),
            Ty::Enum(idx) => self.enums[*idx]
                .variant_payloads
                .values()
                .any(|pty| self.ty_contains_float(pty)),
            _ => false,
        }
    }

    fn ty_contains_f64(&self, ty: &Ty) -> bool {
        match ty {
            Ty::F64 => true,
            Ty::Array { elem, .. }
            | Ty::Slice { elem, .. }
            | Ty::Ptr { elem, .. }
            | Ty::MaybeUninit(elem) => self.ty_contains_f64(elem),
            Ty::Struct(idx) => self.structs[*idx]
                .fields
                .iter()
                .any(|(_, fty)| self.ty_contains_f64(fty)),
            Ty::Enum(idx) => self.enums[*idx]
                .variant_payloads
                .values()
                .any(|pty| self.ty_contains_f64(pty)),
            _ => false,
        }
    }

    fn check_fp_allowed(&mut self, ty: &Ty, span: Span) {
        if !self.ty_contains_float(ty) {
            return;
        }
        if let Some(fid) = self.current_fn {
            self.fn_uses_fp.insert(fid);
        }
        if !self.has_fpu {
            self.diags.push(
                Diagnostic::error(
                    "E0304",
                    span,
                    format!(
                        "floating-point type '{}' requires a hardware FPU target (software float is forbidden)",
                        ty.display()
                    ),
                )
                .with_note(
                    "select a hardware-FPU board such as 'riscv64-qemu-virt-fp', 'aarch64-qemu-virt', or 'arm-cortex-m4f'",
                ),
            );
            return;
        }
        if self.ptr_bits < 64 && self.ty_contains_f64(ty) {
            self.diags.push(
                Diagnostic::error(
                    "E0304",
                    span,
                    "double-precision 'f64' is not supported in hardware on 32-bit FPU targets (would require software-float libcalls)",
                )
                .with_note("use single-precision 'f32' on 32-bit FPU boards such as 'arm-cortex-m4f'"),
            );
            return;
        }
        if let Some(fid) = self.current_fn
            && self.fn_sigs[fid].meta.effects.no_fp
        {
            let fname = self.interner.resolve(self.fn_sigs[fid].name).to_owned();
            self.diags.error(
                "E0304",
                span,
                format!(
                    "floating-point usage ('{}') is forbidden inside '@no_fp' / '@irq' / '@irq_safe' function '{fname}'",
                    ty.display()
                ),
            );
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
                name_span,
                mutable,
                ty,
                init,
            } => {
                let annotated = ty.map(|id| self.resolve_type(id));
                let init_ty = self.check_expr(*init, annotated.as_ref());
                let final_ty = match annotated {
                    Some(ann) => {
                        self.expect_assignable(&ann, &init_ty, self.ast.expr(*init).span);
                        if init_ty == Ty::FloatLit && ann.is_float() {
                            self.expr_types[init.0 as usize] = ann.clone();
                        }
                        ann
                    }
                    None => {
                        if init_ty == Ty::IntLit {
                            self.expr_types[init.0 as usize] = Ty::U64;
                            Ty::U64
                        } else if init_ty == Ty::FloatLit {
                            let def_fp = if self.ptr_bits < 64 { Ty::F32 } else { Ty::F64 };
                            self.expr_types[init.0 as usize] = def_fp.clone();
                            def_fp
                        } else {
                            init_ty
                        }
                    }
                };
                self.check_fp_allowed(&final_ty, span);
                self.define_local_var(*name, *name_span, final_ty, *mutable);
                false
            }
            StmtKind::LetDestructure {
                ns,
                name,
                name_span,
                fields,
                init,
            } => {
                self.check_let_destructure(stmt_id, *ns, *name, *name_span, fields, *init, span);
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
                if self.defer_depth > 0 {
                    self.diags.error(
                        "E0057",
                        span,
                        "'return' is not allowed inside a 'defer' block",
                    );
                }
                match opt {
                    Some(e) => {
                        let ty = self.check_expr(*e, Some(ret_ty));
                        self.expect_assignable(ret_ty, &ty, self.ast.expr(*e).span);
                        if self.expr_escapes_local(*e) {
                            self.diags.push(
                                Diagnostic::error(
                                    "E0501",
                                    self.ast.expr(*e).span,
                                    "cannot return pointer or slice referencing a local stack variable",
                                )
                                .with_note(
                                    "returning a reference to stack memory would dangle after return; use a 'static' global or caller-provided buffer instead",
                                ),
                            );
                        }
                        if self.critical_depth > 0
                            && let Some(sid) = self.expr_static_ptr_root(*e)
                        {
                            self.critical_ptr_escapes
                                .push((sid, self.ast.expr(*e).span));
                        }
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
                if self.critical_depth > 0 && timeout.is_none() {
                    self.diags.push(
                        Diagnostic::error(
                            "E0603",
                            span,
                            "unbounded 'wait' is forbidden inside a 'critical' block",
                        )
                        .with_note(
                            "interrupts are disabled inside 'critical', so waiting on an interrupt-driven condition would deadlock; use 'wait <cond> or <timeout> { ... }' or move 'wait' outside 'critical'",
                        ),
                    );
                }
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
            StmtKind::Critical { body } => {
                self.critical_depth += 1;
                self.push_scope();
                let diverges = self.check_block(body, ret_ty);
                self.pop_scope();
                self.critical_depth -= 1;
                diverges
            }
            StmtKind::EffectScope {
                provides,
                forbids,
                body,
            } => {
                let prov_set: BTreeSet<String> = provides.iter().map(|(s, _)| s.clone()).collect();
                let forb_set: BTreeSet<String> = forbids.iter().map(|(s, _)| s.clone()).collect();
                self.scope_provides_stack.push(prov_set);
                self.scope_forbids_stack.push(forb_set);
                self.push_scope();
                let diverges = self.check_block(body, ret_ty);
                self.pop_scope();
                self.scope_forbids_stack.pop();
                self.scope_provides_stack.pop();
                diverges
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
            StmtKind::Match { scrutinee, arms } => {
                let (resolved, diverges) = self.check_match_stmt(*scrutinee, arms, ret_ty, span);
                self.match_stmts.insert(stmt_id, resolved);
                diverges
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
            StmtKind::ForRange {
                var,
                start,
                end,
                body,
                ..
            } => {
                let st = self.check_expr(*start, None);
                let hint = if st != Ty::IntLit && st != Ty::Error {
                    Some(&st)
                } else {
                    None
                };
                let et = self.check_expr(*end, hint);
                let mut elem_ty = self.unify_numeric(&st, &et, *start, *end);
                if elem_ty == Ty::IntLit {
                    elem_ty = Ty::Usize;
                    self.expr_types[start.0 as usize] = Ty::Usize;
                    self.expr_types[end.0 as usize] = Ty::Usize;
                } else if !elem_ty.is_int() && st != Ty::Error && et != Ty::Error {
                    self.diags.error(
                        "E0056",
                        span,
                        format!(
                            "range 'for' bounds must be integers, found '{}' and '{}'",
                            st.display(),
                            et.display()
                        ),
                    );
                    elem_ty = Ty::Error;
                }
                self.for_range_tys.insert(stmt_id, elem_ty.clone());
                self.loop_depth += 1;
                self.push_scope();
                self.define_var(*var, elem_ty, false);
                self.check_block(body, ret_ty);
                self.pop_scope();
                self.loop_depth -= 1;
                false
            }
            StmtKind::Defer { body } => {
                let saved_loop = self.loop_depth;
                self.loop_depth = 0;
                self.defer_depth += 1;
                self.push_scope();
                self.check_block(body, ret_ty);
                self.pop_scope();
                self.defer_depth -= 1;
                self.loop_depth = saved_loop;
                false
            }
            StmtKind::StaticAssert { cond, message } => {
                self.check_static_assert(*cond, message.as_deref(), span);
                false
            }
            StmtKind::Break | StmtKind::Continue => {
                if self.loop_depth == 0 {
                    self.diags
                        .error("E0057", span, "'break'/'continue' outside of a loop");
                }
                true
            }
            StmtKind::Asm {
                template,
                operands,
                clobbers,
                options,
            } => self.check_asm_stmt(stmt_id, template, operands, clobbers, options, span),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_let_destructure(
        &mut self,
        stmt_id: StmtId,
        ns: Option<(SymbolId, Span)>,
        name: SymbolId,
        name_span: Span,
        fields: &[StructDestructureField],
        init: ExprId,
        span: Span,
    ) {
        let init_ty = self.check_expr(init, None);
        if init_ty == Ty::Error {
            return;
        }
        let Ty::Struct(struct_idx) = init_ty else {
            self.diags.error(
                "E0073",
                span,
                format!(
                    "cannot destructure non-struct value of type '{}'",
                    self.display_ty_named(&init_ty)
                ),
            );
            return;
        };

        let target_mod = match ns {
            Some((ns_sym, ns_span)) => match self.resolve_ns_alias(ns_sym) {
                Some(m) => Some(m),
                None => {
                    self.diags.error(
                        "E0081",
                        ns_span,
                        format!(
                            "unknown import namespace '{}'",
                            self.interner.resolve(ns_sym)
                        ),
                    );
                    return;
                }
            },
            None => None,
        };

        let pattern_matches = if ns.is_none() && self.interner.resolve(name) == "Self" {
            self.current_impl_target == Some(ImplTarget::Struct(struct_idx))
        } else if self.lookup_struct(target_mod, name) == Some(struct_idx) {
            true
        } else if let Some(tmpl) = self.lookup_generic_struct(target_mod, name) {
            self.mono_struct_origin
                .get(&struct_idx)
                .is_some_and(|(t, _)| *t == tmpl)
        } else {
            false
        };

        if !pattern_matches {
            self.diags.error(
                "E0073",
                name_span,
                format!(
                    "destructuring pattern '{}' does not match value of type '{}'",
                    self.interner.resolve(name),
                    self.display_ty_named(&Ty::Struct(struct_idx))
                ),
            );
            return;
        }

        // Check module visibility of the struct type itself if referenced cross-module.
        let st_mod = self.structs[struct_idx].module;
        if st_mod != self.current_mod && !self.structs[struct_idx].exported {
            self.diags.error(
                "E0085",
                name_span,
                format!(
                    "struct '{}' is private to module '{}'",
                    self.interner.resolve(self.structs[struct_idx].name),
                    self.ast.module_names[st_mod.0 as usize]
                ),
            );
        }

        if let Some(bw) = self.structs[struct_idx].bitfield_width {
            let reg_ty = Ty::from_reg_width(bw);
            let mut resolved_fields = Vec::new();
            let mut seen_raw = false;
            for f in fields {
                if self.interner.resolve(f.field) != "raw" {
                    self.diags.error(
                        "E0063",
                        f.field_span,
                        format!(
                            "bitfield struct '{}' can only be destructured via its 'raw' field",
                            self.interner.resolve(self.structs[struct_idx].name)
                        ),
                    );
                    continue;
                }
                if seen_raw {
                    self.diags.error(
                        "E0077",
                        f.field_span,
                        "duplicate field 'raw' in struct destructuring pattern",
                    );
                    continue;
                }
                seen_raw = true;
                self.check_struct_raw_vis(struct_idx, f.field_span);
                let bound = if let Some((bname, bspan, bmut)) = f.binding {
                    self.define_local_var(bname, bspan, reg_ty.clone(), bmut);
                    Some((bname, bspan))
                } else {
                    None
                };
                resolved_fields.push(ResolvedDestructureField {
                    field_idx: 0,
                    field_sym: f.field,
                    field_ty: reg_ty.clone(),
                    field_span: f.span,
                    binding: bound,
                });
            }
            if !seen_raw {
                self.diags.error(
                    "E0078",
                    span,
                    format!(
                        "missing field 'raw' in bitfield struct '{}' destructuring pattern",
                        self.interner.resolve(self.structs[struct_idx].name)
                    ),
                );
            }
            self.struct_destructures.insert(
                stmt_id,
                ResolvedDestructure {
                    struct_idx,
                    is_bitfield_raw: true,
                    fields: resolved_fields,
                },
            );
            return;
        }

        let st_fields = self.structs[struct_idx].fields.clone();
        let st_index = self.structs[struct_idx].field_index.clone();
        let mut seen = vec![false; st_fields.len()];
        let mut resolved_fields = Vec::with_capacity(fields.len());

        for f in fields {
            let Some(&fi) = st_index.get(&f.field) else {
                self.diags.error(
                    "E0063",
                    f.field_span,
                    format!(
                        "struct '{}' has no field '{}'",
                        self.interner.resolve(self.structs[struct_idx].name),
                        self.interner.resolve(f.field)
                    ),
                );
                continue;
            };
            if seen[fi] {
                self.diags.error(
                    "E0077",
                    f.field_span,
                    format!(
                        "duplicate field '{}' in struct destructuring pattern",
                        self.interner.resolve(f.field)
                    ),
                );
                continue;
            }
            seen[fi] = true;
            self.check_struct_field_vis(struct_idx, fi, f.field_span);
            let fty = st_fields[fi].1.clone();
            let bound = if let Some((bname, bspan, bmut)) = f.binding {
                self.check_fp_allowed(&fty, f.span);
                self.define_local_var(bname, bspan, fty.clone(), bmut);
                Some((bname, bspan))
            } else {
                None
            };
            resolved_fields.push(ResolvedDestructureField {
                field_idx: fi,
                field_sym: f.field,
                field_ty: fty,
                field_span: f.span,
                binding: bound,
            });
        }

        for (i, was_seen) in seen.iter().enumerate() {
            if !was_seen {
                self.diags.error(
                    "E0078",
                    span,
                    format!(
                        "missing field '{}' in struct '{}' destructuring pattern",
                        self.interner.resolve(st_fields[i].0),
                        self.interner.resolve(self.structs[struct_idx].name)
                    ),
                );
            }
        }

        self.struct_destructures.insert(
            stmt_id,
            ResolvedDestructure {
                struct_idx,
                is_bitfield_raw: false,
                fields: resolved_fields,
            },
        );
    }

    fn check_linear_types(&mut self) {
        let mut ctx = crate::linear::LinearCtx {
            ast: self.ast,
            interner: self.interner,
            structs: &self.structs,
            enums: &self.enums,
            fn_sigs: &self.fn_sigs,
            item_fn_ids: &self.item_fn_ids,
            item_impl_fn_ids: &self.item_impl_fn_ids,
            method_receivers: &self.method_receivers,
            expr_types: &self.expr_types,
            expr_res: &self.expr_res,
            assign_targets: &self.assign_targets,
            match_stmts: &self.match_stmts,
            match_exprs: &self.match_exprs,
            struct_destructures: &self.struct_destructures,
            resolved_asms: &self.resolved_asms,
            diags: self.diags,
        };
        crate::linear::check_all_functions(&mut ctx);
    }

    fn expr_static_ptr_root(&self, id: ExprId) -> Option<usize> {
        match &self.expr_res[id.0 as usize] {
            ExprResolution::AddrOf(place) => match place.base {
                PlaceBase::Static(sid) if self.statics[sid].mutable => Some(sid),
                _ => None,
            },
            ExprResolution::Slice {
                base_place: Some(place),
                ..
            } => match place.base {
                PlaceBase::Static(sid) if self.statics[sid].mutable => Some(sid),
                _ => None,
            },
            _ => match &self.ast.expr(id).kind {
                ExprKind::Cast { expr, .. } => self.expr_static_ptr_root(*expr),
                _ => None,
            },
        }
    }

    fn expr_escapes_local(&self, id: ExprId) -> bool {
        match &self.expr_res[id.0 as usize] {
            ExprResolution::AddrOf(place) => place.is_local_root,
            ExprResolution::Slice { is_local_root, .. } => *is_local_root,
            _ => match &self.ast.expr(id).kind {
                ExprKind::Cast { expr, .. } => self.expr_escapes_local(*expr),
                _ => false,
            },
        }
    }

    fn check_asm_stmt(
        &mut self,
        stmt_id: StmtId,
        template: &str,
        operands: &[AsmOperand],
        clobbers: &[(String, Span)],
        options: &[(String, Span)],
        stmt_span: Span,
    ) -> bool {
        let mut noreturn = false;
        let mut nomem = false;
        let mut pure_asm = false;
        for (opt, ospan) in options {
            match opt.as_str() {
                "noreturn" => noreturn = true,
                "nomem" => nomem = true,
                "pure" => pure_asm = true,
                other => {
                    self.diags.error(
                        "E0310",
                        *ospan,
                        format!(
                            "unknown asm option '{other}' (supported: 'noreturn', 'nomem', 'pure')"
                        ),
                    );
                }
            }
        }

        let mut clean_clobbers = Vec::new();
        for (c, cspan) in clobbers {
            if c.is_empty() {
                self.diags
                    .error("E0310", *cspan, "asm clobber name cannot be empty");
            } else {
                clean_clobbers.push(c.clone());
            }
        }

        // Resolve operands in declaration order, tracking their LLVM constraint slots.
        // LLVM inline asm requires all outputs before inputs, so we compute the slot map:
        //   outputs: 0 .. num_outputs
        //   inputs:  num_outputs .. num_outputs + num_inputs
        // For inout(reg), the operand occupies an output slot AND a tied input slot;
        // `{name}` in the template always maps to its output slot index.
        let mut resolved_ops = Vec::with_capacity(operands.len());
        let mut out_indices: Vec<usize> = Vec::new();
        let mut in_indices: Vec<usize> = Vec::new();
        let mut has_outputs = false;

        let mut pinned_inputs: HashMap<&str, Span> = HashMap::new();
        let mut pinned_outputs: HashMap<&str, (Span, bool)> = HashMap::new(); // (span, early_clobber)

        for (i, op) in operands.iter().enumerate() {
            if let Some(ref rname) = op.reg {
                if clean_clobbers.iter().any(|c| c == rname) {
                    self.diags.error(
                        "E0310",
                        op.span,
                        format!(
                            "pinned asm register '{rname}' cannot also appear in 'clobber(...)'"
                        ),
                    );
                }
                match op.kind {
                    AsmOperandKind::InReg => {
                        if pinned_inputs.insert(rname.as_str(), op.span).is_some() {
                            self.diags.error(
                                "E0310",
                                op.span,
                                format!("duplicate pinned asm input register '{rname}'"),
                            );
                        }
                        if let Some(&(_, true)) = pinned_outputs.get(rname.as_str()) {
                            self.diags.error(
                                "E0310",
                                op.span,
                                format!(
                                    "pinned asm input register '{rname}' conflicts with early-clobber 'out(\"{rname}\")' (use 'inout(\"{rname}\")' or 'lateout(\"{rname}\")')"
                                ),
                            );
                        }
                    }
                    AsmOperandKind::OutReg | AsmOperandKind::LateOutReg => {
                        let early = matches!(op.kind, AsmOperandKind::OutReg);
                        if pinned_outputs
                            .insert(rname.as_str(), (op.span, early))
                            .is_some()
                        {
                            self.diags.error(
                                "E0310",
                                op.span,
                                format!("duplicate pinned asm output register '{rname}'"),
                            );
                        }
                        if early && pinned_inputs.contains_key(rname.as_str()) {
                            self.diags.error(
                                "E0310",
                                op.span,
                                format!(
                                    "early-clobber 'out(\"{rname}\")' conflicts with 'in(\"{rname}\")' (use 'inout(\"{rname}\")' or 'lateout(\"{rname}\")')"
                                ),
                            );
                        }
                    }
                    AsmOperandKind::InOutReg => {
                        if pinned_inputs.insert(rname.as_str(), op.span).is_some() {
                            self.diags.error(
                                "E0310",
                                op.span,
                                format!(
                                    "pinned 'inout(\"{rname}\")' conflicts with another input using register '{rname}'"
                                ),
                            );
                        }
                        if pinned_outputs
                            .insert(rname.as_str(), (op.span, false))
                            .is_some()
                        {
                            self.diags.error(
                                "E0310",
                                op.span,
                                format!(
                                    "pinned 'inout(\"{rname}\")' conflicts with another output using register '{rname}'"
                                ),
                            );
                        }
                    }
                    AsmOperandKind::InImm => {}
                }
            }
            match op.kind {
                AsmOperandKind::OutReg | AsmOperandKind::LateOutReg | AsmOperandKind::InOutReg => {
                    has_outputs = true;
                    out_indices.push(i);
                    let Some(place) = self.resolve_place(op.expr, true) else {
                        resolved_ops.push(ResolvedAsmOperand::InImm {
                            value: 0,
                            ty: Ty::U64,
                        });
                        continue;
                    };
                    if !place.ty.is_scalar_asm_ty() && place.ty != Ty::Error {
                        self.diags.error(
                            "E0311",
                            self.ast.expr(op.expr).span,
                            format!(
                                "asm output operand must have integer, bool, enum, or pointer type, found '{}'",
                                place.ty.display()
                            ),
                        );
                    } else if self.is_linear_ty(&place.ty) {
                        self.diags.error(
                            "E0702",
                            self.ast.expr(op.expr).span,
                            format!(
                                "linear type '{}' cannot be used as an inline 'asm' operand",
                                self.display_ty_named(&place.ty)
                            ),
                        );
                    }
                    if matches!(op.kind, AsmOperandKind::InOutReg)
                        && let PlaceBase::Static(sid) = place.base
                    {
                        self.record_static_read(sid, self.ast.expr(op.expr).span);
                    }
                    if let PlaceBase::Static(sid) = place.base {
                        self.record_static_write(sid, self.ast.expr(op.expr).span);
                    }
                    match op.kind {
                        AsmOperandKind::OutReg => resolved_ops.push(ResolvedAsmOperand::OutReg {
                            place,
                            early_clobber: true,
                            reg: op.reg.clone(),
                        }),
                        AsmOperandKind::LateOutReg => {
                            resolved_ops.push(ResolvedAsmOperand::OutReg {
                                place,
                                early_clobber: false,
                                reg: op.reg.clone(),
                            })
                        }
                        AsmOperandKind::InOutReg => {
                            resolved_ops.push(ResolvedAsmOperand::InOutReg {
                                place,
                                reg: op.reg.clone(),
                            })
                        }
                        _ => unreachable!(),
                    }
                }
                AsmOperandKind::InReg => {
                    in_indices.push(i);
                    let ty = self.check_expr(op.expr, None);
                    if ty == Ty::IntLit {
                        self.expr_types[op.expr.0 as usize] = Ty::U64;
                    } else if !ty.is_scalar_asm_ty() && ty != Ty::Error {
                        self.diags.error(
                            "E0311",
                            self.ast.expr(op.expr).span,
                            format!(
                                "asm input operand must have integer, bool, enum, or pointer type, found '{}'",
                                ty.display()
                            ),
                        );
                    } else if self.is_linear_ty(&ty) {
                        self.diags.error(
                            "E0702",
                            self.ast.expr(op.expr).span,
                            format!(
                                "linear type '{}' cannot be used as an inline 'asm' operand",
                                self.display_ty_named(&ty)
                            ),
                        );
                    }
                    resolved_ops.push(ResolvedAsmOperand::InReg {
                        expr: op.expr,
                        reg: op.reg.clone(),
                    });
                }
                AsmOperandKind::InImm => {
                    in_indices.push(i);
                    let ty = self.check_expr(op.expr, Some(&Ty::I64));
                    let eff_ty = if ty == Ty::IntLit || ty == Ty::Error {
                        Ty::I64
                    } else {
                        ty
                    };
                    if let Some(val) = self.eval_const_int(op.expr, &eff_ty) {
                        resolved_ops.push(ResolvedAsmOperand::InImm {
                            value: val,
                            ty: eff_ty,
                        });
                    } else {
                        self.diags.error(
                            "E0312",
                            self.ast.expr(op.expr).span,
                            "'in(imm)' asm operand must be a compile-time constant integer",
                        );
                        resolved_ops.push(ResolvedAsmOperand::InImm {
                            value: 0,
                            ty: Ty::I64,
                        });
                    }
                }
            }
        }

        if has_outputs && let Some(cur) = self.current_fn {
            self.fn_reads_volatile.insert(cur, true);
        }

        // Build operand index -> LLVM $N mapping (outputs first, then inputs).
        let mut op_to_llvm_slot: Vec<usize> = vec![0; operands.len()];
        let mut next_slot = 0usize;
        for &oi in &out_indices {
            op_to_llvm_slot[oi] = next_slot;
            next_slot += 1;
        }
        for &ii in &in_indices {
            op_to_llvm_slot[ii] = next_slot;
            next_slot += 1;
        }

        let mut name_to_slot: HashMap<&str, usize> = HashMap::new();
        for (i, op) in operands.iter().enumerate() {
            if let Some((sym, sym_span)) = op.name {
                let s = self.interner.resolve(sym);
                if name_to_slot.insert(s, op_to_llvm_slot[i]).is_some() {
                    self.diags.error(
                        "E0313",
                        sym_span,
                        format!("duplicate asm operand name '{s}'"),
                    );
                }
            }
        }

        // Translate `{name}` / `{index}` placeholders into LLVM `$N`, escaping literal `$` as `$$`.
        let mut llvm_template = String::with_capacity(template.len() + 8);
        let bytes = template.as_bytes();
        let mut p = 0usize;
        while p < bytes.len() {
            match bytes[p] {
                b'$' => {
                    llvm_template.push_str("$$");
                    p += 1;
                }
                b'{' => {
                    if p + 1 < bytes.len() && bytes[p + 1] == b'{' {
                        llvm_template.push('{');
                        p += 2;
                        continue;
                    }
                    let start = p + 1;
                    let mut end = start;
                    while end < bytes.len() && bytes[end] != b'}' {
                        end += 1;
                    }
                    if end >= bytes.len() {
                        self.diags.error(
                            "E0313",
                            stmt_span,
                            "unclosed '{' in inline asm template (use '{{' for a literal '{')",
                        );
                        break;
                    }
                    let placeholder = &template[start..end];
                    if placeholder.is_empty() {
                        self.diags.error(
                            "E0313",
                            stmt_span,
                            "empty '{}' placeholder in inline asm template",
                        );
                    } else if let Some(&slot) = name_to_slot.get(placeholder) {
                        llvm_template.push('$');
                        llvm_template.push_str(&slot.to_string());
                    } else if let Ok(pos_idx) = placeholder.parse::<usize>() {
                        if pos_idx < operands.len() {
                            llvm_template.push('$');
                            llvm_template.push_str(&op_to_llvm_slot[pos_idx].to_string());
                        } else {
                            self.diags.error(
                                "E0313",
                                stmt_span,
                                format!(
                                    "asm placeholder '{{{placeholder}}}' is out of range ({} operand(s) provided)",
                                    operands.len()
                                ),
                            );
                        }
                    } else {
                        self.diags.error(
                            "E0313",
                            stmt_span,
                            format!("unknown asm operand placeholder '{{{placeholder}}}'"),
                        );
                    }
                    p = end + 1;
                }
                b'}' => {
                    if p + 1 < bytes.len() && bytes[p + 1] == b'}' {
                        llvm_template.push('}');
                        p += 2;
                    } else {
                        self.diags.error(
                            "E0313",
                            stmt_span,
                            "unmatched '}' in inline asm template (use '}}' for a literal '}')",
                        );
                        p += 1;
                    }
                }
                ch => {
                    llvm_template.push(ch as char);
                    p += 1;
                }
            }
        }

        // Order resolved operands to match LLVM slots: outputs first, then inputs.
        let mut ordered_ops = Vec::with_capacity(resolved_ops.len());
        let mut slots: Vec<Option<ResolvedAsmOperand>> =
            resolved_ops.into_iter().map(Some).collect();
        for &oi in &out_indices {
            if let Some(op) = slots[oi].take() {
                ordered_ops.push(op);
            }
        }
        for &ii in &in_indices {
            if let Some(op) = slots[ii].take() {
                ordered_ops.push(op);
            }
        }

        // Discover asm call/tail targets (e.g. `tail kmain` in `_start`) for context reachability.
        // Skip `@irq` functions (installed into `mtvec` via `la`, never directly called).
        if let Some(cur) = self.current_fn {
            let cur_name = self.fn_sigs[cur].link_name.as_str();
            let mut asm_targets: Vec<usize> = Vec::new();
            for tok in template
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .filter(|s| !s.is_empty())
            {
                if tok != cur_name
                    && let Some(sig) = self.fn_sigs.iter().find(|s| s.link_name == tok)
                    && !sig.meta.is_irq
                    && !asm_targets.contains(&sig.id)
                {
                    asm_targets.push(sig.id);
                }
            }
            for target_id in asm_targets {
                self.call_edges_crit.entry(cur).or_default().push((
                    target_id,
                    self.critical_depth > 0,
                    stmt_span,
                ));
            }
        }

        self.resolved_asms.insert(
            stmt_id,
            ResolvedAsm {
                llvm_template,
                raw_template: template.to_owned(),
                operands: ordered_ops,
                clobbers: clean_clobbers,
                noreturn,
                nomem,
                pure_asm,
            },
        );
        noreturn
    }

    /// Resolves an expression into an addressable memory `ResolvedPlace`.
    /// If `require_mut` is true, reports an error when the place is not mutable.
    fn resolve_place(&mut self, expr_id: ExprId, require_mut: bool) -> Option<ResolvedPlace> {
        let node = self.ast.expr(expr_id);
        let span = node.span;
        match &node.kind {
            ExprKind::Ident(sym) => {
                if let Some(info) = self.lookup_var(*sym) {
                    let ty = info.ty.clone();
                    let mutable = info.mutable;
                    self.mark_var_used(*sym);
                    if require_mut && !mutable {
                        self.diags.error(
                            "E0061",
                            span,
                            format!(
                                "cannot mutate immutable variable '{}' (declare with 'let mut')",
                                self.interner.resolve(*sym)
                            ),
                        );
                    }
                    self.expr_types[expr_id.0 as usize] = ty.clone();
                    return Some(ResolvedPlace {
                        base: PlaceBase::Local(*sym),
                        projs: Vec::new(),
                        ty,
                        mutable,
                        volatile: false,
                        is_local_root: true,
                    });
                }
                if let Some(sid) = self.lookup_static_checked(None, *sym, span) {
                    let st = &self.statics[sid];
                    let ty = st.ty.clone();
                    let mutable = st.mutable;
                    if require_mut && !mutable {
                        self.diags.error(
                            "E0061",
                            span,
                            format!(
                                "cannot mutate immutable static '{}' (declare with 'static mut')",
                                self.interner.resolve(*sym)
                            ),
                        );
                    }
                    self.expr_types[expr_id.0 as usize] = ty.clone();
                    self.expr_res[expr_id.0 as usize] = ExprResolution::Static(sid);
                    return Some(ResolvedPlace {
                        base: PlaceBase::Static(sid),
                        projs: Vec::new(),
                        ty,
                        mutable,
                        volatile: false,
                        is_local_root: false,
                    });
                }
                if self
                    .lookup_extern_symbol_checked(None, *sym, span)
                    .is_some()
                {
                    self.diags.error(
                        "E0119",
                        span,
                        format!(
                            "cannot take address of or mutate 'extern symbol' '{}' (it already evaluates to its link-time 'usize' address)",
                            self.interner.resolve(*sym)
                        ),
                    );
                    return None;
                }
                if self.lookup_mmio(None, *sym).is_some() {
                    self.diags.error(
                        "E0114",
                        span,
                        format!(
                            "cannot take address of or alias MMIO block '{}'",
                            self.interner.resolve(*sym)
                        ),
                    );
                    return None;
                }
                self.diags.error(
                    "E0060",
                    span,
                    format!("unknown variable '{}'", self.interner.resolve(*sym)),
                );
                None
            }
            ExprKind::Unary {
                op: UnaryOp::Deref,
                expr,
            } => {
                let ptr_ty = self.check_expr(*expr, None);
                match ptr_ty {
                    Ty::Ptr {
                        mutable,
                        volatile,
                        elem,
                    } => {
                        if require_mut && !mutable {
                            self.diags.error(
                                "E0061",
                                span,
                                format!(
                                    "cannot mutate through immutable pointer '*const {}'",
                                    elem.display()
                                ),
                            );
                        }
                        self.expr_types[expr_id.0 as usize] = (*elem).clone();
                        Some(ResolvedPlace {
                            base: PlaceBase::Deref(*expr, (*elem).clone()),
                            projs: Vec::new(),
                            ty: (*elem).clone(),
                            mutable,
                            volatile,
                            is_local_root: false,
                        })
                    }
                    Ty::Error => None,
                    other => {
                        self.diags.error(
                            "E0064",
                            span,
                            format!("cannot dereference non-pointer type '{}'", other.display()),
                        );
                        None
                    }
                }
            }
            ExprKind::Field {
                base,
                field,
                field_span,
            } => {
                // Check for namespaced static (`ns.STATIC`) or MMIO block/register
                if let ExprKind::Ident(ns_sym) = self.ast.expr(*base).kind
                    && let Some(target_mod) = self.resolve_ns_alias(ns_sym)
                {
                    if let Some(sid) =
                        self.lookup_static_checked(Some(target_mod), *field, *field_span)
                    {
                        let st = &self.statics[sid];
                        let ty = st.ty.clone();
                        let mutable = st.mutable;
                        if require_mut && !mutable {
                            self.diags.error(
                                "E0061",
                                span,
                                format!(
                                    "cannot mutate immutable static '{}' (declare with 'static mut')",
                                    self.interner.resolve(*field)
                                ),
                            );
                        }
                        self.expr_types[expr_id.0 as usize] = ty.clone();
                        self.expr_res[expr_id.0 as usize] = ExprResolution::Static(sid);
                        return Some(ResolvedPlace {
                            base: PlaceBase::Static(sid),
                            projs: Vec::new(),
                            ty,
                            mutable,
                            volatile: false,
                            is_local_root: false,
                        });
                    }
                    if self
                        .lookup_extern_symbol(Some(target_mod), *field)
                        .is_some()
                    {
                        self.diags.error(
                            "E0119",
                            span,
                            format!(
                                "cannot take address of or mutate 'extern symbol' '{}' (it already evaluates to its link-time 'usize' address)",
                                self.interner.resolve(*field)
                            ),
                        );
                        return None;
                    }
                    if self.lookup_mmio(Some(target_mod), *field).is_some() {
                        self.diags.error(
                            "E0114",
                            span,
                            "cannot take pointer to MMIO block or register",
                        );
                        return None;
                    }
                }
                if self.is_mmio_expr(*base) {
                    self.diags.error(
                        "E0114",
                        span,
                        "cannot take pointer to MMIO block or register",
                    );
                    return None;
                }

                // Resolve base: either a place of Struct, OR an expression of `*Struct` / `*const Struct` (auto-deref).
                let base_place_opt = self.try_resolve_place_or_ptr(*base, require_mut);
                let mut place = base_place_opt?;
                match place.ty.clone() {
                    Ty::Struct(struct_idx) => {
                        let st = &self.structs[struct_idx];
                        let is_raw =
                            st.bitfield_width.is_some() && self.interner.resolve(*field) == "raw";
                        let field_idx = if is_raw {
                            0
                        } else if let Some(&fi) = st.field_index.get(field) {
                            fi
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
                            return None;
                        };
                        let field_ty = st.fields[field_idx].1.clone();
                        if is_raw {
                            self.check_struct_raw_vis(struct_idx, *field_span);
                        } else {
                            self.check_struct_field_vis(struct_idx, field_idx, *field_span);
                        }
                        place.projs.push(PlaceProj::Field {
                            struct_idx,
                            field_idx,
                            field_ty: field_ty.clone(),
                        });
                        place.ty = field_ty.clone();
                        self.expr_types[expr_id.0 as usize] = field_ty;
                        // Non-place `*Struct` bases (e.g. `make_ptr().field`) are unwrapped to `Ty::Struct`
                        // by `try_resolve_place_or_ptr`, so check the base expr's type to choose the resolution.
                        self.expr_res[expr_id.0 as usize] =
                            if matches!(self.expr_types[base.0 as usize], Ty::Ptr { .. }) {
                                ExprResolution::DerefStructField {
                                    struct_idx,
                                    field_idx,
                                }
                            } else {
                                ExprResolution::StructField {
                                    struct_idx,
                                    field_idx,
                                }
                            };
                        self.expr_volatile[expr_id.0 as usize] = place.volatile;
                        Some(place)
                    }
                    Ty::Ptr {
                        mutable,
                        volatile,
                        elem,
                    } => {
                        if let Ty::Struct(struct_idx) = *elem {
                            if require_mut && !mutable {
                                self.diags.error(
                                    "E0061",
                                    span,
                                    "cannot mutate field through immutable pointer '*const ...'",
                                );
                            }
                            let st = &self.structs[struct_idx];
                            let is_raw = st.bitfield_width.is_some()
                                && self.interner.resolve(*field) == "raw";
                            let field_idx = if is_raw {
                                0
                            } else if let Some(&fi) = st.field_index.get(field) {
                                fi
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
                                return None;
                            };
                            let field_ty = st.fields[field_idx].1.clone();
                            if is_raw {
                                self.check_struct_raw_vis(struct_idx, *field_span);
                            } else {
                                self.check_struct_field_vis(struct_idx, field_idx, *field_span);
                            }
                            self.check_expr(*base, None);
                            let is_vol = volatile || self.expr_volatile[base.0 as usize];
                            self.expr_types[expr_id.0 as usize] = field_ty.clone();
                            self.expr_res[expr_id.0 as usize] = ExprResolution::DerefStructField {
                                struct_idx,
                                field_idx,
                            };
                            self.expr_volatile[expr_id.0 as usize] = is_vol;
                            Some(ResolvedPlace {
                                base: PlaceBase::Deref(*base, Ty::Struct(struct_idx)),
                                projs: vec![PlaceProj::Field {
                                    struct_idx,
                                    field_idx,
                                    field_ty: field_ty.clone(),
                                }],
                                ty: field_ty,
                                mutable,
                                volatile: is_vol,
                                is_local_root: false,
                            })
                        } else {
                            self.diags.error(
                                "E0063",
                                *field_span,
                                format!(
                                    "type '{}' has no field '{}'",
                                    place.ty.display(),
                                    self.interner.resolve(*field)
                                ),
                            );
                            None
                        }
                    }
                    Ty::Error => None,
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
                        None
                    }
                }
            }
            ExprKind::Index { base, index } => {
                let idx_ty = self.check_expr(*index, Some(&Ty::Usize));
                self.expect_assignable(&Ty::Usize, &idx_ty, self.ast.expr(*index).span);

                // First see if base is a Slice or Ptr expression (which doesn't need base itself to be a `mut` place)
                if let Some(mut place) = self.try_resolve_place_no_err(*base) {
                    match place.ty.clone() {
                        Ty::Array { elem, len } => {
                            if require_mut && !place.mutable {
                                self.diags.error(
                                    "E0061",
                                    span,
                                    "cannot mutate element of immutable array",
                                );
                            }
                            if let Some(cidx) = self.try_eval_const_int(*index, &Ty::Usize)
                                && cidx >= len as u128
                            {
                                self.diags.error(
                                    "E0502",
                                    self.ast.expr(*index).span,
                                    format!("array index {cidx} out of bounds for length {len}"),
                                );
                            }
                            place.projs.push(PlaceProj::Index {
                                index: *index,
                                elem_ty: (*elem).clone(),
                                len,
                            });
                            place.ty = (*elem).clone();
                            self.expr_types[expr_id.0 as usize] = (*elem).clone();
                            return Some(place);
                        }
                        Ty::Slice {
                            mutable,
                            volatile,
                            elem,
                        } => {
                            if require_mut && !mutable {
                                self.diags.error(
                                    "E0061",
                                    span,
                                    "cannot mutate element of immutable slice '[]const ...'",
                                );
                            }
                            place.projs.push(PlaceProj::SliceIndex {
                                index: *index,
                                elem_ty: (*elem).clone(),
                            });
                            place.ty = (*elem).clone();
                            place.mutable = mutable;
                            place.volatile = place.volatile || volatile;
                            place.is_local_root = false;
                            self.expr_types[expr_id.0 as usize] = (*elem).clone();
                            return Some(place);
                        }
                        Ty::Ptr {
                            mutable,
                            volatile,
                            elem,
                        } => {
                            if require_mut && !mutable {
                                self.diags.error(
                                    "E0061",
                                    span,
                                    "cannot mutate through immutable pointer '*const ...'",
                                );
                            }
                            place.projs.push(PlaceProj::PtrIndex {
                                index: *index,
                                elem_ty: (*elem).clone(),
                            });
                            place.ty = (*elem).clone();
                            place.mutable = mutable;
                            place.volatile = place.volatile || volatile;
                            place.is_local_root = false;
                            self.expr_types[expr_id.0 as usize] = (*elem).clone();
                            return Some(place);
                        }
                        _ => {}
                    }
                }

                // Otherwise evaluate base as a value expression (e.g. function returning `[]u8` or `*u8`)
                let base_ty = self.check_expr(*base, None);
                match base_ty {
                    Ty::Ptr {
                        mutable,
                        volatile,
                        elem,
                    } => {
                        if require_mut && !mutable {
                            self.diags.error(
                                "E0061",
                                span,
                                "cannot mutate through immutable pointer '*const ...'",
                            );
                        }
                        self.expr_types[expr_id.0 as usize] = (*elem).clone();
                        Some(ResolvedPlace {
                            base: PlaceBase::PtrElem {
                                ptr: *base,
                                index: *index,
                                elem_ty: (*elem).clone(),
                            },
                            projs: Vec::new(),
                            ty: (*elem).clone(),
                            mutable,
                            volatile,
                            is_local_root: false,
                        })
                    }
                    Ty::Slice {
                        mutable,
                        volatile,
                        elem,
                    } => {
                        if require_mut && !mutable {
                            self.diags.error(
                                "E0061",
                                span,
                                "cannot mutate element of immutable slice '[]const ...'",
                            );
                        }
                        self.expr_types[expr_id.0 as usize] = (*elem).clone();
                        Some(ResolvedPlace {
                            base: PlaceBase::SliceElem {
                                slice: *base,
                                index: *index,
                                elem_ty: (*elem).clone(),
                            },
                            projs: Vec::new(),
                            ty: (*elem).clone(),
                            mutable,
                            volatile,
                            is_local_root: false,
                        })
                    }
                    Ty::Error => None,
                    other => {
                        self.diags.error(
                            "E0062",
                            span,
                            format!("cannot assign by index into type '{}'", other.display()),
                        );
                        None
                    }
                }
            }
            _ => {
                self.diags.error(
                    "E0062",
                    span,
                    "expression is not an addressable memory location",
                );
                None
            }
        }
    }

    fn try_resolve_place_or_ptr(
        &mut self,
        expr_id: ExprId,
        require_mut: bool,
    ) -> Option<ResolvedPlace> {
        // Check if `expr_id` itself is a pointer value (not needing `mut` on the pointer binding itself)
        if let Some(p) = self.try_resolve_place_no_err(expr_id) {
            if matches!(p.ty, Ty::Ptr { .. }) {
                return Some(p);
            }
            if require_mut && !p.mutable {
                self.diags.error(
                    "E0061",
                    self.ast.expr(expr_id).span,
                    "cannot mutate field of immutable value",
                );
            }
            return Some(p);
        }
        // Fallback: evaluate expression; if it yields `*Struct` / `*const Struct`, deref it
        let ty = self.check_expr(expr_id, None);
        if let Ty::Ptr {
            mutable,
            volatile,
            elem,
        } = ty
        {
            return Some(ResolvedPlace {
                base: PlaceBase::Deref(expr_id, (*elem).clone()),
                projs: Vec::new(),
                ty: *elem,
                mutable,
                volatile,
                is_local_root: false,
            });
        }
        None
    }

    /// Quietly resolves a place without mutability errors (used when checking if the place's type is a Ptr/Slice).
    fn try_resolve_place_no_err(&mut self, expr_id: ExprId) -> Option<ResolvedPlace> {
        match &self.ast.expr(expr_id).kind {
            ExprKind::Ident(_)
            | ExprKind::Field { .. }
            | ExprKind::Index { .. }
            | ExprKind::Unary {
                op: UnaryOp::Deref, ..
            } => {
                if self.is_mmio_expr(expr_id) {
                    return None;
                }
                self.resolve_place(expr_id, false)
            }
            _ => None,
        }
    }

    fn lookup_const_resolved(
        &self,
        target_mod: Option<ModuleId>,
        sym: SymbolId,
    ) -> Option<(Ty, u128)> {
        if let Some(m) = target_mod {
            return self.consts_by_mod.get(&(m, sym)).cloned();
        }
        for m in self.visible_modules() {
            if let Some(v) = self.consts_by_mod.get(&(m, sym))
                && self.is_visible(
                    m,
                    self.const_exported.get(&(m, sym)).copied().unwrap_or(false),
                )
            {
                return Some(v.clone());
            }
        }
        None
    }

    fn is_mmio_expr(&self, id: ExprId) -> bool {
        match &self.ast.expr(id).kind {
            ExprKind::Ident(sym) => {
                if let Some(v) = self.lookup_var(*sym) {
                    return matches!(v.ty, Ty::MmioHandle(_));
                }
                if let Some(sid) = self.lookup_static(None, *sym) {
                    return matches!(self.statics[sid].ty, Ty::MmioHandle(_));
                }
                if let Some((cty, _)) = self.lookup_const_resolved(None, *sym) {
                    return matches!(cty, Ty::MmioHandle(_));
                }
                self.lookup_mmio(None, *sym).is_some()
            }
            ExprKind::MmioAt { .. } => true,
            ExprKind::Field { base, field, .. } => {
                if let ExprKind::Ident(ns_sym) = self.ast.expr(*base).kind
                    && let Some(target_mod) = self.resolve_ns_alias(ns_sym)
                {
                    if self.lookup_mmio(Some(target_mod), *field).is_some() {
                        return true;
                    }
                    if let Some((cty, _)) = self.lookup_const_resolved(Some(target_mod), *field)
                        && matches!(cty, Ty::MmioHandle(_))
                    {
                        return true;
                    }
                }
                self.is_mmio_expr(*base)
            }
            ExprKind::Index { base, .. } => self.is_mmio_expr(*base),
            _ => false,
        }
    }

    fn mmio_base_from_expr(&self, base_expr: ExprId, block_idx: usize) -> MmioBase {
        if let Some(fixed) = self.mmio_blocks[block_idx].base_addr {
            return MmioBase::Fixed(fixed);
        }
        if let ExprResolution::ConstInt(addr) = self.expr_res[base_expr.0 as usize] {
            return MmioBase::Fixed(addr as u64);
        }
        MmioBase::Dynamic(base_expr)
    }

    fn build_mmio_location(&self, reg_expr: ExprId, block: usize, reg: usize) -> MmioLocation {
        let r = &self.mmio_blocks[block].regs[reg];
        match &self.ast.expr(reg_expr).kind {
            ExprKind::Field { base, .. } => MmioLocation {
                base: self.mmio_base_from_expr(*base, block),
                offset: r.offset,
                index: None,
            },
            ExprKind::Index { base, index } => {
                let arr = r.array.expect("indexed MMIO reg must be array");
                let obj_expr = match &self.ast.expr(*base).kind {
                    ExprKind::Field { base: obj, .. } => *obj,
                    _ => *base,
                };
                MmioLocation {
                    base: self.mmio_base_from_expr(obj_expr, block),
                    offset: r.offset,
                    index: Some((*index, arr.len, arr.stride)),
                }
            }
            _ => MmioLocation {
                base: MmioBase::Fixed(self.mmio_blocks[block].base_addr.unwrap_or(0)),
                offset: r.offset,
                index: None,
            },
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
        // Handle MMIO register / array-element / bitfield writes first
        match &target_node.kind {
            ExprKind::Field {
                base,
                field,
                field_span,
            } if self.is_mmio_expr(*base) => {
                let base_ty = self.check_expr_raw(*base, None);
                match base_ty {
                    Ty::MmioBlock(block_idx) | Ty::MmioHandle(block_idx) => {
                        let block = &self.mmio_blocks[block_idx];
                        if matches!(base_ty, Ty::MmioBlock(_)) && block.base_addr.is_none() {
                            self.diags.error(
                                "E0118",
                                target_node.span,
                                format!(
                                    "cannot access register on reusable MMIO type '{}'; instantiate it first with '{} @ <addr>'",
                                    self.interner.resolve(block.name),
                                    self.interner.resolve(block.name)
                                ),
                            );
                            return;
                        }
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
                        if reg.array.is_some() {
                            self.diags.error(
                                "E0115",
                                target_node.span,
                                format!(
                                    "MMIO register array '{reg_name}' must be indexed before writing (e.g. '{reg_name}[i] = ...')"
                                ),
                            );
                            return;
                        }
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
                        if op != AssignOp::Assign && reg.access == MmioAccess::W1c {
                            self.diags.warning(
                                "W0002",
                                stmt_span,
                                format!(
                                    "read-modify-write on 'w1c' register '{reg_name}' may clear unrelated status bits; write a mask directly with '=' or assign a specific bitfield"
                                ),
                            );
                        }
                        let reg_ty = Ty::from_reg_width(reg.width);
                        let width = reg.width;
                        let loc = MmioLocation {
                            base: self.mmio_base_from_expr(*base, block_idx),
                            offset: reg.offset,
                            index: None,
                        };
                        let val_ty = self.check_expr(value, Some(&reg_ty));
                        self.expect_assignable(&reg_ty, &val_ty, self.ast.expr(value).span);
                        self.assign_targets
                            .insert(stmt_id, AssignTarget::MmioReg { loc, width });
                        return;
                    }
                    Ty::MmioRegRef { block, reg } | Ty::MmioElemRef { block, reg } => {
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
                        let width = r.width;
                        let access = r.access;
                        let loc = self.build_mmio_location(*base, block, reg);
                        let val_ty = self.check_expr(value, Some(&expected_ty));
                        self.expect_assignable(&expected_ty, &val_ty, self.ast.expr(value).span);
                        self.assign_targets.insert(
                            stmt_id,
                            AssignTarget::MmioBitfield {
                                loc,
                                width,
                                access,
                                lo: bf.lo,
                                hi: bf.hi,
                                is_single_bit: bf.is_single_bit,
                            },
                        );
                        return;
                    }
                    _ => {}
                }
            }
            ExprKind::Index { base, index } if self.is_mmio_expr(*base) => {
                let base_ty = self.check_expr_raw(*base, None);
                if let Ty::MmioArrayRef { block, reg } = base_ty {
                    let idx_ty = self.check_expr(*index, Some(&Ty::Usize));
                    self.expect_assignable(&Ty::Usize, &idx_ty, self.ast.expr(*index).span);
                    let arr = self.mmio_blocks[block].regs[reg].array.unwrap();
                    if let Some(cidx) = self.eval_const_int(*index, &Ty::Usize)
                        && cidx >= arr.len as u128
                    {
                        self.diags.error(
                            "E0115",
                            self.ast.expr(*index).span,
                            format!(
                                "MMIO register array index {cidx} out of bounds for length {}",
                                arr.len
                            ),
                        );
                    }
                    let b = &self.mmio_blocks[block];
                    let r = &b.regs[reg];
                    let reg_name = format!(
                        "{}.{}",
                        self.interner.resolve(b.name),
                        self.interner.resolve(r.name)
                    );
                    if r.access == MmioAccess::Ro {
                        self.diags.error(
                            "E0101",
                            target_node.span,
                            format!("cannot write read-only MMIO register '{reg_name}'"),
                        );
                        return;
                    }
                    if op != AssignOp::Assign && r.access == MmioAccess::Wo {
                        self.diags.error(
                            "E0103",
                            stmt_span,
                            format!(
                                "cannot perform read-modify-write on write-only MMIO register '{reg_name}'"
                            ),
                        );
                        return;
                    }
                    if op != AssignOp::Assign && r.access == MmioAccess::W1c {
                        self.diags.warning(
                            "W0002",
                            stmt_span,
                            format!(
                                "read-modify-write on 'w1c' register '{reg_name}' may clear unrelated status bits; write a mask directly with '=' or assign a specific bitfield"
                            ),
                        );
                    }
                    let reg_ty = Ty::from_reg_width(r.width);
                    let width = r.width;
                    let loc = self.build_mmio_location(target, block, reg);
                    let val_ty = self.check_expr(value, Some(&reg_ty));
                    self.expect_assignable(&reg_ty, &val_ty, self.ast.expr(value).span);
                    self.assign_targets
                        .insert(stmt_id, AssignTarget::MmioReg { loc, width });
                    return;
                }
            }
            ExprKind::Field {
                base,
                field,
                field_span,
            } if !self.is_mmio_expr(*base) => {
                // Check for assignment to a bitfield on an in-memory `@bitfield(T)` struct
                if let Some(mut bp) = self.try_resolve_place_or_ptr(*base, false) {
                    let sidx_opt = match &bp.ty {
                        Ty::Struct(si) if self.structs[*si].bitfield_width.is_some() => {
                            Some((*si, false))
                        }
                        Ty::Ptr { elem, .. } => match elem.as_ref() {
                            Ty::Struct(si) if self.structs[*si].bitfield_width.is_some() => {
                                Some((*si, true))
                            }
                            _ => None,
                        },
                        _ => None,
                    };
                    if let Some((sidx, is_ptr)) = sidx_opt
                        && self.interner.resolve(*field) != "raw"
                    {
                        let width = self.structs[sidx].bitfield_width.unwrap();
                        let bf_opt = self.structs[sidx].bitfields.get(field).copied();
                        if let Some(bf) = bf_opt {
                            self.check_struct_bitfield_vis(sidx, *field, *field_span);
                            if is_ptr {
                                let Ty::Ptr {
                                    mutable, volatile, ..
                                } = bp.ty
                                else {
                                    unreachable!();
                                };
                                if !mutable {
                                    self.diags.error(
                                        "E0061",
                                        target_node.span,
                                        "cannot mutate bitfield through immutable pointer '*const ...'",
                                    );
                                }
                                self.check_expr(*base, None);
                                bp = ResolvedPlace {
                                    base: PlaceBase::Deref(*base, Ty::Struct(sidx)),
                                    projs: Vec::new(),
                                    ty: Ty::Struct(sidx),
                                    mutable,
                                    volatile,
                                    is_local_root: false,
                                };
                            } else if !bp.mutable {
                                self.diags.error(
                                    "E0061",
                                    target_node.span,
                                    "cannot mutate bitfield of immutable struct",
                                );
                            } else if let PlaceBase::Static(sid) = bp.base {
                                self.record_static_read(sid, target_node.span);
                                self.record_static_write(sid, target_node.span);
                            }
                            if op != AssignOp::Assign {
                                self.diags.error(
                                    "E0112",
                                    stmt_span,
                                    "compound assignment is not supported on bitfields; use '='",
                                );
                                return;
                            }
                            let reg_ty = Ty::from_reg_width(width);
                            bp.projs.push(PlaceProj::Field {
                                struct_idx: sidx,
                                field_idx: 0,
                                field_ty: reg_ty.clone(),
                            });
                            bp.ty = reg_ty.clone();
                            let expected_ty = if bf.is_single_bit { Ty::Bool } else { reg_ty };
                            let val_ty = self.check_expr(value, Some(&expected_ty));
                            self.expect_assignable(
                                &expected_ty,
                                &val_ty,
                                self.ast.expr(value).span,
                            );
                            self.assign_targets.insert(
                                stmt_id,
                                AssignTarget::StructBitfield {
                                    place: bp,
                                    width,
                                    lo: bf.lo,
                                    hi: bf.hi,
                                    is_single_bit: bf.is_single_bit,
                                },
                            );
                            return;
                        } else {
                            self.diags.error(
                                "E0063",
                                *field_span,
                                format!(
                                    "bitfield struct '{}' has no field '{}'",
                                    self.interner.resolve(self.structs[sidx].name),
                                    self.interner.resolve(*field)
                                ),
                            );
                            return;
                        }
                    }
                }
            }
            _ => {}
        }

        // General unified Place assignment (locals, static mut, *ptr, ptr.field, slice[i], nested fields/arrays)
        let Some(place) = self.resolve_place(target, true) else {
            self.check_expr(value, None);
            return;
        };
        if let PlaceBase::Static(sid) = place.base {
            self.record_static_write(sid, target_node.span);
            if op != AssignOp::Assign {
                self.record_static_read(sid, target_node.span);
            }
        }
        let target_ty = place.ty.clone();
        self.check_fp_allowed(&target_ty, stmt_span);
        let float_compound_ok = target_ty.is_float()
            && matches!(
                op,
                AssignOp::AddAssign | AssignOp::SubAssign | AssignOp::MulAssign
            );
        if op != AssignOp::Assign
            && !target_ty.is_int()
            && !float_compound_ok
            && target_ty != Ty::Error
        {
            self.diags.error(
                "E0071",
                stmt_span,
                format!(
                    "compound assignment requires numeric target, found '{}'",
                    target_ty.display()
                ),
            );
        }
        let val_ty = self.check_expr(value, Some(&target_ty));
        self.expect_assignable(&target_ty, &val_ty, self.ast.expr(value).span);
        if val_ty == Ty::FloatLit && target_ty.is_float() {
            self.expr_types[value.0 as usize] = target_ty.clone();
        }
        // Check if a pointer/slice to a `static mut` is escaping a `critical` block into an outer local
        if self.critical_depth > 0
            && let PlaceBase::Local(sym) = place.base
            && place.projs.is_empty()
            && let Some(vinfo) = self.lookup_var(sym)
            && vinfo.decl_critical_depth < self.critical_depth
            && let Some(sid) = self.expr_static_ptr_root(value)
        {
            self.critical_ptr_escapes
                .push((sid, self.ast.expr(value).span));
        }
        self.assign_targets
            .insert(stmt_id, AssignTarget::Place(place));
    }

    /// Type-check an expression in value position (decays `MmioRegRef`/`MmioElemRef` to a volatile read).
    fn check_expr(&mut self, id: ExprId, expected: Option<&Ty>) -> Ty {
        let ty = self.check_expr_raw(id, expected);
        match ty {
            Ty::MmioRegRef { block, reg } | Ty::MmioElemRef { block, reg } => {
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
                let width = r.width;
                let loc = self.build_mmio_location(id, block, reg);
                self.expr_types[id.0 as usize] = val_ty.clone();
                self.expr_res[id.0 as usize] = ExprResolution::MmioRead { loc, width };
                self.expr_volatile[id.0 as usize] = true;
                if let Some(cur) = self.current_fn {
                    self.fn_reads_volatile.insert(cur, true);
                }
                val_ty
            }
            Ty::MmioArrayRef { block, reg } => {
                let b = &self.mmio_blocks[block];
                let r = &b.regs[reg];
                self.diags.error(
                    "E0115",
                    self.ast.expr(id).span,
                    format!(
                        "MMIO register array '{}.{}' cannot be used as a value; index an element or read '.len'",
                        self.interner.resolve(b.name),
                        self.interner.resolve(r.name)
                    ),
                );
                self.expr_types[id.0 as usize] = Ty::Error;
                Ty::Error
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
            ExprKind::FloatLit(_) => {
                if let Some(exp) = expected.filter(|t| t.is_float() && **t != Ty::FloatLit) {
                    self.check_fp_allowed(exp, span);
                    exp.clone()
                } else {
                    let def = if self.ptr_bits < 64 { Ty::F32 } else { Ty::F64 };
                    self.check_fp_allowed(&def, span);
                    Ty::FloatLit
                }
            }
            ExprKind::BoolLit(_) => Ty::Bool,
            ExprKind::StrLit(_) => Ty::Slice {
                mutable: false,
                volatile: false,
                elem: Box::new(Ty::U8),
            },
            ExprKind::Ident(sym) => {
                if let Some(v) = self.lookup_var(*sym) {
                    let ty = v.ty.clone();
                    self.mark_var_used(*sym);
                    self.check_fp_allowed(&ty, span);
                    ty
                } else if let Some(&cval) = self.active_const_params.get(sym) {
                    self.expr_res[id.0 as usize] = ExprResolution::ConstInt(cval as u128);
                    Ty::Usize
                } else if let Some(sid) = self.lookup_static(None, *sym) {
                    self.record_static_read(sid, span);
                    self.expr_res[id.0 as usize] = ExprResolution::Static(sid);
                    self.statics[sid].ty.clone()
                } else if let Some(esid) = self.lookup_extern_symbol(None, *sym) {
                    self.expr_res[id.0 as usize] = ExprResolution::ExternSymbol(esid);
                    Ty::Usize
                } else if let Some(target_mod) = self.resolve_ns_alias(*sym) {
                    Ty::Module(target_mod)
                } else if let Some(block_idx) = self.lookup_mmio(None, *sym) {
                    Ty::MmioBlock(block_idx)
                } else if let Some((cty, cval)) = self.lookup_const(None, *sym) {
                    self.expr_res[id.0 as usize] = ExprResolution::ConstInt(cval);
                    cty
                } else if let Some(fid) = self.lookup_fn(None, *sym) {
                    self.expr_res[id.0 as usize] = ExprResolution::FnValue(fid);
                    self.build_fn_value_ty(fid, expected, span)
                } else if let Some(sid) = self.lookup_static_checked(None, *sym, span) {
                    self.record_static_read(sid, span);
                    self.expr_res[id.0 as usize] = ExprResolution::Static(sid);
                    self.statics[sid].ty.clone()
                } else if let Some(esid) = self.lookup_extern_symbol_checked(None, *sym, span) {
                    self.expr_res[id.0 as usize] = ExprResolution::ExternSymbol(esid);
                    Ty::Usize
                } else if let Some(block_idx) = self.lookup_mmio_checked(None, *sym, span) {
                    Ty::MmioBlock(block_idx)
                } else if let Some((cty, cval)) = self.lookup_const_checked(None, *sym, span) {
                    self.expr_res[id.0 as usize] = ExprResolution::ConstInt(cval);
                    cty
                } else if let Some(fid) = self.lookup_fn_checked(None, *sym, span) {
                    self.expr_res[id.0 as usize] = ExprResolution::FnValue(fid);
                    self.build_fn_value_ty(fid, expected, span)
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
                self.check_field_with_base_ty(
                    id,
                    *base,
                    base_ty,
                    *field,
                    *field_span,
                    expected,
                    span,
                )
            }
            ExprKind::Index { base, index } => {
                let base_ty = self.check_expr_raw(*base, None);
                let idx_ty = self.check_expr(*index, Some(&Ty::Usize));
                self.expect_assignable(&Ty::Usize, &idx_ty, self.ast.expr(*index).span);
                self.expr_volatile[id.0 as usize] =
                    self.expr_volatile[base.0 as usize] || self.expr_volatile[index.0 as usize];
                match base_ty {
                    Ty::MmioArrayRef { block, reg } => {
                        let arr = self.mmio_blocks[block].regs[reg].array.unwrap();
                        if let Some(cidx) = self.try_eval_const_int(*index, &Ty::Usize)
                            && cidx >= arr.len as u128
                        {
                            self.diags.error(
                                "E0115",
                                self.ast.expr(*index).span,
                                format!(
                                    "MMIO register array index {cidx} out of bounds for length {}",
                                    arr.len
                                ),
                            );
                        }
                        Ty::MmioElemRef { block, reg }
                    }
                    Ty::Slice { volatile, elem, .. } | Ty::Ptr { volatile, elem, .. } => {
                        if volatile {
                            self.expr_volatile[id.0 as usize] = true;
                            if let Some(cur) = self.current_fn {
                                self.fn_reads_volatile.insert(cur, true);
                            }
                        }
                        *elem
                    }
                    Ty::Array { elem, len } => {
                        if let Some(cidx) = self.try_eval_const_int(*index, &Ty::Usize)
                            && cidx >= len as u128
                        {
                            self.diags.error(
                                "E0502",
                                self.ast.expr(*index).span,
                                format!("array index {cidx} out of bounds for length {len}"),
                            );
                        }
                        *elem
                    }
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
            ExprKind::MmioAt {
                ns,
                name,
                name_span,
                addr,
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
                            let _ = self.check_expr(*addr, Some(&Ty::Usize));
                            return Ty::Error;
                        }
                    },
                    None => None,
                };
                let addr_ty = self.check_expr(*addr, Some(&Ty::Usize));
                self.expect_assignable(&Ty::Usize, &addr_ty, self.ast.expr(*addr).span);
                let Some(block_idx) = self.lookup_mmio_checked(target_mod, *name, *name_span)
                else {
                    self.diags.error(
                        "E0117",
                        *name_span,
                        format!("unknown MMIO type '{}'", self.interner.resolve(*name)),
                    );
                    return Ty::Error;
                };
                if self.mmio_blocks[block_idx].base_addr.is_some() {
                    self.diags.error(
                        "E0116",
                        *name_span,
                        format!(
                            "'{}' is a singleton MMIO block, not a reusable MMIO type",
                            self.interner.resolve(*name)
                        ),
                    );
                    return Ty::Error;
                }
                let max_align = self.mmio_blocks[block_idx].max_align;
                let max_end = self.mmio_blocks[block_idx].max_end_offset;
                if let Some(cval) = self.try_eval_const_int(*addr, &Ty::Usize) {
                    let base_u64 = cval as u64;
                    if !base_u64.is_multiple_of(max_align) {
                        self.diags.error(
                            "E0106",
                            span,
                            format!(
                                "MMIO base address 0x{base_u64:x} for '{}' is not {max_align}-byte aligned",
                                self.interner.resolve(*name)
                            ),
                        );
                    }
                    if base_u64.checked_add(max_end).is_none() {
                        self.diags.error(
                            "E0105",
                            span,
                            "MMIO instance address range overflows 64-bit address space",
                        );
                    }
                    self.expr_res[id.0 as usize] = ExprResolution::ConstInt(cval);
                } else {
                    self.expr_res[id.0 as usize] = ExprResolution::MmioAtDynamic {
                        required_align: max_align,
                    };
                }
                self.expr_volatile[id.0 as usize] = self.expr_volatile[addr.0 as usize];
                Ty::MmioHandle(block_idx)
            }
            ExprKind::Slice { base, start, end } => {
                let mut any_vol = false;
                let start_const = if let Some(s) = *start {
                    let st = self.check_expr(s, Some(&Ty::Usize));
                    self.expect_assignable(&Ty::Usize, &st, self.ast.expr(s).span);
                    any_vol |= self.expr_volatile[s.0 as usize];
                    self.try_eval_const_int(s, &Ty::Usize)
                } else {
                    Some(0)
                };
                let end_const = if let Some(e) = *end {
                    let et = self.check_expr(e, Some(&Ty::Usize));
                    self.expect_assignable(&Ty::Usize, &et, self.ast.expr(e).span);
                    any_vol |= self.expr_volatile[e.0 as usize];
                    self.try_eval_const_int(e, &Ty::Usize)
                } else {
                    None
                };

                let base_place = self.try_resolve_place_no_err(*base);
                let base_ty = if let Some(ref p) = base_place {
                    if let PlaceBase::Static(sid) = p.base {
                        self.record_static_read(sid, span);
                    }
                    p.ty.clone()
                } else {
                    self.check_expr(*base, None)
                };
                any_vol |= self.expr_volatile[base.0 as usize];
                self.expr_volatile[id.0 as usize] = any_vol;

                match base_ty {
                    Ty::Array { elem, len } => {
                        let s_val = start_const;
                        let e_val = end_const.or(Some(len as u128));
                        if let Some(sv) = s_val
                            && sv > len as u128
                        {
                            self.diags.error(
                                "E0502",
                                span,
                                format!("slice start index {sv} exceeds array length {len}"),
                            );
                        }
                        if let Some(ev) = e_val
                            && ev > len as u128
                        {
                            self.diags.error(
                                "E0502",
                                span,
                                format!("slice end index {ev} exceeds array length {len}"),
                            );
                        }
                        if let (Some(sv), Some(ev)) = (s_val, e_val)
                            && sv > ev
                        {
                            self.diags.error(
                                "E0502",
                                span,
                                format!("slice start index {sv} exceeds end index {ev}"),
                            );
                        }
                        let mutable = base_place.as_ref().map(|p| p.mutable).unwrap_or(false);
                        let volatile = base_place.as_ref().map(|p| p.volatile).unwrap_or(false);
                        let is_local_root =
                            base_place.as_ref().map(|p| p.is_local_root).unwrap_or(true);
                        if mutable
                            && let Some(ref p) = base_place
                            && let PlaceBase::Static(sid) = p.base
                        {
                            self.record_static_write(sid, span);
                        }
                        if let Some(ref p) = base_place
                            && let Some((endian, sname)) = self.place_strips_endian(p)
                        {
                            self.diags.error(
                                "E0014",
                                span,
                                format!(
                                    "cannot slice multi-byte array field in '{}' struct '{}'",
                                    endian.attr_name(),
                                    self.interner.resolve(sname)
                                ),
                            );
                        }
                        self.expr_res[id.0 as usize] = ExprResolution::Slice {
                            base_place,
                            elem_ty: (*elem).clone(),
                            array_len: Some(len),
                            is_ptr: false,
                            is_local_root,
                        };
                        Ty::Slice {
                            mutable,
                            volatile,
                            elem,
                        }
                    }
                    Ty::Slice {
                        mutable,
                        volatile,
                        elem,
                    } => {
                        if let (Some(sv), Some(ev)) = (start_const, end_const)
                            && sv > ev
                        {
                            self.diags.error(
                                "E0502",
                                span,
                                format!("slice start index {sv} exceeds end index {ev}"),
                            );
                        }
                        self.expr_res[id.0 as usize] = ExprResolution::Slice {
                            base_place: None,
                            elem_ty: (*elem).clone(),
                            array_len: None,
                            is_ptr: false,
                            is_local_root: false,
                        };
                        Ty::Slice {
                            mutable,
                            volatile,
                            elem,
                        }
                    }
                    Ty::Ptr {
                        mutable,
                        volatile,
                        elem,
                    } => {
                        if end.is_none() {
                            self.diags.error(
                                "E0502",
                                span,
                                "slicing a raw pointer requires an explicit upper bound (e.g. 'ptr[0..len]')",
                            );
                        }
                        if let (Some(sv), Some(ev)) = (start_const, end_const)
                            && sv > ev
                        {
                            self.diags.error(
                                "E0502",
                                span,
                                format!("slice start index {sv} exceeds end index {ev}"),
                            );
                        }
                        self.expr_res[id.0 as usize] = ExprResolution::Slice {
                            base_place: None,
                            elem_ty: (*elem).clone(),
                            array_len: None,
                            is_ptr: true,
                            is_local_root: false,
                        };
                        Ty::Slice {
                            mutable,
                            volatile,
                            elem,
                        }
                    }
                    Ty::Error => Ty::Error,
                    other => {
                        self.diags.error(
                            "E0064",
                            span,
                            format!("cannot slice type '{}'", other.display()),
                        );
                        Ty::Error
                    }
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                let (resolved, res_ty) = self.check_match_expr(*scrutinee, arms, expected, span);
                self.match_exprs.insert(id, resolved);
                res_ty
            }
            ExprKind::If {
                cond,
                then_stmts,
                then_tail,
                else_branch,
            } => self.check_if_expr(
                id,
                *cond,
                then_stmts,
                *then_tail,
                else_branch.as_ref(),
                expected,
                span,
            ),
            ExprKind::Call {
                callee,
                callee_span,
                generic_args,
                args,
            } => {
                // Local variable or static holding a function pointer takes precedence when present
                if generic_args.is_empty() {
                    if let Some(v) = self.lookup_var(*callee).cloned() {
                        if matches!(v.ty, Ty::FnPtr { .. }) {
                            self.mark_var_used(*callee);
                            let ret = self.check_indirect_call(
                                id,
                                IndirectCallTarget::Local(*callee),
                                v.ty,
                                args,
                                span,
                            );
                            self.expr_types[id.0 as usize] = ret.clone();
                            return ret;
                        }
                    } else if let Some(sid) = self.lookup_static(None, *callee) {
                        let sty = self.statics[sid].ty.clone();
                        if matches!(sty, Ty::FnPtr { .. }) {
                            self.record_static_read(sid, *callee_span);
                            let ret = self.check_indirect_call(
                                id,
                                IndirectCallTarget::Static(sid),
                                sty,
                                args,
                                span,
                            );
                            self.expr_types[id.0 as usize] = ret.clone();
                            return ret;
                        }
                    }
                }
                if generic_args.is_empty()
                    && self.lookup_fn(None, *callee).is_none()
                    && self.lookup_generic_fn(None, *callee).is_none()
                {
                    let cname = self.interner.resolve(*callee);
                    if cname == "assert" {
                        if args.len() != 1 {
                            self.diags.error(
                                "E0053",
                                span,
                                format!("'assert' expects 1 argument, found {}", args.len()),
                            );
                            for a in args {
                                self.check_expr(*a, None);
                            }
                            return Ty::Error;
                        }
                        let cond_ty = self.check_expr(args[0], Some(&Ty::Bool));
                        if cond_ty != Ty::Bool && cond_ty != Ty::Error {
                            self.diags.error(
                                "E0070",
                                self.ast.expr(args[0]).span,
                                format!(
                                    "'assert' condition must be 'bool', found '{}'",
                                    cond_ty.display()
                                ),
                            );
                        }
                        self.expr_res[id.0 as usize] = ExprResolution::Assert;
                        self.expr_types[id.0 as usize] = Ty::Unit;
                        return Ty::Unit;
                    }
                    // Built-in bit manipulation intrinsics
                    let bit_op = match cname {
                        "clz" => Some(BitIntrinsicOp::Clz),
                        "ctz" => Some(BitIntrinsicOp::Ctz),
                        "popcnt" => Some(BitIntrinsicOp::Popcnt),
                        "bswap" => Some(BitIntrinsicOp::Bswap),
                        "bitrev" => Some(BitIntrinsicOp::Bitrev),
                        _ => None,
                    };
                    if let Some(bop) = bit_op {
                        if args.len() != 1 {
                            self.diags.error(
                                "E0066",
                                span,
                                format!("'{cname}' expects 1 argument, found {}", args.len()),
                            );
                            for a in args {
                                self.check_expr(*a, None);
                            }
                            return Ty::Error;
                        }
                        let mut arg_ty = self.check_expr(args[0], expected);
                        if arg_ty == Ty::IntLit {
                            arg_ty = expected
                                .filter(|t| t.is_int() && **t != Ty::IntLit)
                                .cloned()
                                .unwrap_or(Ty::U64);
                            self.expr_types[args[0].0 as usize] = arg_ty.clone();
                        }
                        if !arg_ty.is_int() && arg_ty != Ty::Error {
                            self.diags.error(
                                "E0071",
                                self.ast.expr(args[0]).span,
                                format!(
                                    "'{cname}' requires an integer operand, found '{}'",
                                    arg_ty.display()
                                ),
                            );
                            return Ty::Error;
                        }
                        if bop == BitIntrinsicOp::Bswap
                            && arg_ty.int_bits_for(self.ptr_bits).unwrap_or(64) < 16
                        {
                            self.diags.error(
                                "E0071",
                                self.ast.expr(args[0]).span,
                                "'bswap' requires an integer type of at least 16 bits",
                            );
                            return Ty::Error;
                        }
                        self.expr_volatile[id.0 as usize] = self.expr_volatile[args[0].0 as usize];
                        self.expr_res[id.0 as usize] = ExprResolution::BitIntrinsic(bop);
                        self.expr_types[id.0 as usize] = arg_ty.clone();
                        return arg_ty;
                    }
                    // Built-in bit rotation intrinsics (`rotl`, `rotr`)
                    let rot_op = match cname {
                        "rotl" => Some(RotIntrinsicOp::Rotl),
                        "rotr" => Some(RotIntrinsicOp::Rotr),
                        _ => None,
                    };
                    if let Some(rop) = rot_op {
                        if args.len() != 2 {
                            self.diags.error(
                                "E0066",
                                span,
                                format!("'{cname}' expects 2 arguments, found {}", args.len()),
                            );
                            for a in args {
                                self.check_expr(*a, None);
                            }
                            return Ty::Error;
                        }
                        let lt = self.check_expr(args[0], expected);
                        let hint = if lt != Ty::IntLit && lt != Ty::Error {
                            Some(&lt)
                        } else {
                            expected
                        };
                        let rt = self.check_expr(args[1], hint);
                        let mut resolved = self.unify_numeric(&lt, &rt, args[0], args[1]);
                        if resolved == Ty::IntLit {
                            resolved = Ty::U64;
                            self.expr_types[args[0].0 as usize] = Ty::U64;
                            self.expr_types[args[1].0 as usize] = Ty::U64;
                        }
                        if !resolved.is_int() && lt != Ty::Error && rt != Ty::Error {
                            self.diags.error(
                                "E0071",
                                span,
                                format!(
                                    "'{cname}' requires integer operands, found '{}' and '{}'",
                                    lt.display(),
                                    rt.display()
                                ),
                            );
                            return Ty::Error;
                        }
                        self.expr_volatile[id.0 as usize] = self.expr_volatile[args[0].0 as usize]
                            || self.expr_volatile[args[1].0 as usize];
                        self.expr_res[id.0 as usize] = ExprResolution::RotIntrinsic(rop);
                        self.expr_types[id.0 as usize] = resolved.clone();
                        return resolved;
                    }
                    // Built-in memory barriers, CPU wait/relax, & TLB flush (`fence`, `dmb`, `dsb`, `isb`, `cpu_relax`, `cpu_wait`, `tlb_invalidate`)
                    let barrier_op = match cname {
                        "fence" => Some(BarrierIntrinsicOp::Fence),
                        "dmb" => Some(BarrierIntrinsicOp::Dmb),
                        "dsb" => Some(BarrierIntrinsicOp::Dsb),
                        "isb" => Some(BarrierIntrinsicOp::Isb),
                        "cpu_relax" => Some(BarrierIntrinsicOp::CpuRelax),
                        "cpu_wait" => Some(BarrierIntrinsicOp::CpuWait),
                        "tlb_invalidate" => Some(BarrierIntrinsicOp::TlbInvalidate),
                        _ => None,
                    };
                    if let Some(bar) = barrier_op {
                        if !args.is_empty() {
                            self.diags.error(
                                "E0066",
                                span,
                                format!("'{cname}' takes no arguments, found {}", args.len()),
                            );
                            for a in args {
                                self.check_expr(*a, None);
                            }
                            return Ty::Error;
                        }
                        self.expr_res[id.0 as usize] = ExprResolution::Barrier(bar);
                        self.expr_types[id.0 as usize] = Ty::Unit;
                        return Ty::Unit;
                    }
                    if cname == "tlb_invalidate_addr" {
                        if args.len() != 1 {
                            self.diags.error(
                                "E0066",
                                span,
                                format!(
                                    "'tlb_invalidate_addr' expects 1 argument (vaddr: usize), found {}",
                                    args.len()
                                ),
                            );
                            for a in args {
                                self.check_expr(*a, None);
                            }
                            return Ty::Error;
                        }
                        let a0 = self.check_expr(args[0], Some(&Ty::Usize));
                        self.expect_assignable(&Ty::Usize, &a0, self.ast.expr(args[0]).span);
                        self.expr_res[id.0 as usize] = ExprResolution::TlbInvalidateAddr;
                        self.expr_types[id.0 as usize] = Ty::Unit;
                        return Ty::Unit;
                    }
                    // Built-in hardware cache-maintenance intrinsics (`dcache_*`, `icache_invalidate`)
                    let cache_op = match cname {
                        "dcache_clean" => Some(CacheIntrinsicOp::DcacheClean),
                        "dcache_invalidate" => Some(CacheIntrinsicOp::DcacheInvalidate),
                        "dcache_clean_invalidate" => Some(CacheIntrinsicOp::DcacheCleanInvalidate),
                        "icache_invalidate" => Some(CacheIntrinsicOp::IcacheInvalidate),
                        _ => None,
                    };
                    if let Some(cop) = cache_op {
                        if args.len() != 2 {
                            self.diags.error(
                                "E0066",
                                span,
                                format!(
                                    "'{cname}' expects 2 arguments (addr: usize, len: usize), found {}",
                                    args.len()
                                ),
                            );
                            for a in args {
                                self.check_expr(*a, None);
                            }
                            return Ty::Error;
                        }
                        let a0 = self.check_expr(args[0], Some(&Ty::Usize));
                        let a1 = self.check_expr(args[1], Some(&Ty::Usize));
                        self.expect_assignable(&Ty::Usize, &a0, self.ast.expr(args[0]).span);
                        self.expect_assignable(&Ty::Usize, &a1, self.ast.expr(args[1]).span);
                        self.expr_res[id.0 as usize] = ExprResolution::CacheOp(cop);
                        self.expr_types[id.0 as usize] = Ty::Unit;
                        return Ty::Unit;
                    }
                    if cname == "assert_eq" {
                        if args.len() != 2 {
                            self.diags.error(
                                "E0053",
                                span,
                                format!("'assert_eq' expects 2 arguments, found {}", args.len()),
                            );
                            for a in args {
                                self.check_expr(*a, None);
                            }
                            return Ty::Error;
                        }
                        let lhs_ty = self.check_expr(args[0], None);
                        let rhs_hint = if lhs_ty != Ty::IntLit
                            && lhs_ty != Ty::FloatLit
                            && lhs_ty != Ty::Error
                        {
                            Some(&lhs_ty)
                        } else {
                            None
                        };
                        let rhs_ty = self.check_expr(args[1], rhs_hint);
                        let (lty, rty) = if lhs_ty == Ty::IntLit && rhs_ty.is_int() {
                            (self.check_expr(args[0], Some(&rhs_ty)), rhs_ty)
                        } else if lhs_ty == Ty::IntLit && rhs_ty == Ty::IntLit {
                            let l = self.check_expr(args[0], Some(&Ty::U64));
                            let r = self.check_expr(args[1], Some(&Ty::U64));
                            (l, r)
                        } else if lhs_ty == Ty::FloatLit && rhs_ty.is_float() {
                            (self.check_expr(args[0], Some(&rhs_ty)), rhs_ty)
                        } else if lhs_ty == Ty::FloatLit && rhs_ty == Ty::FloatLit {
                            let def = if self.ptr_bits < 64 { Ty::F32 } else { Ty::F64 };
                            let l = self.check_expr(args[0], Some(&def));
                            let r = self.check_expr(args[1], Some(&def));
                            (l, r)
                        } else {
                            (lhs_ty, rhs_ty)
                        };
                        if lty != Ty::Error && rty != Ty::Error {
                            let comparable = lty == rty
                                && (lty.is_int()
                                    || lty.is_float()
                                    || lty == Ty::Bool
                                    || matches!(lty, Ty::Enum(_) | Ty::Ptr { .. }));
                            if !comparable {
                                self.diags.error(
                                    "E0070",
                                    span,
                                    format!(
                                        "'assert_eq' requires matching scalar operands, found '{}' and '{}'",
                                        lty.display(),
                                        rty.display()
                                    ),
                                );
                            }
                        }
                        self.expr_res[id.0 as usize] = ExprResolution::AssertEq;
                        self.expr_types[id.0 as usize] = Ty::Unit;
                        return Ty::Unit;
                    }
                }
                if let Some(g_idx) = self.lookup_generic_fn_checked(None, *callee, *callee_span) {
                    return self.check_generic_fn_call(
                        id,
                        g_idx,
                        *callee_span,
                        generic_args,
                        args,
                        expected,
                        span,
                    );
                }
                if !generic_args.is_empty() {
                    self.diags.error(
                        "E0039",
                        *callee_span,
                        format!(
                            "function '{}' takes no generic arguments",
                            self.interner.resolve(*callee)
                        ),
                    );
                }
                let Some(fn_id) = self.lookup_fn_checked(None, *callee, *callee_span) else {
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
                generic_args,
                args,
            } => {
                if let Some(target_mod) = self.resolve_ns_alias(*ns) {
                    if let Some(g_idx) =
                        self.lookup_generic_fn_checked(Some(target_mod), *callee, *callee_span)
                    {
                        return self.check_generic_fn_call(
                            id,
                            g_idx,
                            *callee_span,
                            generic_args,
                            args,
                            expected,
                            span,
                        );
                    }
                    if !generic_args.is_empty() {
                        self.diags.error(
                            "E0039",
                            *callee_span,
                            format!(
                                "function '{}' takes no generic arguments",
                                self.interner.resolve(*callee)
                            ),
                        );
                    }
                    let Some(fn_id) =
                        self.lookup_fn_checked(Some(target_mod), *callee, *callee_span)
                    else {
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
                } else if let Some(place) = self.resolve_ident_atomic_place(*ns, *ns_span) {
                    self.mark_var_used(*ns);
                    self.check_atomic_method(id, place, *callee, *callee_span, args, span)
                } else if let Some(ret) = self.try_check_ident_struct_method(
                    id,
                    *ns,
                    *callee,
                    *callee_span,
                    generic_args,
                    args,
                    expected,
                    span,
                ) {
                    ret
                } else {
                    self.diags.error(
                        "E0081",
                        *ns_span,
                        format!(
                            "unknown import namespace or variable '{}'",
                            self.interner.resolve(*ns)
                        ),
                    );
                    for a in args {
                        self.check_expr(*a, None);
                    }
                    Ty::Error
                }
            }
            ExprKind::MethodCall {
                receiver,
                method,
                method_span,
                generic_args,
                args,
            } => {
                let place_opt = self.resolve_place_or_check_expr(*receiver);
                if let Some(atomic_place) = self.extract_atomic_place(&place_opt, *receiver, span) {
                    self.check_atomic_method(id, atomic_place, *method, *method_span, args, span)
                } else {
                    self.dispatch_struct_method(
                        id,
                        place_opt,
                        Some(*receiver),
                        *method,
                        *method_span,
                        generic_args,
                        args,
                        expected,
                        span,
                    )
                }
            }
            ExprKind::IndirectCall { callee, args } => {
                let cty = self.check_expr(*callee, None);
                self.check_indirect_call(id, IndirectCallTarget::Expr(*callee), cty, args, span)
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
                    UnaryOp::Neg => {
                        if let ExprKind::IntLit(val) = self.ast.expr(*expr).kind {
                            if let Some(exp) = expected.filter(|t| t.is_int() && **t != Ty::IntLit)
                            {
                                let bits = exp.int_bits_for(self.ptr_bits).unwrap_or(64);
                                if exp.is_signed() {
                                    let max_neg = 1u128 << (bits - 1);
                                    if val > max_neg {
                                        self.diags.error(
                                            "E0041",
                                            span,
                                            format!(
                                                "integer literal -{val} does not fit in type '{}'",
                                                exp.display()
                                            ),
                                        );
                                    }
                                    let mask = if bits == 64 {
                                        u64::MAX as u128
                                    } else {
                                        (1u128 << bits) - 1
                                    };
                                    self.expr_types[expr.0 as usize] = exp.clone();
                                    self.expr_res[id.0 as usize] =
                                        ExprResolution::ConstInt(0u128.wrapping_sub(val) & mask);
                                    exp.clone()
                                } else {
                                    self.check_expr(*expr, expected)
                                }
                            } else {
                                self.expr_types[expr.0 as usize] = Ty::IntLit;
                                Ty::IntLit
                            }
                        } else {
                            let t = self.check_expr(*expr, expected);
                            if !t.is_int() && !t.is_float() && t != Ty::Error {
                                self.diags.error(
                                    "E0068",
                                    span,
                                    format!(
                                        "unary operator requires numeric operand, found '{}'",
                                        t.display()
                                    ),
                                );
                            }
                            if t.is_float() {
                                self.check_fp_allowed(&t, span);
                            }
                            t
                        }
                    }
                    UnaryOp::BitNot => {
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
                    UnaryOp::Deref => {
                        let t = self.check_expr(*expr, None);
                        match t {
                            Ty::Ptr { volatile, elem, .. } => {
                                if volatile {
                                    self.expr_volatile[id.0 as usize] = true;
                                    if let Some(cur) = self.current_fn {
                                        self.fn_reads_volatile.insert(cur, true);
                                    }
                                }
                                *elem
                            }
                            Ty::Error => Ty::Error,
                            other => {
                                self.diags.error(
                                    "E0064",
                                    span,
                                    format!(
                                        "cannot dereference non-pointer type '{}'",
                                        other.display()
                                    ),
                                );
                                Ty::Error
                            }
                        }
                    }
                    UnaryOp::AddrOf | UnaryOp::AddrOfMut => {
                        let req_mut = *op == UnaryOp::AddrOfMut;
                        if self.is_mmio_expr(*expr) {
                            self.diags.push(
                                Diagnostic::error(
                                    "E0114",
                                    span,
                                    "cannot take pointer to MMIO block or register",
                                )
                                .with_note(
                                    "raw pointers would bypass Mantle's volatile, width, and ro/wo/w1c MMIO guarantees",
                                ),
                            );
                            Ty::Error
                        } else if let Some(place) = self.resolve_place(*expr, req_mut) {
                            if let Some((endian, sname)) = self.place_strips_endian(&place) {
                                self.diags.error(
                                    "E0014",
                                    span,
                                    format!(
                                        "cannot take pointer to multi-byte field in '{}' struct '{}' (read or write the field by value instead)",
                                        endian.attr_name(),
                                        self.interner.resolve(sname)
                                    ),
                                );
                                Ty::Error
                            } else {
                                if let PlaceBase::Static(sid) = place.base {
                                    self.record_static_read(sid, span);
                                    if req_mut {
                                        self.record_static_write(sid, span);
                                    }
                                }
                                let elem_ty = place.ty.clone();
                                let volatile = place.volatile;
                                self.expr_res[id.0 as usize] = ExprResolution::AddrOf(place);
                                Ty::Ptr {
                                    mutable: req_mut,
                                    volatile,
                                    elem: Box::new(elem_ty),
                                }
                            }
                        } else {
                            Ty::Error
                        }
                    }
                };
                self.expr_volatile[id.0 as usize] =
                    self.expr_volatile[id.0 as usize] || self.expr_volatile[expr.0 as usize];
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
                        let rhs_hint = if lt != Ty::IntLit && lt != Ty::FloatLit {
                            Some(&lt)
                        } else {
                            None
                        };
                        let rt = self.check_expr(*rhs, rhs_hint);
                        let mut resolved = self.unify_numeric(&lt, &rt, *lhs, *rhs);
                        if resolved == Ty::FloatLit {
                            let def = if self.ptr_bits < 64 { Ty::F32 } else { Ty::F64 };
                            self.expr_types[lhs.0 as usize] = def.clone();
                            self.expr_types[rhs.0 as usize] = def.clone();
                            resolved = def;
                        }
                        if resolved.is_float() {
                            self.check_fp_allowed(&resolved, span);
                        }
                        let both_ptrs = matches!((&lt, &rt), (Ty::Ptr { .. }, Ty::Ptr { .. }));
                        if matches!(
                            op,
                            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge
                        ) && !resolved.is_int()
                            && !resolved.is_float()
                            && !both_ptrs
                            && resolved != Ty::Error
                        {
                            self.diags.error(
                                "E0069",
                                span,
                                format!(
                                    "ordering comparison requires numeric or pointer operands, found '{}'",
                                    resolved.display()
                                ),
                            );
                        } else if !both_ptrs
                            && lt != rt
                            && lt != Ty::IntLit
                            && rt != Ty::IntLit
                            && lt != Ty::FloatLit
                            && rt != Ty::FloatLit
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
                        if self.is_linear_ty(&lt) || self.is_linear_ty(&rt) {
                            let offending = if self.is_linear_ty(&lt) { &lt } else { &rt };
                            self.diags.push(
                                Diagnostic::error(
                                    "E0702",
                                    span,
                                    format!(
                                        "cannot compare linear type '{}' with '=='/'!='",
                                        self.display_ty_named(offending)
                                    ),
                                )
                                .with_note("use 'match' or a method taking '&self' instead"),
                            );
                        }
                        Ty::Bool
                    }
                    BinaryOp::Add
                    | BinaryOp::Sub
                    | BinaryOp::Mul
                    | BinaryOp::WrapAdd
                    | BinaryOp::WrapSub
                    | BinaryOp::WrapMul
                    | BinaryOp::SatAdd
                    | BinaryOp::SatSub
                    | BinaryOp::SatMul
                    | BinaryOp::Div
                    | BinaryOp::Rem
                    | BinaryOp::BitAnd
                    | BinaryOp::BitOr
                    | BinaryOp::BitXor
                    | BinaryOp::Shl
                    | BinaryOp::Shr => {
                        let lt = self.check_expr(*lhs, expected);
                        let hint = if lt != Ty::IntLit && lt != Ty::FloatLit && lt != Ty::Error {
                            Some(&lt)
                        } else {
                            expected
                        };
                        let rt = self.check_expr(*rhs, hint);
                        let resolved = self.unify_numeric(&lt, &rt, *lhs, *rhs);
                        let float_op_ok = resolved.is_float()
                            && matches!(
                                op,
                                BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div
                            );
                        if !resolved.is_int() && !float_op_ok && lt != Ty::Error && rt != Ty::Error
                        {
                            self.diags.error(
                                "E0071",
                                span,
                                format!(
                                    "arithmetic/bitwise operator requires compatible numeric operands, found '{}' and '{}'",
                                    lt.display(),
                                    rt.display()
                                ),
                            );
                            Ty::Error
                        } else {
                            if resolved.is_float() {
                                self.check_fp_allowed(&resolved, span);
                            }
                            if matches!(op, BinaryOp::Div | BinaryOp::Rem)
                                && self.ptr_bits < 64
                                && matches!(resolved, Ty::U64 | Ty::I64)
                            {
                                self.diags.push(
                                    Diagnostic::error(
                                        "E0608",
                                        span,
                                        "64-bit integer division/remainder on 32-bit targets requires software runtime libcalls, which are forbidden in Mantle",
                                    )
                                    .with_note(
                                        "use 32-bit integers ('u32'/'i32'/'usize') or power-of-two shifts/masks on 32-bit MCUs",
                                    ),
                                );
                            }
                            if matches!(op, BinaryOp::Shl | BinaryOp::Shr)
                                && let Some(bits) = resolved.int_bits_for(self.ptr_bits)
                                && let Some(cval) = self.try_eval_const_int(*rhs, &resolved)
                                && cval >= bits as u128
                            {
                                self.diags.error(
                                    "E0503",
                                    self.ast.expr(*rhs).span,
                                    format!(
                                        "shift amount out of bounds for type '{}' (must be < {bits})",
                                        resolved.display()
                                    ),
                                );
                            }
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
                let hint = if (target.is_int() || target.is_float())
                    && matches!(
                        &self.ast.expr(*expr).kind,
                        ExprKind::IntLit(_)
                            | ExprKind::FloatLit(_)
                            | ExprKind::Unary {
                                op: UnaryOp::Neg,
                                ..
                            }
                    ) {
                    Some(&target)
                } else {
                    None
                };
                let src_ty = self.check_expr(*expr, hint);
                self.expr_volatile[id.0 as usize] = self.expr_volatile[expr.0 as usize];
                let is_scalar_enum = |t: &Ty| match t {
                    Ty::Enum(idx) => !self.enums[*idx].is_tagged,
                    _ => false,
                };
                let scalar_cast =
                    (src_ty.is_int() || src_ty == Ty::Bool || is_scalar_enum(&src_ty))
                        && (target.is_int() || target == Ty::Bool || is_scalar_enum(&target));
                let float_cast = (src_ty.is_float() && (target.is_float() || target.is_int()))
                    || (src_ty.is_int() && target.is_float());
                if float_cast {
                    self.check_fp_allowed(&src_ty, span);
                    self.check_fp_allowed(&target, span);
                }
                let ptr_cast = matches!(&src_ty, Ty::Ptr { .. } | Ty::FnPtr { .. })
                    && (matches!(&target, Ty::Ptr { .. }) || target.is_int())
                    || (src_ty.is_int() && matches!(&target, Ty::Ptr { .. }));
                let slice_cast = matches!(
                    (&src_ty, &target),
                    (Ty::Slice { elem: e1, .. }, Ty::Slice { elem: e2, .. }) if e1 == e2
                );
                if self.is_linear_ty(&src_ty) || self.is_linear_ty(&target) {
                    let offending = if self.is_linear_ty(&src_ty) {
                        &src_ty
                    } else {
                        &target
                    };
                    self.diags.push(
                        Diagnostic::error(
                            "E0702",
                            span,
                            format!(
                                "cannot cast linear type '{}' with 'as'",
                                self.display_ty_named(offending)
                            ),
                        )
                        .with_note("destructure or match the linear value explicitly instead"),
                    );
                } else if !scalar_cast
                    && !float_cast
                    && !ptr_cast
                    && !slice_cast
                    && src_ty != Ty::Error
                    && target != Ty::Error
                {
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
            ExprKind::Try(inner) => {
                if self.defer_depth > 0 {
                    self.diags
                        .error("E0057", span, "'?' cannot be used inside a 'defer' block");
                }
                let inner_ty = self.check_expr(*inner, None);
                self.expr_volatile[id.0 as usize] = self.expr_volatile[inner.0 as usize];
                let Ty::Enum(src_eidx) = inner_ty else {
                    if inner_ty != Ty::Error {
                        self.diags.error(
                            "E0079",
                            span,
                            format!(
                                "'?' requires a 'Result<T, E>' or 'Option<T>' tagged enum, found '{}'",
                                inner_ty.display()
                            ),
                        );
                    }
                    return Ty::Error;
                };
                let src_en = &self.enums[src_eidx];
                if !src_en.is_tagged || src_en.variants.len() != 2 {
                    self.diags.error(
                        "E0079",
                        span,
                        format!(
                            "'?' requires a 2-variant 'Result' (Ok/Err) or 'Option' (Some/None) tagged enum, found '{}'",
                            self.interner.resolve(src_en.name)
                        ),
                    );
                    return Ty::Error;
                }
                // Identify Result(Ok/Err) vs Option(Some/None) by variant names
                let mut ok_var: Option<(i128, Ty)> = None;
                let mut err_var: Option<(i128, Option<Ty>, bool)> = None; // (tag, payload, is_result)
                for (&vsym, &vtag) in &src_en.variants {
                    match self.interner.resolve(vsym) {
                        "Ok" => {
                            if let Some(pt) = src_en.variant_payloads.get(&vsym) {
                                ok_var = Some((vtag, pt.clone()));
                            }
                        }
                        "Err" => {
                            if let Some(pt) = src_en.variant_payloads.get(&vsym) {
                                err_var = Some((vtag, Some(pt.clone()), true));
                            }
                        }
                        "Some" => {
                            if let Some(pt) = src_en.variant_payloads.get(&vsym) {
                                ok_var = Some((vtag, pt.clone()));
                            }
                        }
                        "None" if !src_en.variant_payloads.contains_key(&vsym) => {
                            err_var = Some((vtag, None, false));
                        }
                        _ => {}
                    }
                }
                let (Some((ok_val, ok_ty)), Some((_, err_payload_ty, is_result))) =
                    (ok_var, err_var)
                else {
                    self.diags.error(
                        "E0079",
                        span,
                        format!(
                            "'?' requires 'Ok(T)'/'Err(E)' or 'Some(T)'/'None' variants on enum '{}'",
                            self.interner.resolve(src_en.name)
                        ),
                    );
                    return Ty::Error;
                };
                let ok_tag = i128_to_raw_bits(ok_val, &src_en.backing_ty, self.ptr_bits);
                let Ty::Enum(ret_eidx) = self.current_ret_ty.clone() else {
                    self.diags.error(
                        "E0079",
                        span,
                        format!(
                            "'?' cannot propagate error in a function returning '{}'",
                            self.current_ret_ty.display()
                        ),
                    );
                    return Ty::Error;
                };
                let ret_en = &self.enums[ret_eidx];
                let expected_err_name = if is_result { "Err" } else { "None" };
                let ret_err_match = ret_en.variants.iter().find_map(|(&vsym, &vtag)| {
                    if self.interner.resolve(vsym) == expected_err_name {
                        Some((vtag, ret_en.variant_payloads.get(&vsym).cloned()))
                    } else {
                        None
                    }
                });
                let Some((ret_err_val, ret_err_payload)) = ret_err_match else {
                    self.diags.error(
                        "E0079",
                        span,
                        format!(
                            "'?' expects enclosing function to return an enum with a '{expected_err_name}' variant, found '{}'",
                            self.interner.resolve(ret_en.name)
                        ),
                    );
                    return Ty::Error;
                };
                let ret_err_tag = i128_to_raw_bits(ret_err_val, &ret_en.backing_ty, self.ptr_bits);
                if ret_err_payload != err_payload_ty {
                    self.diags.error(
                        "E0079",
                        span,
                        format!(
                            "'?' error type mismatch: expression has '{}', enclosing function expects '{}'",
                            err_payload_ty
                                .as_ref()
                                .map(Ty::display)
                                .unwrap_or_else(|| "()".into()),
                            ret_err_payload
                                .as_ref()
                                .map(Ty::display)
                                .unwrap_or_else(|| "()".into())
                        ),
                    );
                    return Ty::Error;
                }
                self.expr_res[id.0 as usize] = ExprResolution::TryOp {
                    src_enum_idx: src_eidx,
                    ok_tag,
                    ok_ty: ok_ty.clone(),
                    err_payload_ty,
                    ret_enum_idx: ret_eidx,
                    ret_err_tag,
                };
                ok_ty
            }
            ExprKind::Path {
                ns,
                base,
                base_span,
                base_generic_args,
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
                let enum_idx = if ns.is_none()
                    && base_generic_args.is_empty()
                    && self.interner.resolve(*base) == "Self"
                {
                    match self.current_impl_target {
                        Some(ImplTarget::Enum(ei)) => Some(ei),
                        _ => None,
                    }
                } else if !base_generic_args.is_empty() {
                    if let Some(tmpl) =
                        self.lookup_generic_enum_checked(target_mod, *base, *base_span)
                    {
                        self.instantiate_enum_from_ast_args(tmpl, base_generic_args, span)
                    } else {
                        None
                    }
                } else if let Some(idx) = self.lookup_enum(target_mod, *base) {
                    Some(idx)
                } else if let Some(tmpl) =
                    self.lookup_generic_enum_checked(target_mod, *base, *base_span)
                {
                    if let Some(Ty::Enum(exp_ei)) = expected
                        && self
                            .mono_enum_origin
                            .get(exp_ei)
                            .is_some_and(|(t, _)| *t == tmpl)
                    {
                        Some(*exp_ei)
                    } else {
                        self.diags.push(
                            Diagnostic::error(
                                "E0039",
                                span,
                                format!(
                                    "cannot infer generic arguments for '{}::{}'",
                                    self.interner.resolve(*base),
                                    self.interner.resolve(*member)
                                ),
                            )
                            .with_note(
                                "specify explicit arguments like 'Option::<u32>::None' or add a type annotation",
                            ),
                        );
                        return Ty::Error;
                    }
                } else {
                    self.lookup_enum_checked(target_mod, *base, *base_span)
                };
                let Some(enum_idx) = enum_idx else {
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
                if en.variant_payloads.contains_key(member) {
                    self.diags.error(
                        "E0075",
                        *member_span,
                        format!(
                            "enum variant '{}::{}' requires a payload argument",
                            self.interner.resolve(en.name),
                            self.interner.resolve(*member)
                        ),
                    );
                    return Ty::Error;
                }
                let raw = i128_to_raw_bits(val, &en.backing_ty, self.ptr_bits);
                self.expr_res[id.0 as usize] = ExprResolution::EnumVariant {
                    enum_idx,
                    value: raw,
                };
                Ty::Enum(enum_idx)
            }
            ExprKind::PathCall {
                ns,
                base,
                base_span,
                base_generic_args,
                member,
                member_span,
                member_generic_args,
                args,
            } => self.check_path_call_expr(
                id,
                ns.as_ref(),
                *base,
                *base_span,
                base_generic_args,
                *member,
                *member_span,
                member_generic_args,
                args,
                expected,
                span,
            ),
            ExprKind::StructLit {
                ns,
                name,
                name_span,
                generic_args,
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
                let struct_idx = if ns.is_none()
                    && generic_args.is_empty()
                    && self.interner.resolve(*name) == "Self"
                {
                    match self.current_impl_target {
                        Some(ImplTarget::Struct(si)) => Some(si),
                        _ => None,
                    }
                } else if !generic_args.is_empty() {
                    if let Some(tmpl) =
                        self.lookup_generic_struct_checked(target_mod, *name, *name_span)
                    {
                        self.instantiate_struct_from_ast_args(tmpl, generic_args, span)
                    } else {
                        None
                    }
                } else if let Some(idx) = self.lookup_struct(target_mod, *name) {
                    Some(idx)
                } else if let Some(tmpl) =
                    self.lookup_generic_struct_checked(target_mod, *name, *name_span)
                {
                    if let Some(Ty::Struct(exp_si)) = expected
                        && self
                            .mono_struct_origin
                            .get(exp_si)
                            .is_some_and(|(t, _)| *t == tmpl)
                    {
                        Some(*exp_si)
                    } else {
                        self.infer_generic_struct_from_lit(tmpl, fields, span)
                    }
                } else {
                    self.lookup_struct_checked(target_mod, *name, *name_span)
                };
                let Some(struct_idx) = struct_idx else {
                    self.diags.error(
                        "E0076",
                        *name_span,
                        format!("unknown struct '{}'", self.interner.resolve(*name)),
                    );
                    for &(_, _, f_expr) in fields {
                        self.check_expr(f_expr, None);
                    }
                    return Ty::Error;
                };
                self.check_struct_lit_vis(struct_idx, *name_span);
                if let Some(bw) = self.structs[struct_idx].bitfield_width {
                    let reg_ty = Ty::from_reg_width(bw);
                    if fields.len() == 1 && self.interner.resolve(fields[0].0) == "raw" {
                        let actual = self.check_expr(fields[0].2, Some(&reg_ty));
                        self.expect_assignable(&reg_ty, &actual, self.ast.expr(fields[0].2).span);
                        self.expr_volatile[id.0 as usize] =
                            self.expr_volatile[fields[0].2.0 as usize];
                        self.expr_res[id.0 as usize] = ExprResolution::BitfieldLit {
                            struct_idx,
                            width: bw,
                            is_raw: true,
                        };
                        self.expr_types[id.0 as usize] = Ty::Struct(struct_idx);
                        return Ty::Struct(struct_idx);
                    }
                    let bfs = self.structs[struct_idx].bitfields.clone();
                    let mut seen_bf: HashSet<SymbolId> = HashSet::new();
                    let mut any_vol = false;
                    for &(f_sym, f_span, f_expr) in fields {
                        let Some(bf) = bfs.get(&f_sym) else {
                            self.diags.error(
                                "E0063",
                                f_span,
                                format!(
                                    "bitfield struct '{}' has no field '{}'",
                                    self.interner.resolve(*name),
                                    self.interner.resolve(f_sym)
                                ),
                            );
                            self.check_expr(f_expr, None);
                            continue;
                        };
                        if !seen_bf.insert(f_sym) {
                            self.diags.error(
                                "E0077",
                                f_span,
                                format!(
                                    "duplicate field '{}' in bitfield struct literal",
                                    self.interner.resolve(f_sym)
                                ),
                            );
                        }
                        let exp_ty = if bf.is_single_bit {
                            Ty::Bool
                        } else {
                            reg_ty.clone()
                        };
                        let actual = self.check_expr(f_expr, Some(&exp_ty));
                        self.expect_assignable(&exp_ty, &actual, self.ast.expr(f_expr).span);
                        any_vol |= self.expr_volatile[f_expr.0 as usize];
                    }
                    self.expr_volatile[id.0 as usize] = any_vol;
                    self.expr_res[id.0 as usize] = ExprResolution::BitfieldLit {
                        struct_idx,
                        width: bw,
                        is_raw: false,
                    };
                    self.expr_types[id.0 as usize] = Ty::Struct(struct_idx);
                    return Ty::Struct(struct_idx);
                }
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
                    let init_exp = match exp_ty {
                        Ty::Atomic(ak) => ak.inner_ty(),
                        other => other.clone(),
                    };
                    let actual = self.check_expr(f_expr, Some(&init_exp));
                    self.expect_assignable(&init_exp, &actual, self.ast.expr(f_expr).span);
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
                if self.is_linear_ty(&final_elem) {
                    self.diags.push(
                        Diagnostic::error(
                            "E0702",
                            span,
                            format!(
                                "fixed-size array literal of linear type '{}' is not supported",
                                self.display_ty_named(&final_elem)
                            ),
                        )
                        .with_note(
                            "store linear handles in named fields of a '@linear struct' instead",
                        ),
                    );
                }
                Ty::Array {
                    elem: Box::new(final_elem),
                    len: elems.len() as u64,
                }
            }
            ExprKind::ArrayRepeat { value, len } => {
                let resolved_len = match self.eval_const_int(*len, &Ty::Usize) {
                    Some(v) => v as u64,
                    None => {
                        self.diags.error(
                            "E0042",
                            self.ast.expr(*len).span,
                            "array repeat length must be a compile-time constant integer expression",
                        );
                        1
                    }
                };
                if resolved_len == 0 {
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
                if self.is_linear_ty(&final_elem) {
                    self.diags.push(
                        Diagnostic::error(
                            "E0702",
                            span,
                            format!(
                                "cannot repeat linear value of type '{}' in an array initializer",
                                self.display_ty_named(&final_elem)
                            ),
                        )
                        .with_note("linear values are move-only and cannot be duplicated"),
                    );
                }
                Ty::Array {
                    elem: Box::new(final_elem),
                    len: resolved_len,
                }
            }
            ExprKind::SizeOf(ty_id) => {
                let ty = self.resolve_type(*ty_id);
                let (sz, _) = self.layout_of(&ty, span);
                self.expr_res[id.0 as usize] = ExprResolution::ConstInt(sz as u128);
                Ty::Usize
            }
            ExprKind::AlignOf(ty_id) => {
                let ty = self.resolve_type(*ty_id);
                let (_, al) = self.layout_of(&ty, span);
                self.expr_res[id.0 as usize] = ExprResolution::ConstInt(al as u128);
                Ty::Usize
            }
            ExprKind::OffsetOf {
                ty: ty_id,
                field,
                field_span,
            } => {
                let ty = self.resolve_type(*ty_id);
                if let Ty::Struct(sidx) = ty {
                    if let Some(&fidx) = self.structs[sidx].field_index.get(field) {
                        self.check_struct_field_vis(sidx, fidx, *field_span);
                        let off = self.field_offset_of(sidx, fidx, span);
                        self.expr_res[id.0 as usize] = ExprResolution::ConstInt(off as u128);
                    } else {
                        self.diags.error(
                            "E0063",
                            *field_span,
                            format!(
                                "struct '{}' has no field '{}'",
                                self.interner.resolve(self.structs[sidx].name),
                                self.interner.resolve(*field)
                            ),
                        );
                    }
                } else if ty != Ty::Error {
                    self.diags.error(
                        "E0063",
                        span,
                        format!(
                            "'offset_of' requires a struct type, found '{}'",
                            ty.display()
                        ),
                    );
                }
                Ty::Usize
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
        if *lt == Ty::FloatLit && rt.is_float() {
            self.expr_types[lhs.0 as usize] = rt.clone();
            return rt.clone();
        }
        if *rt == Ty::FloatLit && lt.is_float() {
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
        if *actual == Ty::FloatLit && expected.is_float() {
            return;
        }
        // Safe mut -> const widening for pointers and slices (preserving volatile)
        if let (
            Ty::Ptr {
                mutable: false,
                volatile: exp_v,
                elem: exp_e,
            },
            Ty::Ptr {
                mutable: true,
                volatile: act_v,
                elem: act_e,
            },
        ) = (expected, actual)
            && exp_e == act_e
            && exp_v == act_v
        {
            return;
        }
        if let (
            Ty::Slice {
                mutable: false,
                volatile: exp_v,
                elem: exp_e,
            },
            Ty::Slice {
                mutable: true,
                volatile: act_v,
                elem: act_e,
            },
        ) = (expected, actual)
            && exp_e == act_e
            && exp_v == act_v
        {
            return;
        }
        // Sound effect subtyping & stack-cap widening for function pointers:
        // `@irq_safe fn(...)` -> `@no_fp fn(...)` / `@no_alloc fn(...)` -> `fn(...)`
        // `@forbid(E) fn(...)` -> `fn(...)` (covariant guarantee: E_forbid ⊆ A_forbid)
        // `fn(...)` -> `@requires(R) fn(...)` (contravariant requirement: A_req ⊆ E_req)
        if let (
            Ty::FnPtr {
                params: ep,
                ret: er,
                no_fp: e_nofp,
                irq_safe: e_irq,
                no_alloc: e_noalloc,
                custom: e_custom,
                max_stack: e_stk,
                ..
            },
            Ty::FnPtr {
                params: ap,
                ret: ar,
                no_fp: a_nofp,
                irq_safe: a_irq,
                no_alloc: a_noalloc,
                custom: a_custom,
                max_stack: a_stk,
                ..
            },
        ) = (expected, actual)
            && ep == ap
            && er == ar
        {
            let empty = BTreeSet::new();
            let (e_forbids, e_requires) = match e_custom {
                Some(c) => (&c.forbids, &c.requires),
                None => (&empty, &empty),
            };
            let (a_forbids, a_requires) = match a_custom {
                Some(c) => (&c.forbids, &c.requires),
                None => (&empty, &empty),
            };
            let builtin_effects_ok =
                (!*e_irq || *a_irq) && (!*e_nofp || *a_nofp) && (!*e_noalloc || *a_noalloc);
            let custom_effects_ok =
                e_forbids.is_subset(a_forbids) && a_requires.is_subset(e_requires);
            let stack_ok = match (e_stk, a_stk) {
                (None, _) => true,
                (Some(ec), Some(ac)) => *ac <= *ec,
                (Some(_), None) => false,
            };
            if builtin_effects_ok && custom_effects_ok && stack_ok {
                return;
            }
            if !builtin_effects_ok {
                self.diags.error(
                    "E0303",
                    span,
                    format!(
                        "function pointer effect mismatch: expected '{}', found '{}'",
                        expected.display(),
                        actual.display()
                    ),
                );
                return;
            }
            if !custom_effects_ok {
                self.diags.error(
                    "E0714",
                    span,
                    format!(
                        "function pointer custom effect mismatch: expected '{}', found '{}'",
                        expected.display(),
                        actual.display()
                    ),
                );
                return;
            }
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
            Ty::U64 => val <= u64::MAX as u128,
            Ty::Usize => {
                if self.ptr_bits == 32 {
                    val <= u32::MAX as u128
                } else {
                    val <= u64::MAX as u128
                }
            }
            Ty::I8 => val <= i8::MAX as u128,
            Ty::I16 => val <= i16::MAX as u128,
            Ty::I32 => val <= i32::MAX as u128,
            Ty::I64 => val <= i64::MAX as u128,
            Ty::Isize => {
                if self.ptr_bits == 32 {
                    val <= i32::MAX as u128
                } else {
                    val <= i64::MAX as u128
                }
            }
            _ => true,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn try_check_ident_struct_method(
        &mut self,
        id: ExprId,
        ident: SymbolId,
        method: SymbolId,
        method_span: Span,
        generic_args: &[GenericArg],
        args: &[ExprId],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<Ty> {
        let place = if let Some(v) = self.lookup_var(ident).cloned() {
            self.mark_var_used(ident);
            ResolvedPlace {
                base: PlaceBase::Local(ident),
                projs: Vec::new(),
                ty: v.ty,
                mutable: v.mutable,
                volatile: false,
                is_local_root: true,
            }
        } else {
            let sid = self.lookup_static(None, ident)?;
            let st = self.statics[sid].clone();
            ResolvedPlace {
                base: PlaceBase::Static(sid),
                projs: Vec::new(),
                ty: st.ty,
                mutable: st.mutable,
                volatile: false,
                is_local_root: false,
            }
        };
        Some(self.dispatch_struct_method(
            id,
            Some(place),
            None,
            method,
            method_span,
            generic_args,
            args,
            expected,
            span,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn check_field_with_base_ty(
        &mut self,
        id: ExprId,
        base: ExprId,
        base_ty: Ty,
        field: SymbolId,
        field_span: Span,
        expected: Option<&Ty>,
        span: Span,
    ) -> Ty {
        match base_ty {
            Ty::Module(target_mod) => {
                if let Some(block_idx) = self.lookup_mmio(Some(target_mod), field) {
                    Ty::MmioBlock(block_idx)
                } else if let Some(sid) = self.lookup_static(Some(target_mod), field) {
                    self.record_static_read(sid, span);
                    self.expr_res[id.0 as usize] = ExprResolution::Static(sid);
                    self.statics[sid].ty.clone()
                } else if let Some(esid) = self.lookup_extern_symbol(Some(target_mod), field) {
                    self.expr_res[id.0 as usize] = ExprResolution::ExternSymbol(esid);
                    Ty::Usize
                } else if let Some((cty, cval)) = self.lookup_const(Some(target_mod), field) {
                    self.expr_res[id.0 as usize] = ExprResolution::ConstInt(cval);
                    cty
                } else if let Some(fid) = self.lookup_fn(Some(target_mod), field) {
                    self.expr_res[id.0 as usize] = ExprResolution::FnValue(fid);
                    self.build_fn_value_ty(fid, expected, field_span)
                } else if let Some(block_idx) =
                    self.lookup_mmio_checked(Some(target_mod), field, field_span)
                {
                    Ty::MmioBlock(block_idx)
                } else if let Some(sid) =
                    self.lookup_static_checked(Some(target_mod), field, field_span)
                {
                    self.record_static_read(sid, span);
                    self.expr_res[id.0 as usize] = ExprResolution::Static(sid);
                    self.statics[sid].ty.clone()
                } else if let Some(esid) =
                    self.lookup_extern_symbol_checked(Some(target_mod), field, field_span)
                {
                    self.expr_res[id.0 as usize] = ExprResolution::ExternSymbol(esid);
                    Ty::Usize
                } else if let Some((cty, cval)) =
                    self.lookup_const_checked(Some(target_mod), field, field_span)
                {
                    self.expr_res[id.0 as usize] = ExprResolution::ConstInt(cval);
                    cty
                } else if let Some(fid) =
                    self.lookup_fn_checked(Some(target_mod), field, field_span)
                {
                    self.expr_res[id.0 as usize] = ExprResolution::FnValue(fid);
                    self.build_fn_value_ty(fid, expected, field_span)
                } else {
                    self.diags.error(
                        "E0060",
                        field_span,
                        format!(
                            "imported module has no item '{}'",
                            self.interner.resolve(field)
                        ),
                    );
                    Ty::Error
                }
            }
            Ty::MmioBlock(block_idx) | Ty::MmioHandle(block_idx) => {
                let b = &self.mmio_blocks[block_idx];
                if matches!(base_ty, Ty::MmioBlock(_)) && b.base_addr.is_none() {
                    self.diags.error(
                        "E0118",
                        span,
                        format!(
                            "cannot access register on reusable MMIO type '{}'; instantiate it first with '{} @ <addr>'",
                            self.interner.resolve(b.name),
                            self.interner.resolve(b.name)
                        ),
                    );
                    Ty::Error
                } else if let Some(&reg_idx) = b.reg_by_name.get(&field) {
                    if b.regs[reg_idx].array.is_some() {
                        Ty::MmioArrayRef {
                            block: block_idx,
                            reg: reg_idx,
                        }
                    } else {
                        Ty::MmioRegRef {
                            block: block_idx,
                            reg: reg_idx,
                        }
                    }
                } else {
                    self.diags.error(
                        "E0110",
                        field_span,
                        format!(
                            "MMIO block '{}' has no register '{}'",
                            self.interner.resolve(b.name),
                            self.interner.resolve(field)
                        ),
                    );
                    Ty::Error
                }
            }
            Ty::MmioArrayRef { block, reg } if self.interner.resolve(field) == "len" => {
                let arr = self.mmio_blocks[block].regs[reg].array.unwrap();
                self.expr_res[id.0 as usize] = ExprResolution::ConstInt(arr.len as u128);
                Ty::Usize
            }
            Ty::MmioRegRef { block, reg } | Ty::MmioElemRef { block, reg } => {
                let b = &self.mmio_blocks[block];
                let r = &b.regs[reg];
                if r.access == MmioAccess::Wo {
                    self.diags.error(
                        "E0102",
                        span,
                        format!(
                            "cannot read bitfield '{}' from write-only MMIO register '{}.{}'",
                            self.interner.resolve(field),
                            self.interner.resolve(b.name),
                            self.interner.resolve(r.name)
                        ),
                    );
                    Ty::Error
                } else if let Some(&bf) = r.bitfields.get(&field) {
                    let width = r.width;
                    let loc = self.build_mmio_location(base, block, reg);
                    self.expr_res[id.0 as usize] = ExprResolution::MmioBitfieldRead {
                        loc,
                        width,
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
                        Ty::from_reg_width(width)
                    }
                } else {
                    self.diags.error(
                        "E0111",
                        field_span,
                        format!(
                            "MMIO register '{}.{}' has no bitfield '{}'",
                            self.interner.resolve(b.name),
                            self.interner.resolve(r.name),
                            self.interner.resolve(field)
                        ),
                    );
                    Ty::Error
                }
            }
            Ty::Slice { .. } if self.interner.resolve(field) == "len" => Ty::Usize,
            Ty::Array { len, .. } if self.interner.resolve(field) == "len" => {
                self.expr_res[id.0 as usize] = ExprResolution::ConstInt(len as u128);
                Ty::Usize
            }
            Ty::Struct(struct_idx) => {
                let st = &self.structs[struct_idx];
                if let Some(bw) = st.bitfield_width {
                    if self.interner.resolve(field) == "raw" {
                        self.check_struct_raw_vis(struct_idx, field_span);
                        self.expr_res[id.0 as usize] = ExprResolution::StructField {
                            struct_idx,
                            field_idx: 0,
                        };
                        self.expr_volatile[id.0 as usize] = self.expr_volatile[base.0 as usize];
                        Ty::from_reg_width(bw)
                    } else if let Some(&bf) = st.bitfields.get(&field) {
                        self.check_struct_bitfield_vis(struct_idx, field, field_span);
                        self.expr_res[id.0 as usize] = ExprResolution::StructBitfieldRead {
                            struct_idx,
                            width: bw,
                            lo: bf.lo,
                            hi: bf.hi,
                            is_single_bit: bf.is_single_bit,
                            deref: false,
                        };
                        self.expr_volatile[id.0 as usize] = self.expr_volatile[base.0 as usize];
                        if bf.is_single_bit {
                            Ty::Bool
                        } else {
                            Ty::from_reg_width(bw)
                        }
                    } else {
                        self.diags.error(
                            "E0063",
                            field_span,
                            format!(
                                "bitfield struct '{}' has no field '{}'",
                                self.interner.resolve(st.name),
                                self.interner.resolve(field)
                            ),
                        );
                        Ty::Error
                    }
                } else if let Some(&field_idx) = st.field_index.get(&field) {
                    let fty = st.fields[field_idx].1.clone();
                    self.check_struct_field_vis(struct_idx, field_idx, field_span);
                    self.expr_res[id.0 as usize] = ExprResolution::StructField {
                        struct_idx,
                        field_idx,
                    };
                    self.expr_volatile[id.0 as usize] = self.expr_volatile[base.0 as usize];
                    fty
                } else {
                    self.diags.error(
                        "E0063",
                        field_span,
                        format!(
                            "struct '{}' has no field '{}'",
                            self.interner.resolve(st.name),
                            self.interner.resolve(field)
                        ),
                    );
                    Ty::Error
                }
            }
            Ty::Ptr { volatile, elem, .. } => match *elem {
                Ty::Struct(struct_idx) => {
                    let st = &self.structs[struct_idx];
                    let is_vol = volatile || self.expr_volatile[base.0 as usize];
                    if let Some(bw) = st.bitfield_width {
                        if self.interner.resolve(field) == "raw" {
                            self.check_struct_raw_vis(struct_idx, field_span);
                            self.expr_res[id.0 as usize] = ExprResolution::DerefStructField {
                                struct_idx,
                                field_idx: 0,
                            };
                            self.expr_volatile[id.0 as usize] = is_vol;
                            if is_vol && let Some(cur) = self.current_fn {
                                self.fn_reads_volatile.insert(cur, true);
                            }
                            Ty::from_reg_width(bw)
                        } else if let Some(&bf) = st.bitfields.get(&field) {
                            self.check_struct_bitfield_vis(struct_idx, field, field_span);
                            self.expr_res[id.0 as usize] = ExprResolution::StructBitfieldRead {
                                struct_idx,
                                width: bw,
                                lo: bf.lo,
                                hi: bf.hi,
                                is_single_bit: bf.is_single_bit,
                                deref: true,
                            };
                            self.expr_volatile[id.0 as usize] = is_vol;
                            if is_vol && let Some(cur) = self.current_fn {
                                self.fn_reads_volatile.insert(cur, true);
                            }
                            if bf.is_single_bit {
                                Ty::Bool
                            } else {
                                Ty::from_reg_width(bw)
                            }
                        } else {
                            self.diags.error(
                                "E0063",
                                field_span,
                                format!(
                                    "bitfield struct '{}' has no field '{}'",
                                    self.interner.resolve(st.name),
                                    self.interner.resolve(field)
                                ),
                            );
                            Ty::Error
                        }
                    } else if let Some(&field_idx) = st.field_index.get(&field) {
                        let fty = st.fields[field_idx].1.clone();
                        self.check_struct_field_vis(struct_idx, field_idx, field_span);
                        self.expr_res[id.0 as usize] = ExprResolution::DerefStructField {
                            struct_idx,
                            field_idx,
                        };
                        self.expr_volatile[id.0 as usize] = is_vol;
                        if is_vol && let Some(cur) = self.current_fn {
                            self.fn_reads_volatile.insert(cur, true);
                        }
                        fty
                    } else {
                        self.diags.error(
                            "E0063",
                            field_span,
                            format!(
                                "struct '{}' has no field '{}'",
                                self.interner.resolve(st.name),
                                self.interner.resolve(field)
                            ),
                        );
                        Ty::Error
                    }
                }
                Ty::Array { len, .. } if self.interner.resolve(field) == "len" => {
                    self.expr_res[id.0 as usize] = ExprResolution::ConstInt(len as u128);
                    Ty::Usize
                }
                other => {
                    self.diags.error(
                        "E0063",
                        field_span,
                        format!(
                            "type '*{}' has no field '{}'",
                            other.display(),
                            self.interner.resolve(field)
                        ),
                    );
                    Ty::Error
                }
            },
            Ty::Error => Ty::Error,
            other => {
                self.diags.error(
                    "E0063",
                    field_span,
                    format!(
                        "type '{}' has no field '{}'",
                        other.display(),
                        self.interner.resolve(field)
                    ),
                );
                Ty::Error
            }
        }
    }

    /// Resolves a method receiver expression in a single pass.
    /// Returns `Some(place)` if addressable (recording `expr_types`, `expr_res`, and `expr_volatile`),
    /// or `None` after type-checking the expression as an rvalue exactly once.
    fn resolve_place_or_check_expr(&mut self, expr_id: ExprId) -> Option<ResolvedPlace> {
        if self.is_mmio_expr(expr_id) {
            let _ = self.check_expr(expr_id, None);
            return None;
        }
        let node = self.ast.expr(expr_id);
        let span = node.span;
        match &node.kind {
            ExprKind::Ident(sym) => {
                if self.lookup_var(*sym).is_some() || self.lookup_static(None, *sym).is_some() {
                    return self.resolve_place(expr_id, false);
                }
                let _ = self.check_expr(expr_id, None);
                None
            }
            ExprKind::Unary {
                op: UnaryOp::Deref,
                expr,
            } => {
                let ptr_ty = self.check_expr(*expr, None);
                match ptr_ty {
                    Ty::Ptr {
                        mutable,
                        volatile,
                        elem,
                    } => {
                        let is_vol = volatile || self.expr_volatile[expr.0 as usize];
                        self.expr_types[expr_id.0 as usize] = (*elem).clone();
                        self.expr_volatile[expr_id.0 as usize] = is_vol;
                        if is_vol && let Some(cur) = self.current_fn {
                            self.fn_reads_volatile.insert(cur, true);
                        }
                        Some(ResolvedPlace {
                            base: PlaceBase::Deref(*expr, (*elem).clone()),
                            projs: Vec::new(),
                            ty: (*elem).clone(),
                            mutable,
                            volatile: is_vol,
                            is_local_root: false,
                        })
                    }
                    Ty::Error => {
                        self.expr_types[expr_id.0 as usize] = Ty::Error;
                        None
                    }
                    other => {
                        self.diags.error(
                            "E0064",
                            span,
                            format!("cannot dereference non-pointer type '{}'", other.display()),
                        );
                        self.expr_types[expr_id.0 as usize] = Ty::Error;
                        None
                    }
                }
            }
            ExprKind::Field {
                base,
                field,
                field_span,
            } => {
                if let ExprKind::Ident(ns_sym) = self.ast.expr(*base).kind
                    && let Some(target_mod) = self.resolve_ns_alias(ns_sym)
                {
                    if self.lookup_static(Some(target_mod), *field).is_some() {
                        return self.resolve_place(expr_id, false);
                    }
                    let _ = self.check_expr(expr_id, None);
                    return None;
                }
                let base_place = self.resolve_place_or_check_expr(*base);
                if let Some(mut place) = base_place {
                    match place.ty.clone() {
                        Ty::Struct(struct_idx) => {
                            let st = &self.structs[struct_idx];
                            let field_hit = if st.bitfield_width.is_some() {
                                (self.interner.resolve(*field) == "raw").then_some((0usize, true))
                            } else {
                                st.field_index.get(field).copied().map(|fi| (fi, false))
                            };
                            if let Some((field_idx, is_raw)) = field_hit {
                                let field_ty = st.fields[field_idx].1.clone();
                                if is_raw {
                                    self.check_struct_raw_vis(struct_idx, *field_span);
                                } else {
                                    self.check_struct_field_vis(struct_idx, field_idx, *field_span);
                                }
                                place.projs.push(PlaceProj::Field {
                                    struct_idx,
                                    field_idx,
                                    field_ty: field_ty.clone(),
                                });
                                place.ty = field_ty.clone();
                                self.expr_types[expr_id.0 as usize] = field_ty;
                                self.expr_res[expr_id.0 as usize] = ExprResolution::StructField {
                                    struct_idx,
                                    field_idx,
                                };
                                self.expr_volatile[expr_id.0 as usize] = place.volatile;
                                return Some(place);
                            }
                        }
                        Ty::Ptr {
                            mutable,
                            volatile,
                            elem,
                        } => {
                            if let Ty::Struct(struct_idx) = *elem {
                                let st = &self.structs[struct_idx];
                                let field_hit = if st.bitfield_width.is_some() {
                                    (self.interner.resolve(*field) == "raw")
                                        .then_some((0usize, true))
                                } else {
                                    st.field_index.get(field).copied().map(|fi| (fi, false))
                                };
                                if let Some((field_idx, is_raw)) = field_hit {
                                    let field_ty = st.fields[field_idx].1.clone();
                                    if is_raw {
                                        self.check_struct_raw_vis(struct_idx, *field_span);
                                    } else {
                                        self.check_struct_field_vis(
                                            struct_idx,
                                            field_idx,
                                            *field_span,
                                        );
                                    }
                                    if let PlaceBase::Static(sid) = place.base {
                                        self.record_static_read(sid, span);
                                    }
                                    let is_vol = volatile
                                        || place.volatile
                                        || self.expr_volatile[base.0 as usize];
                                    self.expr_types[expr_id.0 as usize] = field_ty.clone();
                                    self.expr_res[expr_id.0 as usize] =
                                        ExprResolution::DerefStructField {
                                            struct_idx,
                                            field_idx,
                                        };
                                    self.expr_volatile[expr_id.0 as usize] = is_vol;
                                    if is_vol && let Some(cur) = self.current_fn {
                                        self.fn_reads_volatile.insert(cur, true);
                                    }
                                    return Some(ResolvedPlace {
                                        base: PlaceBase::Deref(*base, Ty::Struct(struct_idx)),
                                        projs: vec![PlaceProj::Field {
                                            struct_idx,
                                            field_idx,
                                            field_ty: field_ty.clone(),
                                        }],
                                        ty: field_ty,
                                        mutable,
                                        volatile: is_vol,
                                        is_local_root: false,
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                    if let PlaceBase::Static(sid) = place.base {
                        self.record_static_read(sid, span);
                    }
                    let ty = self.check_field_with_base_ty(
                        expr_id,
                        *base,
                        place.ty,
                        *field,
                        *field_span,
                        None,
                        span,
                    );
                    self.expr_types[expr_id.0 as usize] = ty;
                    return None;
                }

                let base_ty = self.expr_types[base.0 as usize].clone();
                if let Ty::Ptr {
                    mutable,
                    volatile,
                    ref elem,
                } = base_ty
                    && let Ty::Struct(struct_idx) = **elem
                {
                    let st = &self.structs[struct_idx];
                    let field_hit = if st.bitfield_width.is_some() {
                        (self.interner.resolve(*field) == "raw").then_some((0usize, true))
                    } else {
                        st.field_index.get(field).copied().map(|fi| (fi, false))
                    };
                    if let Some((field_idx, is_raw)) = field_hit {
                        let field_ty = st.fields[field_idx].1.clone();
                        if is_raw {
                            self.check_struct_raw_vis(struct_idx, *field_span);
                        } else {
                            self.check_struct_field_vis(struct_idx, field_idx, *field_span);
                        }
                        let is_vol = volatile || self.expr_volatile[base.0 as usize];
                        self.expr_types[expr_id.0 as usize] = field_ty.clone();
                        self.expr_res[expr_id.0 as usize] = ExprResolution::DerefStructField {
                            struct_idx,
                            field_idx,
                        };
                        self.expr_volatile[expr_id.0 as usize] = is_vol;
                        if is_vol && let Some(cur) = self.current_fn {
                            self.fn_reads_volatile.insert(cur, true);
                        }
                        return Some(ResolvedPlace {
                            base: PlaceBase::Deref(*base, Ty::Struct(struct_idx)),
                            projs: vec![PlaceProj::Field {
                                struct_idx,
                                field_idx,
                                field_ty: field_ty.clone(),
                            }],
                            ty: field_ty,
                            mutable,
                            volatile: is_vol,
                            is_local_root: false,
                        });
                    }
                }

                let ty = self.check_field_with_base_ty(
                    expr_id,
                    *base,
                    base_ty,
                    *field,
                    *field_span,
                    None,
                    span,
                );
                self.expr_types[expr_id.0 as usize] = ty;
                None
            }
            ExprKind::Index { base, index } => {
                let idx_ty = self.check_expr(*index, Some(&Ty::Usize));
                self.expect_assignable(&Ty::Usize, &idx_ty, self.ast.expr(*index).span);
                let base_place = self.resolve_place_or_check_expr(*base);
                let idx_vol = self.expr_volatile[index.0 as usize];
                if let Some(mut place) = base_place {
                    match place.ty.clone() {
                        Ty::Array { elem, len } => {
                            if let Some(cidx) = self.try_eval_const_int(*index, &Ty::Usize)
                                && cidx >= len as u128
                            {
                                self.diags.error(
                                    "E0502",
                                    self.ast.expr(*index).span,
                                    format!("array index {cidx} out of bounds for length {len}"),
                                );
                            }
                            place.projs.push(PlaceProj::Index {
                                index: *index,
                                elem_ty: (*elem).clone(),
                                len,
                            });
                            place.ty = (*elem).clone();
                            self.expr_types[expr_id.0 as usize] = (*elem).clone();
                            self.expr_volatile[expr_id.0 as usize] = place.volatile || idx_vol;
                            return Some(place);
                        }
                        Ty::Slice {
                            mutable,
                            volatile,
                            elem,
                        } => {
                            let is_vol = place.volatile || volatile;
                            place.projs.push(PlaceProj::SliceIndex {
                                index: *index,
                                elem_ty: (*elem).clone(),
                            });
                            place.ty = (*elem).clone();
                            place.mutable = mutable;
                            place.volatile = is_vol;
                            place.is_local_root = false;
                            self.expr_types[expr_id.0 as usize] = (*elem).clone();
                            self.expr_volatile[expr_id.0 as usize] = is_vol || idx_vol;
                            if is_vol && let Some(cur) = self.current_fn {
                                self.fn_reads_volatile.insert(cur, true);
                            }
                            return Some(place);
                        }
                        Ty::Ptr {
                            mutable,
                            volatile,
                            elem,
                        } => {
                            let is_vol = place.volatile || volatile;
                            place.projs.push(PlaceProj::PtrIndex {
                                index: *index,
                                elem_ty: (*elem).clone(),
                            });
                            place.ty = (*elem).clone();
                            place.mutable = mutable;
                            place.volatile = is_vol;
                            place.is_local_root = false;
                            self.expr_types[expr_id.0 as usize] = (*elem).clone();
                            self.expr_volatile[expr_id.0 as usize] = is_vol || idx_vol;
                            if is_vol && let Some(cur) = self.current_fn {
                                self.fn_reads_volatile.insert(cur, true);
                            }
                            return Some(place);
                        }
                        Ty::Error => {
                            self.expr_types[expr_id.0 as usize] = Ty::Error;
                            return None;
                        }
                        other => {
                            self.diags.error(
                                "E0064",
                                span,
                                format!("cannot index into type '{}'", other.display()),
                            );
                            self.expr_types[expr_id.0 as usize] = Ty::Error;
                            return None;
                        }
                    }
                }
                let base_ty = self.expr_types[base.0 as usize].clone();
                let base_vol = self.expr_volatile[base.0 as usize];
                match base_ty {
                    Ty::Ptr {
                        mutable,
                        volatile,
                        elem,
                    } => {
                        let is_vol = volatile || base_vol;
                        self.expr_types[expr_id.0 as usize] = (*elem).clone();
                        self.expr_volatile[expr_id.0 as usize] = is_vol || idx_vol;
                        if is_vol && let Some(cur) = self.current_fn {
                            self.fn_reads_volatile.insert(cur, true);
                        }
                        Some(ResolvedPlace {
                            base: PlaceBase::PtrElem {
                                ptr: *base,
                                index: *index,
                                elem_ty: (*elem).clone(),
                            },
                            projs: Vec::new(),
                            ty: (*elem).clone(),
                            mutable,
                            volatile: is_vol,
                            is_local_root: false,
                        })
                    }
                    Ty::Slice {
                        mutable,
                        volatile,
                        elem,
                    } => {
                        let is_vol = volatile || base_vol;
                        self.expr_types[expr_id.0 as usize] = (*elem).clone();
                        self.expr_volatile[expr_id.0 as usize] = is_vol || idx_vol;
                        if is_vol && let Some(cur) = self.current_fn {
                            self.fn_reads_volatile.insert(cur, true);
                        }
                        Some(ResolvedPlace {
                            base: PlaceBase::SliceElem {
                                slice: *base,
                                index: *index,
                                elem_ty: (*elem).clone(),
                            },
                            projs: Vec::new(),
                            ty: (*elem).clone(),
                            mutable,
                            volatile: is_vol,
                            is_local_root: false,
                        })
                    }
                    Ty::Array { elem, len } => {
                        if let Some(cidx) = self.try_eval_const_int(*index, &Ty::Usize)
                            && cidx >= len as u128
                        {
                            self.diags.error(
                                "E0502",
                                self.ast.expr(*index).span,
                                format!("array index {cidx} out of bounds for length {len}"),
                            );
                        }
                        self.expr_types[expr_id.0 as usize] = (*elem).clone();
                        self.expr_volatile[expr_id.0 as usize] = base_vol || idx_vol;
                        None
                    }
                    Ty::Error => {
                        self.expr_types[expr_id.0 as usize] = Ty::Error;
                        None
                    }
                    other => {
                        self.diags.error(
                            "E0064",
                            span,
                            format!("cannot index into type '{}'", other.display()),
                        );
                        self.expr_types[expr_id.0 as usize] = Ty::Error;
                        None
                    }
                }
            }
            _ => {
                let _ = self.check_expr(expr_id, None);
                None
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_struct_method(
        &mut self,
        id: ExprId,
        place_opt: Option<ResolvedPlace>,
        receiver_expr: Option<ExprId>,
        method: SymbolId,
        method_span: Span,
        generic_args: &[GenericArg],
        args: &[ExprId],
        expected: Option<&Ty>,
        span: Span,
    ) -> Ty {
        let rty = if let Some(ref p) = place_opt {
            p.ty.clone()
        } else if let Some(re) = receiver_expr {
            self.expr_types[re.0 as usize].clone()
        } else {
            Ty::Error
        };
        // Built-in `MaybeUninit<T>` methods: `.write(val)`, `.assume_init()`, `.as_ptr()`, `.as_mut_ptr()`
        let mu_info = match &rty {
            Ty::MaybeUninit(inner) => Some((inner.as_ref().clone(), false, false, false)),
            Ty::Ptr {
                mutable,
                volatile,
                elem,
            } => match elem.as_ref() {
                Ty::MaybeUninit(inner) => Some((inner.as_ref().clone(), true, *mutable, *volatile)),
                _ => None,
            },
            _ => None,
        };
        if let Some((inner_ty, is_ptr, ptr_mut, ptr_vol)) = mu_info {
            let mname = self.interner.resolve(method);
            let mu_method = match mname {
                "write" => MaybeUninitMethod::Write,
                "assume_init" => MaybeUninitMethod::AssumeInit,
                "as_ptr" => MaybeUninitMethod::AsPtr,
                "as_mut_ptr" => MaybeUninitMethod::AsMutPtr,
                _ => {
                    for a in args {
                        self.check_expr(*a, None);
                    }
                    self.diags.error(
                        "E0065",
                        method_span,
                        format!(
                            "'MaybeUninit<{}>' has no method '{mname}'",
                            inner_ty.display()
                        ),
                    );
                    return Ty::Error;
                }
            };
            if !generic_args.is_empty() {
                self.diags.error(
                    "E0039",
                    method_span,
                    format!("method 'MaybeUninit::{mname}' takes no generic arguments"),
                );
            }
            let needs_mut = matches!(
                mu_method,
                MaybeUninitMethod::Write | MaybeUninitMethod::AsMutPtr
            );
            if needs_mut {
                if is_ptr {
                    if !ptr_mut {
                        self.diags.error(
                            "E0061",
                            span,
                            format!("cannot call '{mname}' through immutable pointer '*const MaybeUninit<...>'"),
                        );
                    }
                } else {
                    match &place_opt {
                        Some(p) if p.mutable => {
                            if let PlaceBase::Static(sid) = p.base {
                                self.record_static_read(sid, span);
                                self.record_static_write(sid, span);
                            }
                        }
                        _ => {
                            self.diags.error(
                                "E0061",
                                span,
                                format!("cannot call '{mname}' on immutable 'MaybeUninit' value"),
                            );
                        }
                    }
                }
            } else if !is_ptr
                && let Some(ref p) = place_opt
                && let PlaceBase::Static(sid) = p.base
            {
                self.record_static_read(sid, span);
            }
            let expected_arity = if mu_method == MaybeUninitMethod::Write {
                1
            } else {
                0
            };
            if args.len() != expected_arity {
                self.diags.error(
                    "E0066",
                    span,
                    format!(
                        "'MaybeUninit::{mname}' expects {expected_arity} argument(s), found {}",
                        args.len()
                    ),
                );
                for a in args {
                    self.check_expr(*a, None);
                }
                return Ty::Error;
            }
            let mut any_vol = ptr_vol || place_opt.as_ref().is_some_and(|p| p.volatile);
            if mu_method == MaybeUninitMethod::Write {
                let aty = self.check_expr(args[0], Some(&inner_ty));
                self.expect_assignable(&inner_ty, &aty, self.ast.expr(args[0]).span);
                any_vol |= self.expr_volatile[args[0].0 as usize];
            }
            if matches!(
                mu_method,
                MaybeUninitMethod::AsPtr | MaybeUninitMethod::AsMutPtr
            ) && !is_ptr
                && place_opt.is_none()
            {
                self.diags.error(
                    "E0061",
                    span,
                    format!("cannot call '{mname}' on a temporary rvalue; bind to a 'let' variable first"),
                );
            }
            let ret_ty = match mu_method {
                MaybeUninitMethod::Write => Ty::Unit,
                MaybeUninitMethod::AssumeInit => inner_ty.clone(),
                MaybeUninitMethod::AsPtr => Ty::Ptr {
                    mutable: false,
                    volatile: ptr_vol || place_opt.as_ref().is_some_and(|p| p.volatile),
                    elem: Box::new(inner_ty.clone()),
                },
                MaybeUninitMethod::AsMutPtr => Ty::Ptr {
                    mutable: true,
                    volatile: ptr_vol || place_opt.as_ref().is_some_and(|p| p.volatile),
                    elem: Box::new(inner_ty.clone()),
                },
            };
            self.expr_volatile[id.0 as usize] = any_vol;
            self.expr_res[id.0 as usize] = ExprResolution::MaybeUninitMethod {
                method: mu_method,
                inner_ty,
                receiver_place: place_opt,
                is_ptr,
            };
            self.expr_types[id.0 as usize] = ret_ty.clone();
            return ret_ty;
        }
        let (target, is_ptr, ptr_mut, ptr_vol) = match &rty {
            Ty::Struct(si) => (ImplTarget::Struct(*si), false, false, false),
            Ty::Enum(ei) => (ImplTarget::Enum(*ei), false, false, false),
            Ty::Ptr {
                mutable,
                volatile,
                elem,
            } => match elem.as_ref() {
                Ty::Struct(si) => (ImplTarget::Struct(*si), true, *mutable, *volatile),
                Ty::Enum(ei) => (ImplTarget::Enum(*ei), true, *mutable, *volatile),
                _ => {
                    for a in args {
                        self.check_expr(*a, None);
                    }
                    if rty != Ty::Error {
                        self.diags.error(
                            "E0065",
                            method_span,
                            format!(
                                "type '{}' has no method '{}'",
                                rty.display(),
                                self.interner.resolve(method)
                            ),
                        );
                    }
                    return Ty::Error;
                }
            },
            Ty::Error => {
                for a in args {
                    self.check_expr(*a, None);
                }
                return Ty::Error;
            }
            _ => {
                for a in args {
                    self.check_expr(*a, None);
                }
                self.diags.error(
                    "E0065",
                    method_span,
                    format!(
                        "type '{}' has no method '{}'",
                        rty.display(),
                        self.interner.resolve(method)
                    ),
                );
                return Ty::Error;
            }
        };

        // Pre-evaluate argument types only if we need them to infer method-level generic args.
        let mut prechecked_args: Option<Vec<Ty>> = None;
        let fn_id_opt = if let Some(fid) = self.resolve_or_instantiate_impl_method(
            target,
            method,
            generic_args,
            &[],
            expected,
            method_span,
        ) {
            Some(fid)
        } else if generic_args.is_empty() && !args.is_empty() {
            // Check if this is a generic method whose params can be inferred from args
            let atys: Vec<Ty> = args.iter().map(|&a| self.check_expr(a, None)).collect();
            let fid = self.resolve_or_instantiate_impl_method(
                target,
                method,
                generic_args,
                &atys,
                expected,
                method_span,
            );
            prechecked_args = Some(atys);
            fid
        } else {
            None
        };

        let Some(fn_id) = fn_id_opt else {
            // Fallback: struct field holding a function pointer (e.g. `vtable.read(buf)` / `dev.ops.write(x)`)
            if generic_args.is_empty()
                && let ImplTarget::Struct(si) = target
                && let Some(&field_idx) = self.structs[si].field_index.get(&method)
            {
                let fty = self.structs[si].fields[field_idx].1.clone();
                if matches!(fty, Ty::FnPtr { .. }) {
                    self.check_struct_field_vis(si, field_idx, method_span);
                    return self.check_indirect_call(
                        id,
                        IndirectCallTarget::StructField {
                            receiver_place: place_opt,
                            receiver_expr,
                            struct_idx: si,
                            field_idx,
                            is_ptr,
                        },
                        fty,
                        args,
                        span,
                    );
                }
            }
            if prechecked_args.is_none() {
                for a in args {
                    self.check_expr(*a, None);
                }
            }
            let tname = match target {
                ImplTarget::Struct(si) => self.interner.resolve(self.structs[si].name),
                ImplTarget::Enum(ei) => self.interner.resolve(self.enums[ei].name),
            };
            self.diags.error(
                "E0065",
                method_span,
                format!(
                    "type '{tname}' has no method '{}'",
                    self.interner.resolve(method)
                ),
            );
            return Ty::Error;
        };
        self.check_method_vis_target(target, fn_id, method_span);

        let recv_kind = self
            .method_receivers
            .get(&fn_id)
            .copied()
            .unwrap_or(MethodReceiver::None);
        if recv_kind == MethodReceiver::None {
            let tname = match target {
                ImplTarget::Struct(si) => self.interner.resolve(self.structs[si].name),
                ImplTarget::Enum(ei) => self.interner.resolve(self.enums[ei].name),
            };
            self.diags.error(
                "E0065",
                method_span,
                format!(
                    "'{}' is an associated function, call it with '{tname}::{}()'",
                    self.interner.resolve(method),
                    self.interner.resolve(method)
                ),
            );
            if prechecked_args.is_none() {
                for a in args {
                    self.check_expr(*a, None);
                }
            }
            return Ty::Error;
        }

        let mut take_addr = false;
        match recv_kind {
            MethodReceiver::RefMut => {
                if is_ptr {
                    if let Some(ref p) = place_opt
                        && let PlaceBase::Static(sid) = p.base
                    {
                        self.record_static_read(sid, span);
                    }
                    if !ptr_mut {
                        self.diags.error(
                            "E0061",
                            span,
                            "cannot call '&mut self' method through immutable pointer '*const ...'",
                        );
                    }
                    if ptr_vol {
                        self.diags.error(
                            "E0073",
                            span,
                            "cannot call non-volatile '&mut self' method on '*volatile' pointer",
                        );
                    }
                } else {
                    match &place_opt {
                        Some(p) if p.mutable && !p.volatile => {
                            if let PlaceBase::Static(sid) = p.base {
                                self.record_static_read(sid, span);
                                self.record_static_write(sid, span);
                            }
                            take_addr = true;
                        }
                        Some(p) if p.volatile => {
                            self.diags.error(
                                "E0073",
                                span,
                                "cannot call non-volatile '&mut self' method on volatile place",
                            );
                        }
                        _ => {
                            self.diags.error(
                                "E0061",
                                span,
                                "cannot call '&mut self' method on immutable value",
                            );
                        }
                    }
                }
            }
            MethodReceiver::RefConst => {
                if is_ptr {
                    if let Some(ref p) = place_opt
                        && let PlaceBase::Static(sid) = p.base
                    {
                        self.record_static_read(sid, span);
                    }
                    if ptr_vol {
                        self.diags.error(
                            "E0073",
                            span,
                            "cannot call non-volatile '&self' method on '*volatile' pointer",
                        );
                    }
                } else if let Some(ref p) = place_opt {
                    if p.volatile {
                        self.diags.error(
                            "E0073",
                            span,
                            "cannot call non-volatile '&self' method on volatile place",
                        );
                    } else {
                        if let PlaceBase::Static(sid) = p.base {
                            self.record_static_read(sid, span);
                        }
                        take_addr = true;
                    }
                } else {
                    // Auto-materialize temporary rvalue into an immutable temporary stack slot
                    // for `&self` method calls (just like Rust's temporary rvalue lifetime).
                    take_addr = true;
                }
            }
            MethodReceiver::Value => {
                if is_ptr {
                    self.diags.error(
                        "E0073",
                        span,
                        "cannot call by-value 'self' method on a pointer; dereference with '(*p)'",
                    );
                } else if let Some(ref p) = place_opt
                    && let PlaceBase::Static(sid) = p.base
                {
                    self.record_static_read(sid, span);
                }
            }
            MethodReceiver::None => unreachable!(),
        }

        let recv_vol = (recv_kind == MethodReceiver::Value
            || is_ptr
            || (recv_kind == MethodReceiver::RefConst && place_opt.is_none()))
            && (place_opt.as_ref().is_some_and(|p| p.volatile)
                || receiver_expr.is_some_and(|re| self.expr_volatile[re.0 as usize]));
        if recv_vol && let Some(cur) = self.current_fn {
            self.fn_reads_volatile.insert(cur, true);
        }

        let sig = self.fn_sigs[fn_id].clone();
        self.call_targets.insert(id, fn_id);
        if let Some(cur) = self.current_fn {
            self.call_graph
                .entry(cur)
                .or_default()
                .push((fn_id, method_span));
            self.call_edges_crit.entry(cur).or_default().push((
                fn_id,
                self.critical_depth > 0,
                method_span,
            ));
            self.custom_direct_calls.push(CustomDirectCall {
                caller: cur,
                callee: fn_id,
                scope_provides: self.current_scope_provides(),
                scope_forbids: self.current_scope_forbids(),
                span: method_span,
            });
        }
        let expected_explicit = sig.params.len().saturating_sub(1);
        if args.len() != expected_explicit {
            self.diags.error(
                "E0066",
                span,
                format!(
                    "method '{}' expects {} argument(s), found {}",
                    self.interner.resolve(sig.name),
                    expected_explicit,
                    args.len()
                ),
            );
        }
        let mut any_vol = recv_vol;
        for (idx, &arg_id) in args.iter().enumerate() {
            let expected_ty = sig.params.get(idx + 1).map(|(_, t)| t);
            let aty = self.check_expr(arg_id, expected_ty);
            any_vol |= self.expr_volatile[arg_id.0 as usize];
            if let Some(exp) = expected_ty {
                self.expect_assignable(exp, &aty, self.ast.expr(arg_id).span);
            }
        }
        self.expr_volatile[id.0 as usize] = any_vol;
        self.expr_res[id.0 as usize] = ExprResolution::ImplMethodCall {
            fn_id,
            receiver_place: if take_addr || receiver_expr.is_none() {
                place_opt
            } else {
                None
            },
            take_addr,
        };
        sig.ret_ty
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
            self.call_edges_crit.entry(cur).or_default().push((
                fn_id,
                self.critical_depth > 0,
                callee_span,
            ));
            self.custom_direct_calls.push(CustomDirectCall {
                caller: cur,
                callee: fn_id,
                scope_provides: self.current_scope_provides(),
                scope_forbids: self.current_scope_forbids(),
                span: callee_span,
            });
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
        self.expr_types[id.0 as usize] = sig.ret_ty.clone();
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

    #[allow(clippy::too_many_arguments)]
    fn check_if_expr(
        &mut self,
        id: ExprId,
        cond: ExprId,
        then_stmts: &[StmtId],
        then_tail: Option<ExprId>,
        else_branch: Option<&IfElseExpr>,
        expected: Option<&Ty>,
        span: Span,
    ) -> Ty {
        let cty = self.check_expr(cond, Some(&Ty::Bool));
        if cty != Ty::Bool && cty != Ty::Error {
            self.diags.error(
                "E0054",
                self.ast.expr(cond).span,
                format!("'if' condition must be 'bool', found '{}'", cty.display()),
            );
        }
        let ret_ty = self.current_ret_ty.clone();
        self.push_scope();
        let then_div = self.check_block(then_stmts, &ret_ty);
        let then_ty = if let Some(t) = then_tail {
            self.check_expr(t, expected)
        } else if then_div {
            Ty::Never
        } else {
            Ty::Unit
        };
        self.pop_scope();

        let (else_ty, else_tail_id) = match else_branch {
            Some(IfElseExpr::Block { stmts, tail }) => {
                self.push_scope();
                let ediv = self.check_block(stmts, &ret_ty);
                let hint = if then_ty != Ty::IntLit && then_ty != Ty::Never && then_ty != Ty::Error
                {
                    Some(&then_ty)
                } else {
                    expected
                };
                let ety = if let Some(t) = tail {
                    self.check_expr(*t, hint)
                } else if ediv {
                    Ty::Never
                } else {
                    Ty::Unit
                };
                self.pop_scope();
                (ety, *tail)
            }
            Some(IfElseExpr::If(nested_id)) => {
                let hint = if then_ty != Ty::IntLit && then_ty != Ty::Never && then_ty != Ty::Error
                {
                    Some(&then_ty)
                } else {
                    expected
                };
                (self.check_expr(*nested_id, hint), Some(*nested_id))
            }
            None => (Ty::Unit, None),
        };

        let mut vol = self.expr_volatile[cond.0 as usize];
        if let Some(t) = then_tail {
            vol |= self.expr_volatile[t.0 as usize];
        }
        if let Some(e) = else_tail_id {
            vol |= self.expr_volatile[e.0 as usize];
        }
        self.expr_volatile[id.0 as usize] = vol;

        if then_ty == Ty::Never {
            if else_ty == Ty::IntLit {
                let final_ty = expected
                    .filter(|t| t.is_int() && **t != Ty::IntLit)
                    .cloned()
                    .unwrap_or(Ty::U64);
                if let Some(e) = else_tail_id {
                    self.expr_types[e.0 as usize] = final_ty.clone();
                }
                return final_ty;
            }
            return else_ty;
        }
        if else_ty == Ty::Never {
            if then_ty == Ty::IntLit {
                let final_ty = expected
                    .filter(|t| t.is_int() && **t != Ty::IntLit)
                    .cloned()
                    .unwrap_or(Ty::U64);
                if let Some(t) = then_tail {
                    self.expr_types[t.0 as usize] = final_ty.clone();
                }
                return final_ty;
            }
            return then_ty;
        }
        if then_ty == Ty::IntLit && else_ty == Ty::IntLit {
            let final_ty = expected
                .filter(|t| t.is_int() && **t != Ty::IntLit)
                .cloned()
                .unwrap_or(Ty::U64);
            if let Some(t) = then_tail {
                self.expr_types[t.0 as usize] = final_ty.clone();
            }
            if let Some(e) = else_tail_id {
                self.expr_types[e.0 as usize] = final_ty.clone();
            }
            return final_ty;
        }
        if then_ty == Ty::IntLit && else_ty.is_int() {
            if let Some(t) = then_tail {
                self.expr_types[t.0 as usize] = else_ty.clone();
            }
            return else_ty;
        }
        if else_ty == Ty::IntLit && then_ty.is_int() {
            if let Some(e) = else_tail_id {
                self.expr_types[e.0 as usize] = then_ty.clone();
            }
            return then_ty;
        }
        if then_ty != else_ty && then_ty != Ty::Error && else_ty != Ty::Error {
            self.diags.error(
                "E0073",
                span,
                format!(
                    "'if' and 'else' branches have incompatible types: '{}' vs '{}'",
                    then_ty.display(),
                    else_ty.display()
                ),
            );
            return Ty::Error;
        }
        then_ty
    }

    fn check_match_stmt(
        &mut self,
        scrutinee: ExprId,
        arms: &[MatchArm],
        ret_ty: &Ty,
        span: Span,
    ) -> (ResolvedMatch, bool) {
        let resolved = self.check_match_patterns(scrutinee, arms, span);
        let mut all_diverge = !arms.is_empty();
        for (i, arm) in arms.iter().enumerate() {
            self.push_scope();
            if let Some((bsym, ref bty)) = resolved.arms[i].binding {
                self.define_var(bsym, bty.clone(), false);
            }
            let arm_div = match &arm.body {
                MatchBody::Expr(e) => self.check_expr(*e, None) == Ty::Never,
                MatchBody::Block { stmts, tail } => {
                    let s_div = self.check_block(stmts, ret_ty);
                    let t_div = tail
                        .map(|t| self.check_expr(t, None) == Ty::Never)
                        .unwrap_or(false);
                    s_div || t_div
                }
            };
            self.pop_scope();
            if !arm_div {
                all_diverge = false;
            }
        }
        (resolved, all_diverge)
    }

    fn check_match_expr(
        &mut self,
        scrutinee: ExprId,
        arms: &[MatchArm],
        expected: Option<&Ty>,
        span: Span,
    ) -> (ResolvedMatch, Ty) {
        let resolved = self.check_match_patterns(scrutinee, arms, span);
        let ret_ty = self.current_ret_ty.clone();
        let mut unified: Option<Ty> = expected.cloned();
        let mut arm_exprs: Vec<ExprId> = Vec::new();
        let mut any_non_diverging = false;

        for (i, arm) in arms.iter().enumerate() {
            self.push_scope();
            if let Some((bsym, ref bty)) = resolved.arms[i].binding {
                self.define_var(bsym, bty.clone(), false);
            }
            let arm_ty = match &arm.body {
                MatchBody::Expr(e) => {
                    arm_exprs.push(*e);
                    self.check_expr(*e, unified.as_ref())
                }
                MatchBody::Block { stmts, tail } => {
                    let s_div = self.check_block(stmts, &ret_ty);
                    match tail {
                        Some(t) => {
                            arm_exprs.push(*t);
                            self.check_expr(*t, unified.as_ref())
                        }
                        None => {
                            if s_div {
                                Ty::Never
                            } else {
                                Ty::Unit
                            }
                        }
                    }
                }
            };
            self.pop_scope();

            if arm_ty != Ty::Never {
                any_non_diverging = true;
                match &unified {
                    None => {
                        if arm_ty != Ty::IntLit && arm_ty != Ty::Error {
                            unified = Some(arm_ty.clone());
                        }
                    }
                    Some(exp) => {
                        self.expect_assignable(exp, &arm_ty, arm.span);
                    }
                }
            }
        }

        let final_ty = if !any_non_diverging {
            Ty::Never
        } else {
            let t = unified.unwrap_or(Ty::U64);
            // Resolve any untyped IntLit arm expressions to final_ty
            for e in arm_exprs {
                if self.expr_types[e.0 as usize] == Ty::IntLit && t.is_int() {
                    self.expr_types[e.0 as usize] = t.clone();
                }
            }
            t
        };

        (resolved, final_ty)
    }

    fn check_match_patterns(
        &mut self,
        scrutinee: ExprId,
        arms: &[MatchArm],
        span: Span,
    ) -> ResolvedMatch {
        let mut scrut_ty = self.check_expr(scrutinee, None);
        if scrut_ty == Ty::IntLit {
            scrut_ty = Ty::U64;
            self.expr_types[scrutinee.0 as usize] = Ty::U64;
        }
        let valid_scrut = matches!(scrut_ty, Ty::Enum(_) | Ty::Bool | Ty::Error)
            || (scrut_ty.is_int() && scrut_ty != Ty::IntLit);
        if !valid_scrut {
            self.diags.error(
                "E0090",
                self.ast.expr(scrutinee).span,
                format!(
                    "'match' scrutinee must be an enum, 'bool', or integer, found '{}'",
                    scrut_ty.display()
                ),
            );
            return ResolvedMatch {
                scrutinee_ty: scrut_ty,
                arms: arms
                    .iter()
                    .map(|_| ResolvedMatchArm {
                        patterns: Vec::new(),
                        binding: None,
                    })
                    .collect(),
            };
        }

        let mut resolved_arms = Vec::with_capacity(arms.len());
        let mut seen_wildcard = false;
        let mut covered_enum: HashSet<i128> = HashSet::new();
        let mut covered_bool = [false, false];
        let mut covered_intervals: Vec<(i128, i128)> = Vec::new();

        let int_bounds = ty_int_bounds(&scrut_ty, self.ptr_bits);

        for arm in arms {
            let mut r_pats = Vec::with_capacity(arm.patterns.len());
            let mut arm_binding: Option<(SymbolId, Ty)> = None;
            for pat in &arm.patterns {
                let pspan = match pat {
                    Pattern::Wildcard(s)
                    | Pattern::IntLit(_, s)
                    | Pattern::BoolLit(_, s)
                    | Pattern::Const { span: s, .. }
                    | Pattern::EnumVariant { span: s, .. }
                    | Pattern::Range { span: s, .. } => *s,
                };
                if seen_wildcard {
                    self.diags.error(
                        "E0092",
                        pspan,
                        "unreachable match pattern (already covered by earlier '_' wildcard)",
                    );
                }

                match pat {
                    Pattern::Wildcard(_) => {
                        let already_full = match &scrut_ty {
                            Ty::Bool => covered_bool[0] && covered_bool[1],
                            Ty::Enum(idx) => {
                                let total = self.enums[*idx].variants.len();
                                total > 0 && covered_enum.len() >= total
                            }
                            _ => int_bounds
                                .map(|(lo, hi)| intervals_cover(&covered_intervals, lo, hi))
                                .unwrap_or(false),
                        };
                        if already_full && !seen_wildcard {
                            self.diags.error(
                                "E0092",
                                pspan,
                                "unreachable '_' wildcard pattern (all possible values already covered)",
                            );
                        }
                        seen_wildcard = true;
                        r_pats.push(ResolvedPattern::Wildcard);
                    }
                    Pattern::BoolLit(b, _) => {
                        if scrut_ty != Ty::Bool && scrut_ty != Ty::Error {
                            self.diags.error(
                                "E0093",
                                pspan,
                                format!(
                                    "boolean pattern does not match scrutinee type '{}'",
                                    scrut_ty.display()
                                ),
                            );
                        } else {
                            let idx = usize::from(*b);
                            if covered_bool[idx] && !seen_wildcard {
                                self.diags.error(
                                    "E0092",
                                    pspan,
                                    format!("duplicate match pattern '{b}'"),
                                );
                            }
                            covered_bool[idx] = true;
                        }
                        r_pats.push(ResolvedPattern::Value(u128::from(*b)));
                    }
                    Pattern::EnumVariant {
                        ns,
                        base,
                        base_span,
                        member,
                        member_span,
                        binding,
                        ..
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
                                    continue;
                                }
                            },
                            None => None,
                        };
                        let found_idx = if let Some(idx) = self.lookup_enum(target_mod, *base) {
                            Some(idx)
                        } else if let Ty::Enum(exp_idx) = scrut_ty
                            && let Some(tmpl) =
                                self.lookup_generic_enum_checked(target_mod, *base, *base_span)
                            && self
                                .mono_enum_origin
                                .get(&exp_idx)
                                .is_some_and(|(t, _)| *t == tmpl)
                        {
                            Some(exp_idx)
                        } else {
                            self.lookup_enum_checked(target_mod, *base, *base_span)
                        };
                        let Some(found_idx) = found_idx else {
                            self.diags.error(
                                "E0074",
                                *base_span,
                                format!("unknown enum '{}'", self.interner.resolve(*base)),
                            );
                            continue;
                        };
                        if let Ty::Enum(exp_idx) = scrut_ty
                            && found_idx != exp_idx
                        {
                            self.diags.error(
                                "E0093",
                                pspan,
                                format!(
                                    "pattern enum '{}' does not match scrutinee type '{}'",
                                    self.interner.resolve(self.enums[found_idx].name),
                                    self.interner.resolve(self.enums[exp_idx].name)
                                ),
                            );
                            continue;
                        } else if !matches!(scrut_ty, Ty::Enum(_) | Ty::Error) {
                            self.diags.error(
                                "E0093",
                                pspan,
                                format!(
                                    "enum pattern does not match scrutinee type '{}'",
                                    scrut_ty.display()
                                ),
                            );
                            continue;
                        }
                        let en = &self.enums[found_idx];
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
                            continue;
                        };
                        let expected_payload = en.variant_payloads.get(member).cloned();
                        match (expected_payload, binding) {
                            (Some(pty), Some((bsym, bspan))) => {
                                if self.interner.resolve(*bsym) != "_" {
                                    if arm.patterns.len() > 1 {
                                        self.diags.error(
                                            "E0093",
                                            *bspan,
                                            "payload variable bindings are not supported in multi-pattern '|' arms (use '_' to ignore)",
                                        );
                                    } else {
                                        arm_binding = Some((*bsym, pty));
                                    }
                                }
                            }
                            (Some(_), None) => {
                                self.diags.error(
                                    "E0093",
                                    pspan,
                                    format!(
                                        "variant '{}::{}' carries a payload; bind it as '{}::{}(val)' or '{}::{}(_)'",
                                        self.interner.resolve(en.name),
                                        self.interner.resolve(*member),
                                        self.interner.resolve(en.name),
                                        self.interner.resolve(*member),
                                        self.interner.resolve(en.name),
                                        self.interner.resolve(*member),
                                    ),
                                );
                            }
                            (None, Some((_, bspan))) => {
                                self.diags.error(
                                    "E0093",
                                    *bspan,
                                    format!(
                                        "unit variant '{}::{}' has no payload to bind",
                                        self.interner.resolve(en.name),
                                        self.interner.resolve(*member)
                                    ),
                                );
                            }
                            (None, None) => {}
                        }
                        if !covered_enum.insert(val) && !seen_wildcard {
                            self.diags.error(
                                "E0092",
                                pspan,
                                format!(
                                    "duplicate match pattern '{}::{}'",
                                    self.interner.resolve(en.name),
                                    self.interner.resolve(*member)
                                ),
                            );
                        }
                        r_pats.push(ResolvedPattern::Value(i128_to_raw_bits(
                            val,
                            &en.backing_ty,
                            self.ptr_bits,
                        )));
                    }
                    Pattern::Const {
                        ns,
                        name,
                        name_span,
                        ..
                    } => {
                        let Some((min_v, max_v)) = int_bounds else {
                            if scrut_ty != Ty::Error {
                                let scrut_disp = match scrut_ty {
                                    Ty::Enum(idx) => {
                                        self.interner.resolve(self.enums[idx].name).to_owned()
                                    }
                                    _ => scrut_ty.display(),
                                };
                                self.diags.error(
                                    "E0093",
                                    pspan,
                                    format!(
                                        "integer constant pattern does not match scrutinee type '{scrut_disp}'"
                                    ),
                                );
                            }
                            continue;
                        };
                        let Some(val_i128) =
                            self.resolve_pattern_const(*ns, *name, *name_span, pspan)
                        else {
                            continue;
                        };
                        if val_i128 < min_v || val_i128 > max_v {
                            self.diags.error(
                                "E0041",
                                pspan,
                                format!(
                                    "pattern constant '{}' value {val_i128} does not fit in type '{}'",
                                    self.interner.resolve(*name),
                                    scrut_ty.display()
                                ),
                            );
                            continue;
                        }
                        if intervals_cover(&covered_intervals, val_i128, val_i128) && !seen_wildcard
                        {
                            self.diags.error(
                                "E0092",
                                pspan,
                                format!(
                                    "unreachable/duplicate match pattern '{}' (= {val_i128})",
                                    self.interner.resolve(*name)
                                ),
                            );
                        }
                        insert_interval(&mut covered_intervals, val_i128, val_i128);
                        r_pats.push(ResolvedPattern::Value(i128_to_raw_bits(
                            val_i128,
                            &scrut_ty,
                            self.ptr_bits,
                        )));
                    }
                    Pattern::IntLit(pi, _) => {
                        let Some((min_v, max_v)) = int_bounds else {
                            if scrut_ty != Ty::Error {
                                self.diags.error(
                                    "E0093",
                                    pspan,
                                    format!(
                                        "integer pattern does not match scrutinee type '{}'",
                                        scrut_ty.display()
                                    ),
                                );
                            }
                            continue;
                        };
                        let Some(val_i128) = pat_int_to_i128(*pi, min_v, max_v) else {
                            self.diags.error(
                                "E0041",
                                pspan,
                                format!(
                                    "pattern value does not fit in type '{}'",
                                    scrut_ty.display()
                                ),
                            );
                            continue;
                        };
                        if intervals_cover(&covered_intervals, val_i128, val_i128) && !seen_wildcard
                        {
                            self.diags.error(
                                "E0092",
                                pspan,
                                format!("unreachable/duplicate match pattern '{val_i128}'"),
                            );
                        }
                        insert_interval(&mut covered_intervals, val_i128, val_i128);
                        r_pats.push(ResolvedPattern::Value(i128_to_raw_bits(
                            val_i128,
                            &scrut_ty,
                            self.ptr_bits,
                        )));
                    }
                    Pattern::Range { lo, hi, .. } => {
                        let Some((min_v, max_v)) = int_bounds else {
                            if scrut_ty != Ty::Error {
                                self.diags.error(
                                    "E0093",
                                    pspan,
                                    format!(
                                        "range pattern requires integer scrutinee, found '{}'",
                                        scrut_ty.display()
                                    ),
                                );
                            }
                            continue;
                        };
                        let Some(lo_i) =
                            self.resolve_range_bound(lo, min_v, max_v, &scrut_ty, "start")
                        else {
                            continue;
                        };
                        let Some(hi_i) =
                            self.resolve_range_bound(hi, min_v, max_v, &scrut_ty, "end")
                        else {
                            continue;
                        };
                        if lo_i > hi_i {
                            self.diags.error(
                                "E0093",
                                pspan,
                                format!("empty match range '{lo_i}..={hi_i}' (start > end)"),
                            );
                            continue;
                        }
                        if intervals_cover(&covered_intervals, lo_i, hi_i) && !seen_wildcard {
                            self.diags.error(
                                "E0092",
                                pspan,
                                format!("unreachable match range '{lo_i}..={hi_i}'"),
                            );
                        }
                        insert_interval(&mut covered_intervals, lo_i, hi_i);
                        r_pats.push(ResolvedPattern::Range {
                            lo: lo_i,
                            hi: hi_i,
                            signed: scrut_ty.is_signed(),
                        });
                    }
                }
            }
            resolved_arms.push(ResolvedMatchArm {
                patterns: r_pats,
                binding: arm_binding,
            });
        }

        // Exhaustiveness check
        if !seen_wildcard && scrut_ty != Ty::Error {
            match &scrut_ty {
                Ty::Bool => {
                    let mut missing = Vec::new();
                    if !covered_bool[0] {
                        missing.push("false");
                    }
                    if !covered_bool[1] {
                        missing.push("true");
                    }
                    if !missing.is_empty() {
                        self.diags.error(
                            "E0091",
                            span,
                            format!(
                                "non-exhaustive match on 'bool': missing {}",
                                missing.join(", ")
                            ),
                        );
                    }
                }
                Ty::Enum(idx) => {
                    let en = &self.enums[*idx];
                    let ename = self.interner.resolve(en.name);
                    let mut missing: Vec<String> = en
                        .variants
                        .iter()
                        .filter(|(_, val)| !covered_enum.contains(val))
                        .map(|(v_sym, _)| format!("{ename}::{}", self.interner.resolve(*v_sym)))
                        .collect();
                    missing.sort();
                    if !missing.is_empty() {
                        self.diags.error(
                            "E0091",
                            span,
                            format!(
                                "non-exhaustive match on enum '{ename}': missing {}",
                                missing.join(", ")
                            ),
                        );
                    }
                }
                _ => {
                    if let Some((min_v, max_v)) = int_bounds
                        && !intervals_cover(&covered_intervals, min_v, max_v)
                    {
                        self.diags.push(
                            Diagnostic::error(
                                "E0091",
                                span,
                                format!(
                                    "non-exhaustive match on integer type '{}'",
                                    scrut_ty.display()
                                ),
                            )
                            .with_note("add a '_' wildcard arm to handle remaining values"),
                        );
                    }
                }
            }
        }

        ResolvedMatch {
            scrutinee_ty: scrut_ty,
            arms: resolved_arms,
        }
    }

    fn resolve_pattern_const(
        &mut self,
        ns: Option<(SymbolId, Span)>,
        name: SymbolId,
        name_span: Span,
        full_span: Span,
    ) -> Option<i128> {
        let target_mod = match ns {
            Some((ns_sym, ns_span)) => match self.resolve_ns_alias(ns_sym) {
                Some(m) => Some(m),
                None => {
                    self.diags.error(
                        "E0081",
                        ns_span,
                        format!(
                            "unknown import namespace '{}'",
                            self.interner.resolve(ns_sym)
                        ),
                    );
                    return None;
                }
            },
            None => None,
        };
        if target_mod.is_none()
            && let Some(&v) = self.active_const_params.get(&name)
        {
            return Some(v as i128);
        }
        if let Some((cty, cval)) = self.lookup_const_checked(target_mod, name, name_span) {
            if !cty.is_int() || cty == Ty::IntLit {
                self.diags.error(
                    "E0093",
                    full_span,
                    format!(
                        "match pattern constant '{}' has non-integer type '{}'",
                        self.interner.resolve(name),
                        cty.display()
                    ),
                );
                return None;
            }
            let val_i128 = if cty.is_signed() {
                let bits = cty.int_bits_for(self.ptr_bits).unwrap_or(64);
                raw_bits_to_i128(cval, bits)
            } else {
                cval as i128
            };
            return Some(val_i128);
        }

        let mods = self.candidate_mods(target_mod);
        if mods
            .iter()
            .any(|m| self.const_decls_by_mod.contains_key(&(*m, name)))
        {
            // Const exists but failed evaluation earlier; avoid cascading errors.
            return None;
        }
        let ident = self.interner.resolve(name);
        if target_mod.is_none() && self.lookup_var(name).is_some() {
            self.diags.error(
                "E0093",
                full_span,
                format!(
                    "match pattern '{ident}' refers to a local variable; only compile-time integer 'const' identifiers are allowed in match patterns"
                ),
            );
        } else if mods
            .iter()
            .any(|m| self.static_by_mod.contains_key(&(*m, name)))
        {
            self.diags.error(
                "E0093",
                full_span,
                format!("match pattern '{ident}' refers to a 'static', not a compile-time integer 'const'"),
            );
        } else if mods
            .iter()
            .any(|m| self.extern_symbol_by_mod.contains_key(&(*m, name)))
        {
            self.diags.error(
                "E0093",
                full_span,
                format!(
                    "match pattern '{ident}' refers to an 'extern symbol', not a compile-time integer 'const'"
                ),
            );
        } else if mods
            .iter()
            .any(|m| self.mmio_by_mod.contains_key(&(*m, name)))
        {
            self.diags.error(
                "E0093",
                full_span,
                format!("match pattern '{ident}' refers to an 'mmio' block, not a compile-time integer 'const'"),
            );
        } else if mods.iter().any(|m| {
            self.struct_by_mod.contains_key(&(*m, name))
                || self.generic_structs.contains_key(&(*m, name))
        }) {
            self.diags.error(
                "E0093",
                full_span,
                format!("match pattern '{ident}' refers to a 'struct', not a compile-time integer 'const'"),
            );
        } else if mods.iter().any(|m| {
            self.enum_by_mod.contains_key(&(*m, name))
                || self.generic_enums.contains_key(&(*m, name))
        }) {
            self.diags.error(
                "E0093",
                full_span,
                format!("match pattern '{ident}' refers to an 'enum' type (use '{ident}::Variant' to match a variant)"),
            );
        } else if mods.iter().any(|m| {
            self.fn_by_mod.contains_key(&(*m, name)) || self.generic_fns.contains_key(&(*m, name))
        }) {
            self.diags.error(
                "E0093",
                full_span,
                format!("match pattern '{ident}' refers to a function, not a compile-time integer 'const'"),
            );
        } else if target_mod.is_some() {
            self.diags.error(
                "E0060",
                name_span,
                format!("imported module has no constant '{ident}'"),
            );
        } else {
            self.diags.error(
                "E0060",
                name_span,
                format!("unknown constant '{ident}' in match pattern"),
            );
        }
        None
    }

    fn resolve_range_bound(
        &mut self,
        bound: &RangeBound,
        min_v: i128,
        max_v: i128,
        scrut_ty: &Ty,
        side: &str,
    ) -> Option<i128> {
        match bound {
            RangeBound::Int(pi, bspan) => {
                let Some(v) = pat_int_to_i128(*pi, min_v, max_v) else {
                    self.diags.error(
                        "E0041",
                        *bspan,
                        format!("range {side} does not fit in type '{}'", scrut_ty.display()),
                    );
                    return None;
                };
                Some(v)
            }
            RangeBound::Const {
                ns,
                name,
                name_span,
                span,
            } => {
                let val_i128 = self.resolve_pattern_const(*ns, *name, *name_span, *span)?;
                if val_i128 < min_v || val_i128 > max_v {
                    self.diags.error(
                        "E0041",
                        *span,
                        format!(
                            "range {side} constant '{}' value {val_i128} does not fit in type '{}'",
                            self.interner.resolve(*name),
                            scrut_ty.display()
                        ),
                    );
                    return None;
                }
                Some(val_i128)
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
                let indirect_vol = self.indirect_call_expr_reads_volatile(id);
                target_vol || indirect_vol || args.iter().any(|&a| self.expr_reads_volatile(a))
            }
            ExprKind::IndirectCall { callee, args } => {
                self.indirect_call_expr_reads_volatile(id)
                    || self.expr_reads_volatile(*callee)
                    || args.iter().any(|&a| self.expr_reads_volatile(a))
            }
            ExprKind::Unary { expr, .. } | ExprKind::Cast { expr, .. } | ExprKind::Try(expr) => {
                self.expr_reads_volatile(*expr)
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                self.expr_reads_volatile(*lhs) || self.expr_reads_volatile(*rhs)
            }
            ExprKind::Index { base, index } => {
                self.expr_reads_volatile(*base) || self.expr_reads_volatile(*index)
            }
            ExprKind::Slice { base, start, end } => {
                self.expr_reads_volatile(*base)
                    || start.map(|s| self.expr_reads_volatile(s)).unwrap_or(false)
                    || end.map(|e| self.expr_reads_volatile(e)).unwrap_or(false)
            }
            ExprKind::Match { scrutinee, arms } => {
                self.expr_reads_volatile(*scrutinee)
                    || arms.iter().any(|a| match &a.body {
                        MatchBody::Expr(e) => self.expr_reads_volatile(*e),
                        MatchBody::Block { tail, .. } => {
                            tail.map(|t| self.expr_reads_volatile(t)).unwrap_or(false)
                        }
                    })
            }
            ExprKind::If {
                cond,
                then_tail,
                else_branch,
                ..
            } => {
                self.expr_reads_volatile(*cond)
                    || then_tail
                        .map(|t| self.expr_reads_volatile(t))
                        .unwrap_or(false)
                    || match else_branch {
                        Some(IfElseExpr::Block { tail, .. }) => {
                            tail.map(|t| self.expr_reads_volatile(t)).unwrap_or(false)
                        }
                        Some(IfElseExpr::If(nested)) => self.expr_reads_volatile(*nested),
                        None => false,
                    }
            }
            ExprKind::MethodCall { receiver, args, .. } => {
                let target_vol = self
                    .call_targets
                    .get(&id)
                    .and_then(|fid| self.fn_reads_volatile.get(fid))
                    .copied()
                    .unwrap_or(false);
                target_vol
                    || self.indirect_call_expr_reads_volatile(id)
                    || self.expr_reads_volatile(*receiver)
                    || args.iter().any(|&a| self.expr_reads_volatile(a))
            }
            ExprKind::MmioAt { addr, .. } => self.expr_reads_volatile(*addr),
            ExprKind::Field { base, .. } => self.expr_reads_volatile(*base),
            _ => false,
        }
    }

    fn resolve_ident_atomic_place(
        &self,
        sym: SymbolId,
        _span: Span,
    ) -> Option<(ResolvedPlace, AtomicKind)> {
        if let Some(v) = self.lookup_var(sym) {
            match &v.ty {
                Ty::Atomic(ak) => {
                    return Some((
                        ResolvedPlace {
                            base: PlaceBase::Local(sym),
                            projs: Vec::new(),
                            ty: Ty::Atomic(*ak),
                            mutable: false,
                            volatile: false,
                            is_local_root: true,
                        },
                        *ak,
                    ));
                }
                Ty::Ptr { elem, .. } => {
                    if let Ty::Atomic(ak) = **elem {
                        return Some((
                            ResolvedPlace {
                                base: PlaceBase::DerefLocal(sym, Ty::Atomic(ak)),
                                projs: Vec::new(),
                                ty: Ty::Atomic(ak),
                                mutable: false,
                                volatile: false,
                                is_local_root: false,
                            },
                            ak,
                        ));
                    }
                }
                _ => {}
            }
        }
        if let Some(sid) = self.lookup_static(None, sym)
            && let Ty::Atomic(ak) = self.statics[sid].ty
        {
            return Some((
                ResolvedPlace {
                    base: PlaceBase::Static(sid),
                    projs: Vec::new(),
                    ty: Ty::Atomic(ak),
                    mutable: false,
                    volatile: false,
                    is_local_root: false,
                },
                ak,
            ));
        }
        None
    }

    fn extract_atomic_place(
        &mut self,
        place_opt: &Option<ResolvedPlace>,
        expr_id: ExprId,
        span: Span,
    ) -> Option<(ResolvedPlace, AtomicKind)> {
        if let Some(place) = place_opt {
            match place.ty {
                Ty::Atomic(ak) => return Some((place.clone(), ak)),
                Ty::Ptr { ref elem, .. } => {
                    if let Ty::Atomic(ak) = **elem {
                        if let PlaceBase::Static(sid) = place.base {
                            self.record_static_read(sid, span);
                        }
                        return Some((
                            ResolvedPlace {
                                base: PlaceBase::Deref(expr_id, Ty::Atomic(ak)),
                                projs: Vec::new(),
                                ty: Ty::Atomic(ak),
                                mutable: false,
                                volatile: false,
                                is_local_root: false,
                            },
                            ak,
                        ));
                    }
                }
                _ => {}
            }
        } else if let Ty::Ptr { ref elem, .. } = self.expr_types[expr_id.0 as usize]
            && let Ty::Atomic(ak) = **elem
        {
            return Some((
                ResolvedPlace {
                    base: PlaceBase::Deref(expr_id, Ty::Atomic(ak)),
                    projs: Vec::new(),
                    ty: Ty::Atomic(ak),
                    mutable: false,
                    volatile: false,
                    is_local_root: false,
                },
                ak,
            ));
        }
        None
    }

    fn check_atomic_method(
        &mut self,
        expr_id: ExprId,
        (place, kind): (ResolvedPlace, AtomicKind),
        method_sym: SymbolId,
        method_span: Span,
        args: &[ExprId],
        span: Span,
    ) -> Ty {
        let mname = self.interner.resolve(method_sym);
        let method = match mname {
            "load" => AtomicMethod::Load,
            "store" => AtomicMethod::Store,
            "swap" => AtomicMethod::Swap,
            "cas" => AtomicMethod::Cas,
            "add" => AtomicMethod::Add,
            "sub" => AtomicMethod::Sub,
            "or" => AtomicMethod::Or,
            "and" => AtomicMethod::And,
            other => {
                self.diags.error(
                    "E0607",
                    method_span,
                    format!(
                        "atomic type '{}' has no method '{other}' (supported: load, store, swap, cas, add, sub, or, and)",
                        kind.display()
                    ),
                );
                for a in args {
                    self.check_expr(*a, None);
                }
                return Ty::Error;
            }
        };

        if matches!(
            method,
            AtomicMethod::Add | AtomicMethod::Sub | AtomicMethod::Or | AtomicMethod::And
        ) && !kind.is_int()
        {
            self.diags.error(
                "E0607",
                method_span,
                format!(
                    "atomic method '{mname}' is only supported on integer atomics, not '{}'",
                    kind.display()
                ),
            );
            for a in args {
                self.check_expr(*a, None);
            }
            return Ty::Error;
        }

        let inner = kind.inner_ty();
        let (val_argc, max_argc) = match method {
            AtomicMethod::Load => (0usize, 1usize),
            AtomicMethod::Store
            | AtomicMethod::Swap
            | AtomicMethod::Add
            | AtomicMethod::Sub
            | AtomicMethod::Or
            | AtomicMethod::And => (1usize, 2usize),
            AtomicMethod::Cas => (2usize, 4usize),
        };
        if args.len() < val_argc || args.len() > max_argc {
            self.diags.error(
                "E0066",
                span,
                format!(
                    "atomic method '{}.{mname}' expects {val_argc}..={max_argc} argument(s), found {}",
                    kind.display(),
                    args.len()
                ),
            );
        }
        for &a in args.iter().take(val_argc) {
            let aty = self.check_expr(a, Some(&inner));
            self.expect_assignable(&inner, &aty, self.ast.expr(a).span);
        }

        // Parse optional explicit memory ordering argument(s): `Order::Relaxed | Acquire | Release | AcqRel | SeqCst`
        let parse_order = |this: &mut Self, expr_id: ExprId| -> Option<AtomicOrder> {
            let node = this.ast.expr(expr_id);
            if let ExprKind::Path {
                ns: None,
                base,
                base_generic_args,
                member,
                ..
            } = &node.kind
                && base_generic_args.is_empty()
                && this.interner.resolve(*base) == "Order"
            {
                return match this.interner.resolve(*member) {
                    "Relaxed" => Some(AtomicOrder::Relaxed),
                    "Acquire" => Some(AtomicOrder::Acquire),
                    "Release" => Some(AtomicOrder::Release),
                    "AcqRel" => Some(AtomicOrder::AcqRel),
                    "SeqCst" => Some(AtomicOrder::SeqCst),
                    other => {
                        this.diags.error(
                            "E0607",
                            node.span,
                            format!(
                                "unknown atomic memory ordering 'Order::{other}' (expected Relaxed, Acquire, Release, AcqRel, or SeqCst)"
                            ),
                        );
                        None
                    }
                };
            }
            this.diags.error(
                "E0607",
                node.span,
                "expected atomic memory ordering ('Order::Relaxed', 'Order::Acquire', 'Order::Release', 'Order::AcqRel', or 'Order::SeqCst')",
            );
            None
        };

        let (order, fail_order) = match method {
            AtomicMethod::Load => {
                let ord = if let Some(&a) = args.get(val_argc) {
                    let o = parse_order(self, a).unwrap_or(AtomicOrder::Acquire);
                    if matches!(o, AtomicOrder::Release | AtomicOrder::AcqRel) {
                        self.diags.error(
                            "E0607",
                            self.ast.expr(a).span,
                            "atomic load ordering cannot be 'Order::Release' or 'Order::AcqRel'",
                        );
                        AtomicOrder::Acquire
                    } else {
                        o
                    }
                } else {
                    AtomicOrder::Acquire
                };
                (ord, ord)
            }
            AtomicMethod::Store => {
                let ord = if let Some(&a) = args.get(val_argc) {
                    let o = parse_order(self, a).unwrap_or(AtomicOrder::Release);
                    if matches!(o, AtomicOrder::Acquire | AtomicOrder::AcqRel) {
                        self.diags.error(
                            "E0607",
                            self.ast.expr(a).span,
                            "atomic store ordering cannot be 'Order::Acquire' or 'Order::AcqRel'",
                        );
                        AtomicOrder::Release
                    } else {
                        o
                    }
                } else {
                    AtomicOrder::Release
                };
                (ord, ord)
            }
            AtomicMethod::Swap
            | AtomicMethod::Add
            | AtomicMethod::Sub
            | AtomicMethod::Or
            | AtomicMethod::And => {
                let ord = if let Some(&a) = args.get(val_argc) {
                    parse_order(self, a).unwrap_or(AtomicOrder::AcqRel)
                } else {
                    AtomicOrder::AcqRel
                };
                (ord, ord)
            }
            AtomicMethod::Cas => {
                let succ = if let Some(&a) = args.get(val_argc) {
                    parse_order(self, a).unwrap_or(AtomicOrder::AcqRel)
                } else {
                    AtomicOrder::AcqRel
                };
                let fail = if let Some(&a) = args.get(val_argc + 1) {
                    let f = parse_order(self, a).unwrap_or(AtomicOrder::Acquire);
                    if matches!(f, AtomicOrder::Release | AtomicOrder::AcqRel) {
                        self.diags.error(
                            "E0607",
                            self.ast.expr(a).span,
                            "atomic CAS failure ordering cannot be 'Order::Release' or 'Order::AcqRel'",
                        );
                        AtomicOrder::Acquire
                    } else {
                        f
                    }
                } else {
                    match succ {
                        AtomicOrder::AcqRel => AtomicOrder::Acquire,
                        AtomicOrder::Release => AtomicOrder::Relaxed,
                        other => other,
                    }
                };
                (succ, fail)
            }
        };

        // Atomic reads/RMWs count as volatile for `wait` polling!
        if !matches!(method, AtomicMethod::Store) {
            self.expr_volatile[expr_id.0 as usize] = true;
            if let Some(cur) = self.current_fn {
                self.fn_reads_volatile.insert(cur, true);
            }
        }

        self.expr_res[expr_id.0 as usize] = ExprResolution::AtomicOp {
            place,
            kind,
            method,
            order,
            fail_order,
        };

        match method {
            AtomicMethod::Store => Ty::Unit,
            AtomicMethod::Cas => Ty::Bool,
            AtomicMethod::Load
            | AtomicMethod::Swap
            | AtomicMethod::Add
            | AtomicMethod::Sub
            | AtomicMethod::Or
            | AtomicMethod::And => inner,
        }
    }

    /// Policy 2 Cross-Context Race Analysis:
    /// - Partitions execution into `Main` (`@entry`, or non-IRQ-only roots if no `@entry`)
    ///   and one distinct context per `@irq` handler.
    /// - Propagates `(fn_id, in_critical)` across direct calls and `asm` tail/call edges.
    /// - Rejects unguarded accesses when a written `static mut` is touched by >=2 contexts:
    ///   * `Main` vs any `@irq`: unguarded accesses in `Main` fail with `E0601`.
    ///   * Two distinct `@irq` handlers: unguarded accesses in those `@irq` handlers also fail with `E0601`.
    ///   * Single owning `@irq` + `Main`: accesses inside that `@irq` need no `critical` block.
    fn check_irq_shared_state(&mut self) {
        if self.statics.is_empty() {
            return;
        }
        let irq_roots: Vec<usize> = self
            .fn_sigs
            .iter()
            .filter(|s| s.meta.is_irq)
            .map(|s| s.id)
            .collect();
        if irq_roots.is_empty() {
            return;
        }

        // Helper: BFS from a set of root functions, tracking `(fn_id, guarded: bool)`.
        let reach_context = |roots: &[usize],
                             edges: &HashMap<usize, Vec<(usize, bool, Span)>>|
         -> HashSet<(usize, bool)> {
            let mut visited: HashSet<(usize, bool)> = HashSet::new();
            let mut queue: Vec<(usize, bool)> = Vec::new();
            for &r in roots {
                if visited.insert((r, false)) {
                    queue.push((r, false));
                }
            }
            while let Some((fid, guarded)) = queue.pop() {
                if let Some(callees) = edges.get(&fid) {
                    for &(callee, edge_crit, _) in callees {
                        let next_g = guarded || edge_crit;
                        if visited.insert((callee, next_g)) {
                            queue.push((callee, next_g));
                        }
                    }
                }
            }
            visited
        };

        // Per-IRQ reachability
        let irq_contexts: Vec<(usize, HashSet<(usize, bool)>)> = irq_roots
            .iter()
            .map(|&rid| (rid, reach_context(&[rid], &self.call_edges_crit)))
            .collect();

        // Main context roots: `@entry` if present; otherwise top-level non-IRQ functions
        // (not exclusively IRQ-reachable and not only called as helpers by another non-IRQ function).
        let main_roots: Vec<usize> = if let Some(entry_id) = self.entry_fn {
            vec![entry_id]
        } else {
            let all_irq_fns: HashSet<usize> = irq_contexts
                .iter()
                .flat_map(|(_, vis)| vis.iter().map(|&(fid, _)| fid))
                .collect();
            let called_by_non_irq: HashSet<usize> = self
                .call_edges_crit
                .iter()
                .filter(|&(&caller, _)| !self.fn_sigs[caller].meta.is_irq)
                .flat_map(|(_, edges)| edges.iter().map(|&(callee, _, _)| callee))
                .collect();
            let roots: Vec<usize> = self
                .fn_sigs
                .iter()
                .filter(|s| {
                    !s.meta.is_irq
                        && !all_irq_fns.contains(&s.id)
                        && !called_by_non_irq.contains(&s.id)
                })
                .map(|s| s.id)
                .collect();
            if roots.is_empty() {
                self.fn_sigs
                    .iter()
                    .filter(|s| !s.meta.is_irq && !all_irq_fns.contains(&s.id))
                    .map(|s| s.id)
                    .collect()
            } else {
                roots
            }
        };
        let main_reach = reach_context(&main_roots, &self.call_edges_crit);

        // Summarize accesses per static_id for a given reachability set:
        // returns `(touched, wrote, unguarded_spans: Vec<(usize, Span)>)`
        let summarize = |reach: &HashSet<(usize, bool)>,
                         sid: usize,
                         critical_guards: bool,
                         accesses: &HashMap<usize, Vec<StaticAccess>>|
         -> (bool, bool, Vec<(usize, Span)>) {
            let mut touched = false;
            let mut wrote = false;
            let mut unguarded: Vec<(usize, Span)> = Vec::new();
            let mut seen_fn_guard: HashMap<usize, (bool, bool)> = HashMap::new();
            for &(fid, g) in reach {
                let entry = seen_fn_guard.entry(fid).or_insert((false, false));
                if g {
                    entry.1 = true;
                } else {
                    entry.0 = true;
                }
            }
            for (fid, (reached_unguarded, _)) in seen_fn_guard {
                if let Some(list) = accesses.get(&fid) {
                    for acc in list {
                        if acc.static_id != sid {
                            continue;
                        }
                        touched = true;
                        if acc.is_write {
                            wrote = true;
                        }
                        if !critical_guards || (reached_unguarded && !acc.in_critical) {
                            unguarded.push((fid, acc.span));
                        }
                    }
                }
            }
            (touched, wrote, unguarded)
        };

        let mut shared_statics: HashSet<usize> = HashSet::new();

        for st in &self.statics {
            if !st.mutable || st.allow_irq_race {
                continue;
            }
            let sid = st.id;
            let sname = self.interner.resolve(st.name);
            // Under `[target] smp = true`, local-core `critical { ... }` only guards `@per_core`
            // statics; global `static mut`s shared with `@irq` need atomics or a SpinLock.
            let critical_guards = !self.smp || st.per_core;

            let (main_touches, main_writes, main_unguarded) =
                summarize(&main_reach, sid, critical_guards, &self.fn_static_accesses);

            struct IrqTouch {
                irq_id: usize,
                writes: bool,
                unguarded: Vec<(usize, Span)>,
            }
            let mut irq_touchers: Vec<IrqTouch> = Vec::new();
            for (irq_id, ireach) in &irq_contexts {
                let (t, w, u) = summarize(ireach, sid, critical_guards, &self.fn_static_accesses);
                if t {
                    irq_touchers.push(IrqTouch {
                        irq_id: *irq_id,
                        writes: w,
                        unguarded: u,
                    });
                }
            }

            let total_contexts = usize::from(main_touches) + irq_touchers.len();
            let any_writer = main_writes || irq_touchers.iter().any(|it| it.writes);
            if total_contexts < 2 || !any_writer {
                continue;
            }

            shared_statics.insert(sid);

            let smp_note = "under '[target] smp = true', 'critical { ... }' only masks local-core interrupts and cannot prevent cross-core races; use an atomic type, 'SpinLock<T>', '@per_core', or '@allow(irq_race)'";

            // 1. Main-vs-IRQ race: every unguarded access in Main is an error
            if main_touches && !irq_touchers.is_empty() {
                let irq_names: Vec<&str> = irq_touchers
                    .iter()
                    .map(|it| self.interner.resolve(self.fn_sigs[it.irq_id].name))
                    .collect();
                for (fid, sp) in main_unguarded {
                    if self.fn_sigs[fid].meta.allow_irq_race {
                        continue;
                    }
                    let note = if !critical_guards {
                        smp_note
                    } else {
                        "wrap the access in 'critical { ... }', use an atomic type (e.g. 'AtomicU64'/'AtomicBool'), or annotate '@allow(irq_race)'"
                    };
                    self.diags.push(
                        Diagnostic::error(
                            "E0601",
                            sp,
                            format!(
                                "unguarded access to IRQ-shared static '{sname}' (also accessed by '@irq' handler '{}')",
                                irq_names.join("', '")
                            ),
                        )
                        .with_note(note),
                    );
                }
            }

            // 2. Policy 2: IRQ-vs-IRQ race when >= 2 distinct @irq handlers share a written static mut
            if irq_touchers.len() >= 2 {
                for it in &irq_touchers {
                    let other_names: Vec<&str> = irq_touchers
                        .iter()
                        .filter(|o| o.irq_id != it.irq_id)
                        .map(|o| self.interner.resolve(self.fn_sigs[o.irq_id].name))
                        .collect();
                    for &(fid, sp) in &it.unguarded {
                        if self.fn_sigs[fid].meta.allow_irq_race {
                            continue;
                        }
                        let note = if !critical_guards {
                            smp_note
                        } else {
                            "nested interrupts can preempt another '@irq'; wrap in 'critical { ... }', use an atomic type, or annotate '@allow(irq_race)'"
                        };
                        self.diags.push(
                            Diagnostic::error(
                                "E0601",
                                sp,
                                format!(
                                    "unguarded access to static '{sname}' shared between multiple '@irq' handlers (conflicts with '{}')",
                                    other_names.join("', '")
                                ),
                            )
                            .with_note(note),
                        );
                    }
                }
            }
        }

        // Check pointer escapes out of `critical { ... }` for IRQ-shared statics
        for &(sid, sp) in &self.critical_ptr_escapes {
            if shared_statics.contains(&sid) {
                let sname = self.interner.resolve(self.statics[sid].name);
                self.diags.push(
                    Diagnostic::error(
                        "E0604",
                        sp,
                        format!(
                            "pointer or slice to IRQ-shared static '{sname}' cannot escape a 'critical' block"
                        ),
                    )
                    .with_note(
                        "using a reference to IRQ-shared state after interrupts are re-enabled would allow unsynchronized access",
                    ),
                );
            }
        }
    }

    fn check_effects_and_call_graph(&mut self) {
        // 1. Effect compatibility across call edges
        let allocs = self.compute_allocating_fns();
        for &(fid, sp) in &self.fn_value_no_alloc_checks {
            if allocs.contains(&fid) {
                self.diags.error(
                    "E0303",
                    sp,
                    format!(
                        "allocating function '{}' cannot be converted to a '@no_alloc' / '@irq_safe' function pointer",
                        self.interner.resolve(self.fn_sigs[fid].name)
                    ),
                );
            }
        }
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
            } else if c_sig.meta.effects.no_alloc && allocs.contains(&callee) {
                self.diags.error(
                    "E0303",
                    call_span,
                    format!(
                        "'@no_alloc' function '{}' cannot call allocating function '{}'",
                        self.interner.resolve(c_sig.name),
                        self.interner.resolve(t_sig.name)
                    ),
                );
            }
        }

        // 1b. User-defined static call-graph effects (@effect / @forbid / @requires / @provides)
        self.check_custom_effects();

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

    fn check_custom_effects(&mut self) {
        #[derive(Clone, Copy)]
        enum PerformReason {
            Direct,
            IndirectCall,
            ViaCallee(usize),
        }

        // Collect all effect tags that are forbidden anywhere (fn attrs, scoped blocks, fn ptr conversions).
        let mut forbidden_tags: BTreeSet<String> = BTreeSet::new();
        for sig in &self.fn_sigs {
            forbidden_tags.extend(sig.meta.custom_forbids.iter().cloned());
        }
        for call in &self.custom_direct_calls {
            forbidden_tags.extend(call.scope_forbids.iter().cloned());
        }
        for ic in &self.custom_indirect_calls {
            forbidden_tags.extend(ic.scope_forbids.iter().cloned());
        }
        for chk in &self.fn_value_custom_effect_checks {
            forbidden_tags.extend(chk.exp_forbids.iter().cloned());
        }

        // For each forbidden tag, compute the transitive set of functions that may perform it.
        let mut may_perform_by_tag: HashMap<String, HashMap<usize, PerformReason>> = HashMap::new();
        for tag in &forbidden_tags {
            let mut map: HashMap<usize, PerformReason> = HashMap::new();
            for sig in &self.fn_sigs {
                if sig.meta.custom_effects.contains(tag) {
                    map.insert(sig.id, PerformReason::Direct);
                }
            }
            for ic in &self.custom_indirect_calls {
                if let Ty::FnPtr { custom, .. } = &ic.fp_ty
                    && !custom.as_ref().is_some_and(|c| c.forbids.contains(tag))
                {
                    map.entry(ic.caller).or_insert(PerformReason::IndirectCall);
                }
            }
            loop {
                let mut changed = false;
                for call in &self.custom_direct_calls {
                    if map.contains_key(&call.caller) {
                        continue;
                    }
                    if map.contains_key(&call.callee) {
                        map.insert(call.caller, PerformReason::ViaCallee(call.callee));
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            may_perform_by_tag.insert(tag.clone(), map);
        }

        let format_chain = |start: usize, map: &HashMap<usize, PerformReason>| -> String {
            let mut parts = Vec::new();
            let mut cur = start;
            let mut seen = HashSet::new();
            while seen.insert(cur) {
                let name = self.interner.resolve(self.fn_sigs[cur].name).to_owned();
                match map.get(&cur) {
                    Some(PerformReason::Direct) => {
                        parts.push(name);
                        break;
                    }
                    Some(PerformReason::IndirectCall) => {
                        parts.push(format!("{name} (indirect call)"));
                        break;
                    }
                    Some(PerformReason::ViaCallee(next)) => {
                        parts.push(name);
                        cur = *next;
                    }
                    None => {
                        parts.push(name);
                        break;
                    }
                }
            }
            parts.join(" -> ")
        };

        // A. Function-value conversions to @forbid(...) / @requires(...) function pointers
        let fn_val_checks = self.fn_value_custom_effect_checks.clone();
        for chk in fn_val_checks {
            let fname = self.interner.resolve(self.fn_sigs[chk.fid].name).to_owned();
            for tag in &chk.exp_forbids {
                if let Some(map) = may_perform_by_tag.get(tag)
                    && let Some(&reason) = map.get(&chk.fid)
                {
                    let diag = match reason {
                        PerformReason::Direct => Diagnostic::error(
                            "E0714",
                            chk.span,
                            format!(
                                "function '{fname}' has '@effect({tag})' and cannot be converted to a '@forbid({tag})' function pointer"
                            ),
                        ),
                        PerformReason::IndirectCall => Diagnostic::error(
                            "E0714",
                            chk.span,
                            format!(
                                "function '{fname}' performs an indirect call without '@forbid({tag})' and cannot be converted to a '@forbid({tag})' function pointer"
                            ),
                        ),
                        PerformReason::ViaCallee(_) => {
                            let chain = format_chain(chk.fid, map);
                            Diagnostic::error(
                                "E0714",
                                chk.span,
                                format!(
                                    "function '{fname}' transitively performs effect '{tag}' and cannot be converted to a '@forbid({tag})' function pointer"
                                ),
                            )
                            .with_note(format!("effect '{tag}' chain: {chain}"))
                        }
                    };
                    self.diags.push(diag);
                }
            }
            let inferred_reqs: Vec<String> = self.fn_sigs[chk.fid]
                .meta
                .custom_requires
                .iter()
                .filter(|r| {
                    !self.fn_sigs[chk.fid]
                        .meta
                        .explicit_custom_requires
                        .contains(*r)
                })
                .cloned()
                .collect();
            for req in inferred_reqs {
                if !chk.exp_requires.contains(&req) {
                    self.diags.error(
                        "E0714",
                        chk.span,
                        format!(
                            "monomorphized function '{fname}' requires effect '{req}' and cannot be converted to a function pointer without '@requires({req})'"
                        ),
                    );
                }
            }
        }

        // B. Direct and method calls
        let direct_calls = self.custom_direct_calls.clone();
        for call in direct_calls {
            let caller_sig = &self.fn_sigs[call.caller];
            let callee_sig = &self.fn_sigs[call.callee];
            let caller_name = self.interner.resolve(caller_sig.name).to_owned();
            let callee_name = self.interner.resolve(callee_sig.name).to_owned();

            // Check @forbid (function-level + scoped blocks)
            let mut active_forbids: BTreeSet<&str> = caller_sig
                .meta
                .custom_forbids
                .iter()
                .map(String::as_str)
                .collect();
            for tag in &call.scope_forbids {
                active_forbids.insert(tag.as_str());
            }
            for tag in active_forbids {
                if let Some(map) = may_perform_by_tag.get(tag)
                    && let Some(&reason) = map.get(&call.callee)
                {
                    let ctx_desc = if caller_sig.meta.custom_forbids.contains(tag) {
                        format!("'@forbid({tag})' function '{caller_name}'")
                    } else {
                        format!("'@forbid({tag})' block in '{caller_name}'")
                    };
                    let diag = match reason {
                        PerformReason::Direct => Diagnostic::error(
                            "E0712",
                            call.span,
                            format!(
                                "{ctx_desc} cannot call '{callee_name}' (which has '@effect({tag})')"
                            ),
                        ),
                        PerformReason::IndirectCall => Diagnostic::error(
                            "E0712",
                            call.span,
                            format!(
                                "{ctx_desc} cannot call '{callee_name}' (which performs an indirect call without '@forbid({tag})')"
                            ),
                        ),
                        PerformReason::ViaCallee(_) => {
                            let chain = format_chain(call.callee, map);
                            Diagnostic::error(
                                "E0712",
                                call.span,
                                format!(
                                    "{ctx_desc} cannot call '{callee_name}' (which transitively performs effect '{tag}')"
                                ),
                            )
                            .with_note(format!("effect '{tag}' chain: {chain}"))
                        }
                    };
                    self.diags.push(diag);
                }
            }

            // Check @requires
            let callee_reqs: Vec<String> =
                callee_sig.meta.custom_requires.iter().cloned().collect();
            for req in callee_reqs {
                let satisfied = caller_sig.meta.custom_requires.contains(&req)
                    || caller_sig.meta.custom_provides.contains(&req)
                    || call.scope_provides.contains(&req);
                if !satisfied {
                    self.diags.push(
                        Diagnostic::error(
                            "E0713",
                            call.span,
                            format!(
                                "function '{caller_name}' cannot call '{callee_name}' without required effect '{req}'"
                            ),
                        )
                        .with_note(format!(
                            "propagate with '@requires({req})' on '{caller_name}' or establish it with '@provides({req})' / '@provides({req}) {{ ... }}'"
                        )),
                    );
                }
            }
        }

        // C. Indirect calls through function pointers
        let indirect_calls = self.custom_indirect_calls.clone();
        let empty_set = BTreeSet::new();
        for ic in indirect_calls {
            let Ty::FnPtr { custom, .. } = &ic.fp_ty else {
                continue;
            };
            let (fp_forbids, fp_requires) = match custom {
                Some(c) => (&c.forbids, &c.requires),
                None => (&empty_set, &empty_set),
            };
            let caller_sig = &self.fn_sigs[ic.caller];
            let caller_name = self.interner.resolve(caller_sig.name).to_owned();
            let fp_disp = ic.fp_ty.display();

            // Check @forbid
            let mut active_forbids: BTreeSet<&str> = caller_sig
                .meta
                .custom_forbids
                .iter()
                .map(String::as_str)
                .collect();
            for tag in &ic.scope_forbids {
                active_forbids.insert(tag.as_str());
            }
            for tag in active_forbids {
                if !fp_forbids.contains(tag) {
                    let ctx_desc = if caller_sig.meta.custom_forbids.contains(tag) {
                        format!("'@forbid({tag})' function '{caller_name}'")
                    } else {
                        format!("'@forbid({tag})' block in '{caller_name}'")
                    };
                    self.diags.error(
                        "E0712",
                        ic.span,
                        format!(
                            "{ctx_desc} cannot perform indirect call through '{fp_disp}' without '@forbid({tag})'"
                        ),
                    );
                }
            }

            // Check @requires
            for req in fp_requires {
                let satisfied = caller_sig.meta.custom_requires.contains(req)
                    || caller_sig.meta.custom_provides.contains(req)
                    || ic.scope_provides.contains(req);
                if !satisfied {
                    self.diags.push(
                        Diagnostic::error(
                            "E0713",
                            ic.span,
                            format!(
                                "function '{caller_name}' cannot perform indirect call through '{fp_disp}' without required effect '{req}'"
                            ),
                        )
                        .with_note(format!(
                            "propagate with '@requires({req})' on '{caller_name}' or establish it with '@provides({req})' / '@provides({req}) {{ ... }}'"
                        )),
                    );
                }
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

fn align_up(offset: u64, align: u64) -> u64 {
    if align <= 1 {
        return offset;
    }
    let rem = offset % align;
    if rem == 0 {
        offset
    } else {
        offset.saturating_add(align - rem)
    }
}

fn raw_bits_to_i128(raw: u128, bits: u32) -> i128 {
    let shift = 128 - bits;
    ((raw << shift) as i128) >> shift
}

fn ty_int_bounds(ty: &Ty, ptr_bits: u8) -> Option<(i128, i128)> {
    Some(match ty {
        Ty::U8 => (0, u8::MAX as i128),
        Ty::U16 => (0, u16::MAX as i128),
        Ty::U32 => (0, u32::MAX as i128),
        Ty::U64 => (0, u64::MAX as i128),
        Ty::Usize => {
            if ptr_bits == 32 {
                (0, u32::MAX as i128)
            } else {
                (0, u64::MAX as i128)
            }
        }
        Ty::I8 => (i8::MIN as i128, i8::MAX as i128),
        Ty::I16 => (i16::MIN as i128, i16::MAX as i128),
        Ty::I32 => (i32::MIN as i128, i32::MAX as i128),
        Ty::I64 => (i64::MIN as i128, i64::MAX as i128),
        Ty::Isize => {
            if ptr_bits == 32 {
                (i32::MIN as i128, i32::MAX as i128)
            } else {
                (i64::MIN as i128, i64::MAX as i128)
            }
        }
        _ => return None,
    })
}

fn pat_int_to_i128(pi: PatInt, min_v: i128, max_v: i128) -> Option<i128> {
    let val = if pi.neg {
        if min_v >= 0 {
            return None;
        }
        if pi.val > min_v.unsigned_abs() {
            return None;
        }
        -(pi.val as i128)
    } else {
        if pi.val > max_v as u128 {
            return None;
        }
        pi.val as i128
    };
    if val < min_v || val > max_v {
        None
    } else {
        Some(val)
    }
}

fn i128_to_raw_bits(val: i128, ty: &Ty, ptr_bits: u8) -> u128 {
    let bits = ty.int_bits_for(ptr_bits).unwrap_or(64);
    let mask = if bits == 64 {
        u64::MAX as u128
    } else {
        (1u128 << bits) - 1
    };
    (val as u128) & mask
}

fn insert_interval(intervals: &mut Vec<(i128, i128)>, lo: i128, hi: i128) {
    intervals.push((lo, hi));
    intervals.sort_unstable_by_key(|&(a, _)| a);
    let mut merged: Vec<(i128, i128)> = Vec::with_capacity(intervals.len());
    for (a, b) in intervals.drain(..) {
        if let Some(last) = merged.last_mut()
            && a <= last.1.saturating_add(1)
        {
            if b > last.1 {
                last.1 = b;
            }
            continue;
        }
        merged.push((a, b));
    }
    *intervals = merged;
}

fn intervals_cover(intervals: &[(i128, i128)], lo: i128, hi: i128) -> bool {
    intervals.iter().any(|&(a, b)| a <= lo && b >= hi)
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
            StmtKind::Match { arms, .. }
                if arms.iter().any(|a| match &a.body {
                    MatchBody::Block { stmts, .. } => block_has_break(ast, stmts),
                    MatchBody::Expr(_) => false,
                }) =>
            {
                return true;
            }
            StmtKind::Wait {
                timeout: Some((_, on_timeout)),
                ..
            } if block_has_break(ast, on_timeout) => return true,
            StmtKind::Critical { body } if block_has_break(ast, body) => return true,
            StmtKind::EffectScope { body, .. } if block_has_break(ast, body) => return true,
            _ => {}
        }
    }
    false
}
