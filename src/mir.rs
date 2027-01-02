use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::diag::Span;
use crate::intern::{Interner, SymbolId};
use crate::sema::{
    AssignTarget, AtomicKind, AtomicMethod, AtomicOrder, BarrierIntrinsicOp, BitIntrinsicOp,
    CacheIntrinsicOp, CheckedProgram, ConstValue, ExprResolution, FnEffects, IndirectCallTarget,
    MaybeUninitMethod, MmioBase, MmioLocation, PlaceBase, PlaceProj, ResolvedAsmOperand,
    ResolvedMatch, ResolvedPattern, ResolvedPlace, RotIntrinsicOp, Ty,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LocalId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);

#[derive(Debug, Clone)]
pub struct MirStruct {
    pub name: String,
    pub packed: bool,
    pub transparent: bool,
    pub endian: Option<Endianness>,
    pub align: Option<u64>,
    pub tail_pad: u64,
    pub fields: Vec<Ty>,
}

#[derive(Debug, Clone)]
pub struct MirEnum {
    pub name: String,
    pub backing_ty: Ty,
    pub is_tagged: bool,
    pub payload_size: u64,
    pub payload_align: u64,
}

pub fn tagged_payload_chunk(payload_size: u64, payload_align: u64) -> (Ty, u64) {
    let unit = match payload_align {
        a if a >= 8 => 8u64,
        a if a >= 4 => 4u64,
        a if a >= 2 => 2u64,
        _ => 1u64,
    };
    let chunk_ty = match unit {
        8 => Ty::U64,
        4 => Ty::U32,
        2 => Ty::U16,
        _ => Ty::U8,
    };
    let size = payload_size.max(1);
    let count = size.div_ceil(unit);
    (chunk_ty, count)
}

#[derive(Debug, Clone)]
pub enum MirConst {
    Zero,
    Int(u128, Ty),
    Float(f64, Ty),
    Bool(bool),
    Str {
        id: usize,
        len: usize,
    },
    FnPtr(String),
    Struct {
        struct_idx: usize,
        fields: Vec<MirConst>,
    },
    Array {
        elem_ty: Ty,
        elems: Vec<MirConst>,
    },
    ArrayRepeat {
        elem_ty: Ty,
        value: Box<MirConst>,
        len: u64,
    },
}

#[derive(Debug, Clone)]
pub struct MirStatic {
    pub name: String,
    pub is_extern: bool,
    pub is_internal: bool,
    pub mutable: bool,
    pub ty: Ty,
    pub init: Option<MirConst>,
    pub section: Option<String>,
    pub align: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct MirExternFn {
    pub name: String,
    pub params: Vec<Ty>,
    pub ret_ty: Ty,
}

#[derive(Debug, Clone)]
pub struct MirProgram {
    pub structs: Vec<MirStruct>,
    pub enums: Vec<MirEnum>,
    pub statics: Vec<MirStatic>,
    pub extern_symbols: Vec<String>,
    pub extern_fns: Vec<MirExternFn>,
    pub rodata: Vec<Vec<u8>>,
    pub functions: Vec<MirFunction>,
    pub entry_fn: Option<String>,
    pub address_taken_fns: Vec<String>,
    pub indirect_call_targets: HashMap<String, Vec<String>>,
    pub indirect_stack_caps: HashMap<String, Vec<u64>>,
    pub fn_ptr_stack_caps: Vec<(String, u64)>,
    pub has_fpu: bool,
}

impl MirProgram {
    /// Returns `true` when the program defines a non-naked `@entry` function and
    /// therefore uses Mantle's auto-generated `__mantle_reset` startup trampoline.
    pub fn uses_auto_reset(&self) -> bool {
        self.entry_fn.as_deref().is_some_and(|entry| {
            self.functions
                .iter()
                .any(|f| f.name == entry && !f.meta.is_naked)
        })
    }
}

#[derive(Debug, Clone)]
pub enum MirPlaceBase {
    Local(LocalId),
    Static(usize),
    Ptr(Operand),
}

#[derive(Debug, Clone)]
pub enum MirProj {
    Field {
        struct_idx: usize,
        field_idx: usize,
        field_ty: Ty,
    },
    ArrayIndex {
        elem_ty: Ty,
        len: u64,
        index: Operand,
    },
    PtrIndex {
        elem_ty: Ty,
        index: Operand,
    },
    TaggedTag {
        enum_idx: usize,
    },
    TaggedPayload {
        enum_idx: usize,
    },
}

#[derive(Debug, Clone)]
pub struct MirPlace {
    pub base: MirPlaceBase,
    pub projs: Vec<MirProj>,
    pub ty: Ty,
    pub volatile: bool,
}

#[derive(Debug, Clone)]
pub struct MirAsmOutput {
    pub place: MirPlace,
    pub early_clobber: bool,
    pub reg: Option<String>,
    pub tied_input: Option<Operand>,
}

#[derive(Debug, Clone)]
pub enum MirAsmInput {
    Reg(Operand, Option<String>),
    Imm(u128, Ty),
}

#[derive(Debug, Clone)]
pub struct MirAsm {
    pub llvm_template: String,
    pub raw_template: String,
    pub outputs: Vec<MirAsmOutput>,
    pub inputs: Vec<MirAsmInput>,
    pub clobbers: Vec<String>,
    pub noreturn: bool,
    pub nomem: bool,
    pub pure_asm: bool,
}

#[derive(Debug, Clone)]
pub struct MirFunction {
    pub name: String,
    pub span: Span,
    pub sret_param: Option<LocalId>,
    pub params: Vec<(LocalId, Ty)>,
    pub ret_ty: Ty,
    pub meta: FnEffects,
    pub locals: Vec<MirLocal>,
    pub blocks: Vec<BasicBlock>,
}

#[derive(Debug, Clone)]
pub struct MirLocal {
    pub id: LocalId,
    pub ty: Ty,
    pub min_align: u64,
}

#[derive(Debug, Clone)]
pub struct BasicBlock {
    pub id: BlockId,
    pub stmts: Vec<MirStmt>,
    pub stmt_spans: Vec<Span>,
    pub term: Terminator,
}

#[derive(Debug, Clone)]
pub enum Operand {
    Local(LocalId, Ty),
    IntConst(u128, Ty),
    FloatConst(f64, Ty),
    BoolConst(bool),
    StrConst { id: usize, len: usize },
    ExternSymbolAddr(usize),
    FnAddr(String, Ty),
}

impl Operand {
    pub fn ty(&self) -> Ty {
        match self {
            Operand::Local(_, t)
            | Operand::IntConst(_, t)
            | Operand::FloatConst(_, t)
            | Operand::FnAddr(_, t) => t.clone(),
            Operand::BoolConst(_) => Ty::Bool,
            Operand::ExternSymbolAddr(_) => Ty::Usize,
            Operand::StrConst { .. } => Ty::Slice {
                mutable: false,
                volatile: false,
                elem: Box::new(Ty::U8),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirOverflowOp {
    Add,
    Sub,
    Mul,
}

#[derive(Debug, Clone)]
pub enum Rvalue {
    Use(Operand),
    Unary {
        op: UnaryOp,
        operand: Operand,
        ty: Ty,
    },
    Binary {
        op: BinaryOp,
        lhs: Operand,
        rhs: Operand,
        ty: Ty,
    },
    SignedDivOverflow {
        lhs: Operand,
        rhs: Operand,
        ty: Ty,
    },
    ShiftOutOfBounds {
        rhs: Operand,
        ty: Ty,
    },
    BitIntrinsic {
        op: BitIntrinsicOp,
        operand: Operand,
        ty: Ty,
    },
    RotIntrinsic {
        op: RotIntrinsicOp,
        value: Operand,
        shift: Operand,
        ty: Ty,
    },
    Cast {
        operand: Operand,
        from: Ty,
        to: Ty,
    },
    MmioRead {
        addr: Operand,
        width: RegWidth,
    },
    MmioBitfieldRead {
        addr: Operand,
        width: RegWidth,
        lo: u8,
        hi: u8,
        is_single_bit: bool,
    },
    SliceLen(Operand),
    SlicePtr(Operand),
    MakeSlice {
        ptr: Operand,
        len: Operand,
    },
    PtrAdd {
        ptr: Operand,
        index: Operand,
        elem_ty: Ty,
    },
    SliceIndex {
        slice: Operand,
        index: Operand,
        elem_ty: Ty,
        volatile: bool,
    },
    PlaceRead(MirPlace),
    AddrOf(MirPlace),
    AtomicLoad {
        place: MirPlace,
        kind: AtomicKind,
        order: AtomicOrder,
    },
    AtomicRmw {
        place: MirPlace,
        kind: AtomicKind,
        op: AtomicMethod,
        value: Operand,
        order: AtomicOrder,
    },
    AtomicCas {
        place: MirPlace,
        kind: AtomicKind,
        expected: Operand,
        new: Operand,
        order: AtomicOrder,
        fail_order: AtomicOrder,
    },
    Call {
        callee: String,
        args: Vec<Operand>,
        ret_ty: Ty,
    },
    IndirectCall {
        callee: Operand,
        args: Vec<Operand>,
        ret_ty: Ty,
    },
}

#[derive(Debug, Clone)]
pub enum MirStmt {
    Assign(LocalId, Rvalue),
    CheckedArith {
        dst: LocalId,
        overflow: LocalId,
        op: MirOverflowOp,
        lhs: Operand,
        rhs: Operand,
        ty: Ty,
    },
    PlaceAssign {
        place: MirPlace,
        value: Operand,
    },
    MmioWrite {
        addr: Operand,
        width: RegWidth,
        value: Operand,
    },
    MmioBitfieldWriteRw {
        addr: Operand,
        width: RegWidth,
        lo: u8,
        hi: u8,
        is_single_bit: bool,
        value: Operand,
    },
    MmioBitfieldWriteW1c {
        addr: Operand,
        width: RegWidth,
        lo: u8,
        hi: u8,
        is_single_bit: bool,
        value: Operand,
    },
    Trap,
    AssertFail {
        span: Span,
    },
    CriticalEnter {
        saved: LocalId,
    },
    CriticalExit {
        saved: LocalId,
    },
    Barrier(BarrierIntrinsicOp),
    CacheOp {
        op: CacheIntrinsicOp,
        addr: Operand,
        len: Operand,
    },
    TlbInvalidateAddr(Operand),
    AtomicStore {
        place: MirPlace,
        kind: AtomicKind,
        value: Operand,
        order: AtomicOrder,
    },
    Asm(MirAsm),
    CallVoid {
        callee: String,
        args: Vec<Operand>,
    },
    CallSret {
        callee: String,
        dst: MirPlace,
        args: Vec<Operand>,
        ret_ty: Ty,
    },
    IndirectCallVoid {
        callee: Operand,
        args: Vec<Operand>,
    },
}

#[derive(Debug, Clone)]
pub enum Terminator {
    Goto(BlockId),
    Branch {
        cond: Operand,
        then_bb: BlockId,
        else_bb: BlockId,
    },
    Switch {
        value: Operand,
        targets: Vec<(u128, BlockId)>,
        otherwise: BlockId,
    },
    Return(Option<Operand>),
    Unreachable,
}

fn lower_const_value(
    cv: &ConstValue,
    checked: &CheckedProgram,
    rodata: &mut Vec<Vec<u8>>,
) -> MirConst {
    if cv.is_zero() {
        return MirConst::Zero;
    }
    match cv {
        ConstValue::Zero => MirConst::Zero,
        ConstValue::Int(v, ty) => MirConst::Int(*v, ty.clone()),
        ConstValue::Float(v, ty) => MirConst::Float(*v, ty.clone()),
        ConstValue::Bool(b) => MirConst::Bool(*b),
        ConstValue::Str(bytes) => {
            let id = rodata.len();
            let len = bytes.len();
            rodata.push(bytes.clone());
            MirConst::Str { id, len }
        }
        ConstValue::FnPtr(fid) => MirConst::FnPtr(checked.fn_sigs[*fid].link_name.clone()),
        ConstValue::Struct { struct_idx, fields } => MirConst::Struct {
            struct_idx: *struct_idx,
            fields: fields
                .iter()
                .map(|f| lower_const_value(f, checked, rodata))
                .collect(),
        },
        ConstValue::Array { elem_ty, elems } => MirConst::Array {
            elem_ty: elem_ty.clone(),
            elems: elems
                .iter()
                .map(|e| lower_const_value(e, checked, rodata))
                .collect(),
        },
        ConstValue::ArrayRepeat {
            elem_ty,
            value,
            len,
        } => MirConst::ArrayRepeat {
            elem_ty: elem_ty.clone(),
            value: Box::new(lower_const_value(value, checked, rodata)),
            len: *len,
        },
    }
}

pub fn lower(ast: &Ast, checked: &CheckedProgram, interner: &Interner) -> MirProgram {
    let mut rodata = Vec::new();
    let mut functions = Vec::new();
    let mut extern_fns = Vec::new();

    let word_bytes = (checked.ptr_bits / 8) as u64;
    let mut statics: Vec<MirStatic> = checked
        .statics
        .iter()
        .map(|s| {
            // Word-align non-extern, non-custom-section byte/narrow arrays >= word_bytes
            // so both direct and pointer-based word-width copies take the aligned fast path.
            let mut align = s.align;
            if !s.is_extern
                && s.section.is_none()
                && let Ty::Array { elem, len } = &s.ty
                && let Some(eb) = narrow_scalar_bytes(elem, word_bytes)
                && len.saturating_mul(eb) >= word_bytes
            {
                align = Some(align.unwrap_or(1).max(word_bytes));
            }
            MirStatic {
                name: s.link_name.clone(),
                is_extern: s.is_extern,
                is_internal: false,
                mutable: s.mutable,
                ty: s.ty.clone(),
                init: s
                    .init
                    .as_ref()
                    .map(|cv| lower_const_value(cv, checked, &mut rodata)),
                section: s.section.clone(),
                align,
            }
        })
        .collect();

    for (item_idx, item) in ast.items.iter().enumerate() {
        match item {
            Item::Fn(f) => {
                let Some(&fn_id) = checked.item_fn_ids.get(&item_idx) else {
                    continue;
                };
                let sig = &checked.fn_sigs[fn_id];
                if f.is_extern {
                    extern_fns.push(MirExternFn {
                        name: sig.link_name.clone(),
                        params: sig.params.iter().map(|(_, t)| t.clone()).collect(),
                        ret_ty: sig.ret_ty.clone(),
                    });
                    continue;
                }
                let builder = FnBuilder::new(
                    ast,
                    checked,
                    interner,
                    &mut rodata,
                    &mut statics,
                    f,
                    sig,
                    fn_id,
                );
                let func = builder.build();
                functions.push(func);
            }
            Item::Impl(imp) => {
                for (m_idx, f) in imp.methods.iter().enumerate() {
                    if let Some(&fn_id) = checked.item_impl_fn_ids.get(&(item_idx, m_idx)) {
                        let sig = &checked.fn_sigs[fn_id];
                        let builder = FnBuilder::new(
                            ast,
                            checked,
                            interner,
                            &mut rodata,
                            &mut statics,
                            f,
                            sig,
                            fn_id,
                        );
                        let func = builder.build();
                        functions.push(func);
                    }
                }
            }
            _ => {}
        }
    }

    let mut seen_struct_names: HashMap<String, usize> = HashMap::new();
    let structs: Vec<MirStruct> = checked
        .structs
        .iter()
        .map(|s| {
            let base = s
                .mono_name
                .clone()
                .unwrap_or_else(|| interner.resolve(s.name).to_owned());
            let count = seen_struct_names.entry(base.clone()).or_insert(0);
            let unique_name = if *count == 0 {
                base
            } else {
                format!("{base}_{count}")
            };
            *count += 1;
            MirStruct {
                name: unique_name,
                packed: s.packed,
                transparent: s.transparent,
                endian: s.endian,
                align: s.align,
                tail_pad: s.tail_pad,
                fields: s.fields.iter().map(|(_, t)| t.clone()).collect(),
            }
        })
        .collect();
    let mut seen_enum_names: HashMap<String, usize> = HashMap::new();
    let enums: Vec<MirEnum> = checked
        .enums
        .iter()
        .map(|e| {
            let base = e
                .mono_name
                .clone()
                .unwrap_or_else(|| interner.resolve(e.name).to_owned());
            let count = seen_enum_names.entry(base.clone()).or_insert(0);
            let unique_name = if *count == 0 {
                base
            } else {
                format!("{base}_{count}")
            };
            *count += 1;
            MirEnum {
                name: unique_name,
                backing_ty: e.backing_ty.clone(),
                is_tagged: e.is_tagged,
                payload_size: e.payload_size,
                payload_align: e.payload_align,
            }
        })
        .collect();

    let extern_symbols: Vec<String> = checked
        .extern_symbols
        .iter()
        .map(|es| es.link_name.clone())
        .collect();
    let entry_fn = checked
        .entry_fn
        .map(|fid| checked.fn_sigs[fid].link_name.clone());
    let address_taken_fns: Vec<String> = checked
        .address_taken_fns
        .iter()
        .map(|&fid| checked.fn_sigs[fid].link_name.clone())
        .collect();
    let indirect_call_targets: HashMap<String, Vec<String>> = checked
        .indirect_call_targets
        .iter()
        .map(|(&caller, targets)| {
            (
                checked.fn_sigs[caller].link_name.clone(),
                targets
                    .iter()
                    .map(|&t| checked.fn_sigs[t].link_name.clone())
                    .collect(),
            )
        })
        .collect();
    let indirect_stack_caps: HashMap<String, Vec<u64>> = checked
        .indirect_stack_caps
        .iter()
        .map(|(&caller, caps)| (checked.fn_sigs[caller].link_name.clone(), caps.clone()))
        .collect();
    let fn_ptr_stack_caps: Vec<(String, u64)> = checked
        .fn_ptr_stack_caps
        .iter()
        .map(|&(fid, cap, _)| (checked.fn_sigs[fid].link_name.clone(), cap))
        .collect();
    MirProgram {
        structs,
        enums,
        statics,
        extern_symbols,
        extern_fns,
        rodata,
        functions,
        entry_fn,
        address_taken_fns,
        indirect_call_targets,
        indirect_stack_caps,
        fn_ptr_stack_caps,
        has_fpu: checked.has_fpu,
    }
}

struct LoopCtx {
    break_bb: BlockId,
    continue_bb: BlockId,
    action_depth: usize,
}

#[derive(Clone)]
enum ScopeAction {
    CriticalExit(LocalId),
    Defer(Vec<StmtId>),
}

#[derive(Clone)]
enum LocalBinding {
    Local(LocalId, Ty),
    ConstStatic(usize, Ty),
    SretPtr(LocalId, Ty),
}

struct FnBuilder<'a> {
    ast: &'a Ast,
    checked: &'a CheckedProgram,
    interner: &'a Interner,
    ptr_bits: u8,
    rodata: &'a mut Vec<Vec<u8>>,
    statics: &'a mut Vec<MirStatic>,
    decl: &'a FnDecl,
    name: String,
    ret_ty: Ty,
    meta: FnEffects,
    sret_param: Option<LocalId>,
    nrvo_let: Option<(StmtId, SymbolId)>,
    params: Vec<(LocalId, Ty)>,
    locals: Vec<MirLocal>,
    blocks: Vec<BasicBlock>,
    cur_bb: BlockId,
    cur_terminated: bool,
    scopes: Vec<HashMap<SymbolId, LocalBinding>>,
    loops: Vec<LoopCtx>,
    scope_actions: Vec<ScopeAction>,
    cur_span: Span,
}

impl<'a> FnBuilder<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        ast: &'a Ast,
        checked: &'a CheckedProgram,
        interner: &'a Interner,
        rodata: &'a mut Vec<Vec<u8>>,
        statics: &'a mut Vec<MirStatic>,
        decl: &'a FnDecl,
        sig: &crate::sema::FnSig,
        fn_id: usize,
    ) -> Self {
        let mut builder = Self {
            ast,
            checked,
            interner,
            ptr_bits: checked.ptr_bits,
            rodata,
            statics,
            decl,
            name: sig.link_name.clone(),
            ret_ty: sig.ret_ty.clone(),
            meta: sig.meta.clone(),
            sret_param: None,
            nrvo_let: None,
            params: Vec::new(),
            locals: Vec::new(),
            blocks: Vec::new(),
            cur_bb: BlockId(0),
            cur_terminated: false,
            scopes: vec![HashMap::new()],
            loops: Vec::new(),
            scope_actions: Vec::new(),
            cur_span: decl.span,
        };
        let entry = builder.new_block();
        builder.cur_bb = entry;
        if fn_sig_uses_sret(fn_id, checked) {
            let sret_ptr_ty = Ty::Ptr {
                mutable: true,
                volatile: false,
                elem: Box::new(sig.ret_ty.clone()),
            };
            let sret_lid = builder.alloc_local(sret_ptr_ty);
            builder.sret_param = Some(sret_lid);
            builder.nrvo_let = find_nrvo_let(ast, checked, decl, &sig.ret_ty);
        }
        for (p_sym, p_ty) in &sig.params {
            let lid = builder.alloc_local(p_ty.clone());
            builder.params.push((lid, p_ty.clone()));
            builder
                .scopes
                .last_mut()
                .unwrap()
                .insert(*p_sym, LocalBinding::Local(lid, p_ty.clone()));
        }
        builder
    }

    fn fn_uses_sret(&self, fn_id: usize) -> bool {
        fn_sig_uses_sret(fn_id, self.checked)
    }

    fn sret_dst_place(&self) -> Option<MirPlace> {
        let lid = self.sret_param?;
        let ptr_ty = Ty::Ptr {
            mutable: true,
            volatile: false,
            elem: Box::new(self.ret_ty.clone()),
        };
        Some(MirPlace {
            base: MirPlaceBase::Ptr(Operand::Local(lid, ptr_ty)),
            projs: Vec::new(),
            ty: self.ret_ty.clone(),
            volatile: false,
        })
    }

    fn place_is_packed(&self, place: &MirPlace) -> bool {
        place.projs.iter().any(|p| {
            matches!(
                p,
                MirProj::Field { struct_idx, .. } if self.checked.structs[*struct_idx].packed
            )
        })
    }

    fn can_sret_direct(&self, dst: &MirPlace, dst_fresh: bool) -> bool {
        dst_fresh && !dst.volatile && !self.place_is_packed(dst)
    }

    fn alloc_local(&mut self, ty: Ty) -> LocalId {
        let id = LocalId(self.locals.len() as u32);
        self.locals.push(MirLocal {
            id,
            ty,
            min_align: 1,
        });
        id
    }

    fn ensure_place_word_aligned(&mut self, place: &MirPlace, word_bytes: u64) -> bool {
        if place.volatile {
            return false;
        }
        // Walk field/array projections to verify offset % word_bytes == 0 (rejecting @packed structs).
        let mut proj_off = 0u64;
        for proj in &place.projs {
            match proj {
                MirProj::Field {
                    struct_idx,
                    field_idx,
                    ..
                } => {
                    let Some(fo) =
                        checked_struct_field_offset(*struct_idx, *field_idx, self.checked)
                    else {
                        return false;
                    };
                    let Some(next) = proj_off.checked_add(fo) else {
                        return false;
                    };
                    proj_off = next;
                }
                MirProj::ArrayIndex { elem_ty, index, .. } => {
                    let elem_sz = checked_ty_size(elem_ty, self.checked);
                    if elem_sz == 0 || elem_sz.is_multiple_of(word_bytes) {
                        continue;
                    }
                    if let Operand::IntConst(iv, _) = index
                        && let Ok(iu) = u64::try_from(*iv)
                        && let Some(delta) = iu.checked_mul(elem_sz)
                        && let Some(next) = proj_off.checked_add(delta)
                    {
                        proj_off = next;
                    } else {
                        return false;
                    }
                }
                MirProj::PtrIndex { .. }
                | MirProj::TaggedTag { .. }
                | MirProj::TaggedPayload { .. } => return false,
            }
        }
        if !proj_off.is_multiple_of(word_bytes) {
            return false;
        }
        match place.base {
            MirPlaceBase::Local(lid) => {
                let loc = &mut self.locals[lid.0 as usize];
                loc.min_align = loc.min_align.max(word_bytes);
                true
            }
            MirPlaceBase::Static(sid) => {
                let st = &mut self.statics[sid];
                if st.is_extern || st.section.is_some() {
                    return false;
                }
                st.align = Some(st.align.unwrap_or(1).max(word_bytes));
                true
            }
            MirPlaceBase::Ptr(_) => false,
        }
    }

    fn splat_scalar_to_word(
        &mut self,
        val_op: &Operand,
        elem_ty: &Ty,
        elem_bytes: u64,
        word_ty: &Ty,
        word_bytes: u64,
    ) -> Operand {
        match val_op {
            Operand::BoolConst(false) => return Operand::IntConst(0, word_ty.clone()),
            Operand::BoolConst(true) => {
                return Operand::IntConst(splat_const_word(1, 1, word_bytes), word_ty.clone());
            }
            Operand::IntConst(v, _) => {
                return Operand::IntConst(
                    splat_const_word(*v, elem_bytes, word_bytes),
                    word_ty.clone(),
                );
            }
            _ => {}
        }
        // Zero-extend dynamic narrow scalar (never sign-extend signed types) then replicate across word lanes.
        let unsigned_elem = match elem_ty {
            Ty::I8 => Ty::U8,
            Ty::I16 => Ty::U16,
            Ty::I32 => Ty::U32,
            other => other.clone(),
        };
        let u_op = if unsigned_elem != *elem_ty {
            let ul = self.alloc_local(unsigned_elem.clone());
            self.push_stmt(MirStmt::Assign(
                ul,
                Rvalue::Cast {
                    operand: val_op.clone(),
                    from: elem_ty.clone(),
                    to: unsigned_elem.clone(),
                },
            ));
            Operand::Local(ul, unsigned_elem.clone())
        } else {
            val_op.clone()
        };
        let widened = self.alloc_local(word_ty.clone());
        self.push_stmt(MirStmt::Assign(
            widened,
            Rvalue::Cast {
                operand: u_op,
                from: unsigned_elem,
                to: word_ty.clone(),
            },
        ));
        let mul_const = splat_const_word(1, elem_bytes, word_bytes);
        let splatted = self.alloc_local(word_ty.clone());
        self.push_stmt(MirStmt::Assign(
            splatted,
            Rvalue::Binary {
                op: BinaryOp::WrapMul,
                lhs: Operand::Local(widened, word_ty.clone()),
                rhs: Operand::IntConst(mul_const, word_ty.clone()),
                ty: word_ty.clone(),
            },
        ));
        Operand::Local(splatted, word_ty.clone())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_word_array_copy(
        &mut self,
        dst: &MirPlace,
        src: &MirPlace,
        elem: &Ty,
        len: u64,
        word_ty: &Ty,
        word_count: u64,
        elems_per_word: u64,
    ) {
        let dst_ptr_ty = Ty::Ptr {
            mutable: true,
            volatile: false,
            elem: Box::new(word_ty.clone()),
        };
        let src_ptr_ty = Ty::Ptr {
            mutable: false,
            volatile: false,
            elem: Box::new(word_ty.clone()),
        };
        let dst_base = self.alloc_local(dst_ptr_ty.clone());
        self.push_stmt(MirStmt::Assign(dst_base, Rvalue::AddrOf(dst.clone())));
        let src_base = self.alloc_local(src_ptr_ty.clone());
        self.push_stmt(MirStmt::Assign(src_base, Rvalue::AddrOf(src.clone())));

        if word_count <= 4 {
            for wi in 0..word_count {
                let sptr = self.alloc_local(src_ptr_ty.clone());
                self.push_stmt(MirStmt::Assign(
                    sptr,
                    Rvalue::PtrAdd {
                        ptr: Operand::Local(src_base, src_ptr_ty.clone()),
                        index: Operand::IntConst(wi as u128, Ty::Usize),
                        elem_ty: word_ty.clone(),
                    },
                ));
                let wtmp = self.alloc_local(word_ty.clone());
                self.push_stmt(MirStmt::Assign(
                    wtmp,
                    Rvalue::PlaceRead(MirPlace {
                        base: MirPlaceBase::Ptr(Operand::Local(sptr, src_ptr_ty.clone())),
                        projs: Vec::new(),
                        ty: word_ty.clone(),
                        volatile: false,
                    }),
                ));
                let dptr = self.alloc_local(dst_ptr_ty.clone());
                self.push_stmt(MirStmt::Assign(
                    dptr,
                    Rvalue::PtrAdd {
                        ptr: Operand::Local(dst_base, dst_ptr_ty.clone()),
                        index: Operand::IntConst(wi as u128, Ty::Usize),
                        elem_ty: word_ty.clone(),
                    },
                ));
                self.push_stmt(MirStmt::PlaceAssign {
                    place: MirPlace {
                        base: MirPlaceBase::Ptr(Operand::Local(dptr, dst_ptr_ty.clone())),
                        projs: Vec::new(),
                        ty: word_ty.clone(),
                        volatile: false,
                    },
                    value: Operand::Local(wtmp, word_ty.clone()),
                });
            }
        } else {
            let idx_local = self.alloc_local(Ty::Usize);
            self.push_stmt(MirStmt::Assign(
                idx_local,
                Rvalue::Use(Operand::IntConst(0, Ty::Usize)),
            ));
            let hdr_bb = self.new_block();
            let body_bb = self.new_block();
            let done_bb = self.new_block();
            self.terminate(Terminator::Goto(hdr_bb));

            self.switch_to(hdr_bb);
            let cmp = self.alloc_local(Ty::Bool);
            self.push_stmt(MirStmt::Assign(
                cmp,
                Rvalue::Binary {
                    op: BinaryOp::Lt,
                    lhs: Operand::Local(idx_local, Ty::Usize),
                    rhs: Operand::IntConst(word_count as u128, Ty::Usize),
                    ty: Ty::Bool,
                },
            ));
            self.terminate(Terminator::Branch {
                cond: Operand::Local(cmp, Ty::Bool),
                then_bb: body_bb,
                else_bb: done_bb,
            });

            self.switch_to(body_bb);
            let sptr = self.alloc_local(src_ptr_ty.clone());
            self.push_stmt(MirStmt::Assign(
                sptr,
                Rvalue::PtrAdd {
                    ptr: Operand::Local(src_base, src_ptr_ty.clone()),
                    index: Operand::Local(idx_local, Ty::Usize),
                    elem_ty: word_ty.clone(),
                },
            ));
            let wtmp = self.alloc_local(word_ty.clone());
            self.push_stmt(MirStmt::Assign(
                wtmp,
                Rvalue::PlaceRead(MirPlace {
                    base: MirPlaceBase::Ptr(Operand::Local(sptr, src_ptr_ty)),
                    projs: Vec::new(),
                    ty: word_ty.clone(),
                    volatile: false,
                }),
            ));
            let dptr = self.alloc_local(dst_ptr_ty.clone());
            self.push_stmt(MirStmt::Assign(
                dptr,
                Rvalue::PtrAdd {
                    ptr: Operand::Local(dst_base, dst_ptr_ty.clone()),
                    index: Operand::Local(idx_local, Ty::Usize),
                    elem_ty: word_ty.clone(),
                },
            ));
            self.push_stmt(MirStmt::PlaceAssign {
                place: MirPlace {
                    base: MirPlaceBase::Ptr(Operand::Local(dptr, dst_ptr_ty)),
                    projs: Vec::new(),
                    ty: word_ty.clone(),
                    volatile: false,
                },
                value: Operand::Local(wtmp, word_ty.clone()),
            });
            let next_idx = self.alloc_local(Ty::Usize);
            self.push_stmt(MirStmt::Assign(
                next_idx,
                Rvalue::Binary {
                    op: BinaryOp::WrapAdd,
                    lhs: Operand::Local(idx_local, Ty::Usize),
                    rhs: Operand::IntConst(1, Ty::Usize),
                    ty: Ty::Usize,
                },
            ));
            self.push_stmt(MirStmt::Assign(
                idx_local,
                Rvalue::Use(Operand::Local(next_idx, Ty::Usize)),
            ));
            self.terminate(Terminator::Goto(hdr_bb));

            self.switch_to(done_bb);
        }

        // Scalar tail for remaining `len % elems_per_word` elements (at most 7).
        for ti in (word_count * elems_per_word)..len {
            let mut d_elem = dst.clone();
            d_elem.projs.push(MirProj::ArrayIndex {
                elem_ty: elem.clone(),
                len,
                index: Operand::IntConst(ti as u128, Ty::Usize),
            });
            d_elem.ty = elem.clone();
            let mut s_elem = src.clone();
            s_elem.projs.push(MirProj::ArrayIndex {
                elem_ty: elem.clone(),
                len,
                index: Operand::IntConst(ti as u128, Ty::Usize),
            });
            s_elem.ty = elem.clone();
            let tmp = self.alloc_local(elem.clone());
            self.push_stmt(MirStmt::Assign(tmp, Rvalue::PlaceRead(s_elem)));
            self.push_stmt(MirStmt::PlaceAssign {
                place: d_elem,
                value: Operand::Local(tmp, elem.clone()),
            });
        }
    }

    fn emit_scalar_array_copy(&mut self, dst: &MirPlace, src: &MirPlace, elem: &Ty, len: u64) {
        let idx_local = self.alloc_local(Ty::Usize);
        self.push_stmt(MirStmt::Assign(
            idx_local,
            Rvalue::Use(Operand::IntConst(0, Ty::Usize)),
        ));
        let hdr_bb = self.new_block();
        let body_bb = self.new_block();
        let done_bb = self.new_block();
        self.terminate(Terminator::Goto(hdr_bb));

        self.switch_to(hdr_bb);
        let cmp = self.alloc_local(Ty::Bool);
        self.push_stmt(MirStmt::Assign(
            cmp,
            Rvalue::Binary {
                op: BinaryOp::Lt,
                lhs: Operand::Local(idx_local, Ty::Usize),
                rhs: Operand::IntConst(len as u128, Ty::Usize),
                ty: Ty::Bool,
            },
        ));
        self.terminate(Terminator::Branch {
            cond: Operand::Local(cmp, Ty::Bool),
            then_bb: body_bb,
            else_bb: done_bb,
        });

        self.switch_to(body_bb);
        let mut d_elem = dst.clone();
        d_elem.projs.push(MirProj::ArrayIndex {
            elem_ty: elem.clone(),
            len,
            index: Operand::Local(idx_local, Ty::Usize),
        });
        d_elem.ty = elem.clone();
        let mut s_elem = src.clone();
        s_elem.projs.push(MirProj::ArrayIndex {
            elem_ty: elem.clone(),
            len,
            index: Operand::Local(idx_local, Ty::Usize),
        });
        s_elem.ty = elem.clone();
        self.lower_copy_place_to_place(d_elem, s_elem, elem);

        let next_idx = self.alloc_local(Ty::Usize);
        self.push_stmt(MirStmt::Assign(
            next_idx,
            Rvalue::Binary {
                op: BinaryOp::WrapAdd,
                lhs: Operand::Local(idx_local, Ty::Usize),
                rhs: Operand::IntConst(1, Ty::Usize),
                ty: Ty::Usize,
            },
        ));
        self.push_stmt(MirStmt::Assign(
            idx_local,
            Rvalue::Use(Operand::Local(next_idx, Ty::Usize)),
        ));
        self.terminate(Terminator::Goto(hdr_bb));

        self.switch_to(done_bb);
    }

    fn new_block(&mut self) -> BlockId {
        let id = BlockId(self.blocks.len() as u32);
        self.blocks.push(BasicBlock {
            id,
            stmts: Vec::new(),
            stmt_spans: Vec::new(),
            term: Terminator::Unreachable,
        });
        id
    }

    fn switch_to(&mut self, bb: BlockId) {
        self.cur_bb = bb;
        self.cur_terminated = false;
    }

    fn push_stmt(&mut self, stmt: MirStmt) {
        if !self.cur_terminated {
            let bb = &mut self.blocks[self.cur_bb.0 as usize];
            bb.stmts.push(stmt);
            bb.stmt_spans.push(self.cur_span);
        }
    }

    fn terminate(&mut self, term: Terminator) {
        if !self.cur_terminated {
            self.blocks[self.cur_bb.0 as usize].term = term;
            self.cur_terminated = true;
        }
    }

    fn lookup_binding(&self, sym: SymbolId) -> LocalBinding {
        for scope in self.scopes.iter().rev() {
            if let Some(v) = scope.get(&sym) {
                return v.clone();
            }
        }
        panic!("unresolved variable '{}'", self.interner.resolve(sym))
    }

    fn try_eval_const_mir(&mut self, id: ExprId, expected_ty: &Ty) -> Option<MirConst> {
        match &self.checked.expr_res[id.0 as usize] {
            ExprResolution::ConstInt(v) => return Some(MirConst::Int(*v, expected_ty.clone())),
            ExprResolution::EnumVariant { value, .. } => {
                return Some(MirConst::Int(*value, expected_ty.clone()));
            }
            _ => {}
        }
        match &self.ast.expr(id).kind {
            ExprKind::IntLit(v) => Some(MirConst::Int(*v, expected_ty.clone())),
            ExprKind::FloatLit(v) => Some(MirConst::Float(*v, expected_ty.clone())),
            ExprKind::BoolLit(b) => Some(MirConst::Bool(*b)),
            ExprKind::ArrayLit(elems) => {
                let Ty::Array { elem, .. } = expected_ty else {
                    return None;
                };
                let mut out = Vec::with_capacity(elems.len());
                for &e in elems {
                    out.push(self.try_eval_const_mir(e, elem)?);
                }
                Some(MirConst::Array {
                    elem_ty: (**elem).clone(),
                    elems: out,
                })
            }
            _ => None,
        }
    }

    fn build(mut self) -> MirFunction {
        self.lower_stmts(&self.decl.body);
        if !self.cur_terminated {
            self.run_scope_actions_from(0);
        }
        if !self.cur_terminated {
            if self.ret_ty == Ty::Unit {
                self.terminate(Terminator::Return(None));
            } else {
                self.terminate(Terminator::Unreachable);
            }
        }
        MirFunction {
            name: self.name,
            span: self.decl.span,
            sret_param: self.sret_param,
            params: self.params,
            ret_ty: self.ret_ty,
            meta: self.meta,
            locals: self.locals,
            blocks: self.blocks,
        }
    }

    /// Executes active `ScopeAction`s from the top of the stack down to `mark` (LIFO),
    /// without mutating `self.scope_actions` (safe for early exit in one CFG branch).
    fn run_scope_actions_from(&mut self, mark: usize) {
        let actions: Vec<ScopeAction> = self.scope_actions[mark..].iter().rev().cloned().collect();
        for act in actions {
            if self.cur_terminated {
                break;
            }
            match act {
                ScopeAction::CriticalExit(saved) => {
                    self.push_stmt(MirStmt::CriticalExit { saved });
                }
                ScopeAction::Defer(body) => {
                    self.lower_block_scoped(&body);
                }
            }
        }
    }

    fn lower_block_scoped(&mut self, stmts: &[StmtId]) {
        let mark = self.scope_actions.len();
        self.scopes.push(HashMap::new());
        self.lower_stmts(stmts);
        if !self.cur_terminated {
            self.run_scope_actions_from(mark);
        }
        self.scope_actions.truncate(mark);
        self.scopes.pop();
    }

    fn lower_stmts(&mut self, stmts: &[StmtId]) {
        for &stmt_id in stmts {
            if self.cur_terminated {
                break;
            }
            self.lower_stmt(stmt_id);
        }
    }

    fn lower_stmt(&mut self, stmt_id: StmtId) {
        self.cur_span = self.ast.stmt(stmt_id).span;
        match &self.ast.stmt(stmt_id).kind {
            StmtKind::Let {
                mutable,
                name,
                init,
                ..
            } => {
                // Safe NRVO: construct the single returned local directly into the caller's `sret` slot.
                let init_ty = self.resolved_expr_ty(*init);
                if self.nrvo_let == Some((stmt_id, *name))
                    && let Some(sret_lid) = self.sret_param
                    && let Some(sret_dst) = self.sret_dst_place()
                {
                    self.lower_expr_into_place_with_freshness(sret_dst, *init, true);
                    self.scopes
                        .last_mut()
                        .unwrap()
                        .insert(*name, LocalBinding::SretPtr(sret_lid, init_ty));
                    return;
                }
                // Promote immutable constant array literals directly into `.rodata` (zero stack + zero init loop).
                if !*mutable
                    && matches!(init_ty, Ty::Array { .. })
                    && matches!(self.ast.expr(*init).kind, ExprKind::ArrayLit(_))
                    && let Some(mc) = self.try_eval_const_mir(*init, &init_ty)
                {
                    let sid = self.statics.len();
                    self.statics.push(MirStatic {
                        name: format!(".ro.const.{sid}"),
                        is_extern: false,
                        is_internal: true,
                        mutable: false,
                        ty: init_ty.clone(),
                        init: Some(mc),
                        section: None,
                        align: None,
                    });
                    self.scopes
                        .last_mut()
                        .unwrap()
                        .insert(*name, LocalBinding::ConstStatic(sid, init_ty));
                    return;
                }
                // In-place aggregate initialization prevents large SSA values / stealth memcpy.
                let lid = self.alloc_local(init_ty.clone());
                let dst_place = MirPlace {
                    base: MirPlaceBase::Local(lid),
                    projs: Vec::new(),
                    ty: init_ty.clone(),
                    volatile: false,
                };
                self.lower_expr_into_place_with_freshness(dst_place, *init, true);
                self.scopes
                    .last_mut()
                    .unwrap()
                    .insert(*name, LocalBinding::Local(lid, init_ty));
            }
            StmtKind::LetDestructure { init, .. } => {
                let Some(destr) = self.checked.struct_destructures.get(&stmt_id).cloned() else {
                    return;
                };
                let init_ty = self.resolved_expr_ty(*init);
                let tmp_lid = self.alloc_local(init_ty.clone());
                let tmp_place = MirPlace {
                    base: MirPlaceBase::Local(tmp_lid),
                    projs: Vec::new(),
                    ty: init_ty,
                    volatile: false,
                };
                self.lower_expr_into_place_with_freshness(tmp_place.clone(), *init, true);
                for f in &destr.fields {
                    let Some((bname, _)) = f.binding else {
                        continue;
                    };
                    let mut src_field = tmp_place.clone();
                    src_field.projs.push(MirProj::Field {
                        struct_idx: destr.struct_idx,
                        field_idx: f.field_idx,
                        field_ty: f.field_ty.clone(),
                    });
                    src_field.ty = f.field_ty.clone();
                    let flid = self.alloc_local(f.field_ty.clone());
                    let dst_field = MirPlace {
                        base: MirPlaceBase::Local(flid),
                        projs: Vec::new(),
                        ty: f.field_ty.clone(),
                        volatile: false,
                    };
                    self.lower_copy_place_to_place(dst_field, src_field, &f.field_ty);
                    self.scopes
                        .last_mut()
                        .unwrap()
                        .insert(bname, LocalBinding::Local(flid, f.field_ty.clone()));
                }
            }
            StmtKind::Assign { op, value, .. } => {
                let Some(target) = self.checked.assign_targets.get(&stmt_id).cloned() else {
                    return;
                };
                match target {
                    AssignTarget::Place(rp) => {
                        let dst_place = self.lower_resolved_place(&rp);
                        if *op == AssignOp::Assign {
                            self.lower_expr_into_place_with_freshness(dst_place, *value, false);
                        } else {
                            let rhs = self.lower_expr(*value);
                            let ty = dst_place.ty.clone();
                            let cur = self.alloc_local(ty.clone());
                            self.push_stmt(MirStmt::Assign(
                                cur,
                                Rvalue::PlaceRead(dst_place.clone()),
                            ));
                            let res = self.lower_binary_op(
                                assign_to_bin(*op),
                                Operand::Local(cur, ty.clone()),
                                rhs,
                                ty,
                            );
                            self.push_stmt(MirStmt::PlaceAssign {
                                place: dst_place,
                                value: res,
                            });
                        }
                    }
                    AssignTarget::MmioReg { loc, width } => {
                        let addr = self.lower_mmio_location(&loc);
                        let rhs = self.lower_expr(*value);
                        let final_val = if *op == AssignOp::Assign {
                            rhs
                        } else {
                            let reg_ty = Ty::from_reg_width(width);
                            let cur = self.alloc_local(reg_ty.clone());
                            self.push_stmt(MirStmt::Assign(
                                cur,
                                Rvalue::MmioRead {
                                    addr: addr.clone(),
                                    width,
                                },
                            ));
                            self.lower_binary_op(
                                assign_to_bin(*op),
                                Operand::Local(cur, reg_ty.clone()),
                                rhs,
                                reg_ty,
                            )
                        };
                        self.push_stmt(MirStmt::MmioWrite {
                            addr,
                            width,
                            value: final_val,
                        });
                    }
                    AssignTarget::MmioBitfield {
                        loc,
                        width,
                        access,
                        lo,
                        hi,
                        is_single_bit,
                    } => {
                        let addr = self.lower_mmio_location(&loc);
                        let rhs = self.lower_expr(*value);
                        match access {
                            MmioAccess::Rw => {
                                self.push_stmt(MirStmt::MmioBitfieldWriteRw {
                                    addr,
                                    width,
                                    lo,
                                    hi,
                                    is_single_bit,
                                    value: rhs,
                                });
                            }
                            MmioAccess::W1c => {
                                self.push_stmt(MirStmt::MmioBitfieldWriteW1c {
                                    addr,
                                    width,
                                    lo,
                                    hi,
                                    is_single_bit,
                                    value: rhs,
                                });
                            }
                            MmioAccess::Ro | MmioAccess::Wo => unreachable!(),
                        }
                    }
                    AssignTarget::StructBitfield {
                        place,
                        width,
                        lo,
                        hi,
                        is_single_bit,
                    } => {
                        let mp = self.lower_resolved_place(&place);
                        let reg_ty = Ty::from_reg_width(width);
                        let raw_val = self.lower_expr(*value);
                        let val_w = if is_single_bit {
                            let c = self.alloc_local(reg_ty.clone());
                            self.push_stmt(MirStmt::Assign(
                                c,
                                Rvalue::Cast {
                                    operand: raw_val,
                                    from: Ty::Bool,
                                    to: reg_ty.clone(),
                                },
                            ));
                            Operand::Local(c, reg_ty.clone())
                        } else {
                            raw_val
                        };
                        let bf_bits = (hi - lo) as u32 + 1;
                        let fmask: u128 = if bf_bits >= 64 {
                            u64::MAX as u128
                        } else {
                            (1u128 << bf_bits) - 1
                        };
                        let wmask: u128 = if width.bits() == 64 {
                            u64::MAX as u128
                        } else {
                            (1u128 << width.bits()) - 1
                        };
                        let clear_mask = wmask & !(fmask << lo);
                        let cur = self.alloc_local(reg_ty.clone());
                        self.push_stmt(MirStmt::Assign(cur, Rvalue::PlaceRead(mp.clone())));
                        let cleared = self.alloc_local(reg_ty.clone());
                        self.push_stmt(MirStmt::Assign(
                            cleared,
                            Rvalue::Binary {
                                op: BinaryOp::BitAnd,
                                lhs: Operand::Local(cur, reg_ty.clone()),
                                rhs: Operand::IntConst(clear_mask, reg_ty.clone()),
                                ty: reg_ty.clone(),
                            },
                        ));
                        let masked = self.alloc_local(reg_ty.clone());
                        self.push_stmt(MirStmt::Assign(
                            masked,
                            Rvalue::Binary {
                                op: BinaryOp::BitAnd,
                                lhs: val_w,
                                rhs: Operand::IntConst(fmask, reg_ty.clone()),
                                ty: reg_ty.clone(),
                            },
                        ));
                        let shifted = self.alloc_local(reg_ty.clone());
                        self.push_stmt(MirStmt::Assign(
                            shifted,
                            Rvalue::Binary {
                                op: BinaryOp::Shl,
                                lhs: Operand::Local(masked, reg_ty.clone()),
                                rhs: Operand::IntConst(lo as u128, reg_ty.clone()),
                                ty: reg_ty.clone(),
                            },
                        ));
                        let updated = self.alloc_local(reg_ty.clone());
                        self.push_stmt(MirStmt::Assign(
                            updated,
                            Rvalue::Binary {
                                op: BinaryOp::BitOr,
                                lhs: Operand::Local(cleared, reg_ty.clone()),
                                rhs: Operand::Local(shifted, reg_ty.clone()),
                                ty: reg_ty.clone(),
                            },
                        ));
                        self.push_stmt(MirStmt::PlaceAssign {
                            place: mp,
                            value: Operand::Local(updated, reg_ty),
                        });
                    }
                }
            }
            StmtKind::Expr(e) => {
                if !matches!(
                    self.checked.expr_res[e.0 as usize],
                    ExprResolution::AtomicOp { .. }
                        | ExprResolution::Assert
                        | ExprResolution::AssertEq
                        | ExprResolution::BitIntrinsic(_)
                        | ExprResolution::RotIntrinsic(_)
                        | ExprResolution::Barrier(_)
                        | ExprResolution::CacheOp(_)
                        | ExprResolution::TlbInvalidateAddr
                        | ExprResolution::ImplMethodCall { .. }
                        | ExprResolution::TaggedEnumInit { .. }
                        | ExprResolution::MaybeUninitMethod { .. }
                        | ExprResolution::MaybeUninitUninit(_)
                        | ExprResolution::MaybeUninitZeroed(_)
                        | ExprResolution::TryOp { .. }
                        | ExprResolution::FnValue(_)
                        | ExprResolution::IndirectCall { .. }
                ) && let ExprKind::Call { args, .. }
                | ExprKind::NsCall { args, .. }
                | ExprKind::PathCall { args, .. } = &self.ast.expr(*e).kind
                {
                    let fn_id = self.checked.call_targets[e];
                    let sig = &self.checked.fn_sigs[fn_id];
                    let lowered_args: Vec<Operand> =
                        args.iter().map(|&a| self.lower_expr(a)).collect();
                    let callee_name = sig.link_name.clone();
                    if sig.ret_ty == Ty::Unit || sig.ret_ty == Ty::Never {
                        self.push_stmt(MirStmt::CallVoid {
                            callee: callee_name,
                            args: lowered_args,
                        });
                        if sig.ret_ty == Ty::Never {
                            self.terminate(Terminator::Unreachable);
                        }
                        return;
                    }
                }
                let _ = self.lower_expr(*e);
            }
            StmtKind::Return(opt) => {
                if let Some(sret_dst) = self.sret_dst_place() {
                    if let Some(e) = opt {
                        let is_nrvo_ret = self.nrvo_let.is_some_and(|(_, sym)| {
                            matches!(self.ast.expr(*e).kind, ExprKind::Ident(s) if s == sym)
                                && matches!(
                                    self.checked.expr_res[e.0 as usize],
                                    ExprResolution::None
                                )
                        });
                        if !is_nrvo_ret {
                            self.lower_expr_into_place_with_freshness(sret_dst, *e, true);
                        }
                    }
                    self.run_scope_actions_from(0);
                    if !self.cur_terminated {
                        self.terminate(Terminator::Return(None));
                    }
                } else {
                    // Evaluate return expression BEFORE running defers and exiting critical sections.
                    let val = opt.map(|e| self.lower_expr(e));
                    self.run_scope_actions_from(0);
                    if !self.cur_terminated {
                        self.terminate(Terminator::Return(val));
                    }
                }
            }
            StmtKind::Wait { cond, timeout } => {
                if let Some((limit, on_timeout)) = timeout {
                    let lim_op = self.lower_expr(*limit);
                    let rem_local = self.alloc_local(Ty::U64);
                    self.push_stmt(MirStmt::Assign(rem_local, Rvalue::Use(lim_op)));

                    let hdr_bb = self.new_block();
                    let step_bb = self.new_block();
                    let dec_bb = self.new_block();
                    let timeout_bb = self.new_block();
                    let done_bb = self.new_block();
                    self.terminate(Terminator::Goto(hdr_bb));

                    self.switch_to(hdr_bb);
                    let c = self.lower_expr(*cond);
                    self.terminate(Terminator::Branch {
                        cond: c,
                        then_bb: done_bb,
                        else_bb: step_bb,
                    });

                    self.switch_to(step_bb);
                    let is_zero = self.alloc_local(Ty::Bool);
                    self.push_stmt(MirStmt::Assign(
                        is_zero,
                        Rvalue::Binary {
                            op: BinaryOp::Eq,
                            lhs: Operand::Local(rem_local, Ty::U64),
                            rhs: Operand::IntConst(0, Ty::U64),
                            ty: Ty::Bool,
                        },
                    ));
                    self.terminate(Terminator::Branch {
                        cond: Operand::Local(is_zero, Ty::Bool),
                        then_bb: timeout_bb,
                        else_bb: dec_bb,
                    });

                    self.switch_to(dec_bb);
                    let next_rem = self.alloc_local(Ty::U64);
                    self.push_stmt(MirStmt::Assign(
                        next_rem,
                        Rvalue::Binary {
                            op: BinaryOp::WrapSub,
                            lhs: Operand::Local(rem_local, Ty::U64),
                            rhs: Operand::IntConst(1, Ty::U64),
                            ty: Ty::U64,
                        },
                    ));
                    self.push_stmt(MirStmt::Assign(
                        rem_local,
                        Rvalue::Use(Operand::Local(next_rem, Ty::U64)),
                    ));
                    self.terminate(Terminator::Goto(hdr_bb));

                    self.switch_to(timeout_bb);
                    self.lower_block_scoped(on_timeout);
                    if !self.cur_terminated {
                        self.terminate(Terminator::Goto(done_bb));
                    }

                    self.switch_to(done_bb);
                } else {
                    let hdr_bb = self.new_block();
                    let done_bb = self.new_block();
                    self.terminate(Terminator::Goto(hdr_bb));

                    self.switch_to(hdr_bb);
                    let c = self.lower_expr(*cond);
                    self.terminate(Terminator::Branch {
                        cond: c,
                        then_bb: done_bb,
                        else_bb: hdr_bb,
                    });

                    self.switch_to(done_bb);
                }
            }
            StmtKind::Critical { body } => {
                let saved = self.alloc_local(Ty::Usize);
                self.push_stmt(MirStmt::CriticalEnter { saved });
                self.scope_actions.push(ScopeAction::CriticalExit(saved));
                self.lower_block_scoped(body);
                self.scope_actions.pop();
                if !self.cur_terminated {
                    self.push_stmt(MirStmt::CriticalExit { saved });
                }
            }
            StmtKind::EffectScope { body, .. } => {
                self.lower_block_scoped(body);
            }
            StmtKind::Defer { body } => {
                self.scope_actions.push(ScopeAction::Defer(body.clone()));
            }
            StmtKind::If {
                cond,
                then_body,
                else_body,
            } => {
                let c = self.lower_expr(*cond);
                let then_bb = self.new_block();
                let else_bb = self.new_block();
                let merge_bb = self.new_block();

                self.terminate(Terminator::Branch {
                    cond: c,
                    then_bb,
                    else_bb,
                });

                self.switch_to(then_bb);
                self.lower_block_scoped(then_body);
                let then_live = !self.cur_terminated;
                if then_live {
                    self.terminate(Terminator::Goto(merge_bb));
                }

                self.switch_to(else_bb);
                if let Some(eb) = else_body {
                    self.lower_block_scoped(eb);
                }
                let else_live = !self.cur_terminated;
                if else_live {
                    self.terminate(Terminator::Goto(merge_bb));
                }

                self.switch_to(merge_bb);
                if !then_live && !else_live {
                    self.terminate(Terminator::Unreachable);
                }
            }
            StmtKind::Match { scrutinee, arms } => {
                if let Some(resolved) = self.checked.match_stmts.get(&stmt_id).cloned() {
                    self.lower_match(*scrutinee, arms, &resolved, None);
                }
            }
            StmtKind::While { cond, body } => {
                let hdr_bb = self.new_block();
                let body_bb = self.new_block();
                let exit_bb = self.new_block();

                self.terminate(Terminator::Goto(hdr_bb));

                self.switch_to(hdr_bb);
                let c = self.lower_expr(*cond);
                self.terminate(Terminator::Branch {
                    cond: c,
                    then_bb: body_bb,
                    else_bb: exit_bb,
                });

                self.switch_to(body_bb);
                self.loops.push(LoopCtx {
                    break_bb: exit_bb,
                    continue_bb: hdr_bb,
                    action_depth: self.scope_actions.len(),
                });
                self.lower_block_scoped(body);
                self.loops.pop();
                if !self.cur_terminated {
                    self.terminate(Terminator::Goto(hdr_bb));
                }

                self.switch_to(exit_bb);
            }
            StmtKind::Loop { body } => {
                let body_bb = self.new_block();
                let exit_bb = self.new_block();
                self.terminate(Terminator::Goto(body_bb));

                self.switch_to(body_bb);
                self.loops.push(LoopCtx {
                    break_bb: exit_bb,
                    continue_bb: body_bb,
                    action_depth: self.scope_actions.len(),
                });
                self.lower_block_scoped(body);
                self.loops.pop();
                if !self.cur_terminated {
                    self.terminate(Terminator::Goto(body_bb));
                }

                self.switch_to(exit_bb);
            }
            StmtKind::For {
                var, iter, body, ..
            } => {
                let iter_ty = self.resolved_expr_ty(*iter);
                enum IterKind {
                    Slice(LocalId, Ty, bool),
                    ArrayPlace(MirPlace, u64),
                }
                let (iter_kind, elem_ty, len_local) = match iter_ty {
                    Ty::Slice { volatile, elem, .. } => {
                        let slice_op = self.lower_expr(*iter);
                        let slice_ty = slice_op.ty();
                        let slice_local = self.alloc_local(slice_ty.clone());
                        self.push_stmt(MirStmt::Assign(slice_local, Rvalue::Use(slice_op)));
                        let len_local = self.alloc_local(Ty::Usize);
                        self.push_stmt(MirStmt::Assign(
                            len_local,
                            Rvalue::SliceLen(Operand::Local(slice_local, slice_ty.clone())),
                        ));
                        (
                            IterKind::Slice(slice_local, slice_ty, volatile),
                            *elem,
                            len_local,
                        )
                    }
                    Ty::Array { elem, len } => {
                        let arr_place = if let Some(p) = self.try_lower_expr_as_place(*iter) {
                            p
                        } else {
                            let arr_local = self.alloc_local(Ty::Array {
                                elem: elem.clone(),
                                len,
                            });
                            let p = MirPlace {
                                base: MirPlaceBase::Local(arr_local),
                                projs: Vec::new(),
                                ty: Ty::Array {
                                    elem: elem.clone(),
                                    len,
                                },
                                volatile: false,
                            };
                            self.lower_expr_into_place(p.clone(), *iter);
                            p
                        };
                        let len_local = self.alloc_local(Ty::Usize);
                        self.push_stmt(MirStmt::Assign(
                            len_local,
                            Rvalue::Use(Operand::IntConst(len as u128, Ty::Usize)),
                        ));
                        (IterKind::ArrayPlace(arr_place, len), *elem, len_local)
                    }
                    other => panic!("for iter must be slice or array, got {other:?}"),
                };

                let idx_local = self.alloc_local(Ty::Usize);
                self.push_stmt(MirStmt::Assign(
                    idx_local,
                    Rvalue::Use(Operand::IntConst(0, Ty::Usize)),
                ));

                let hdr_bb = self.new_block();
                let body_bb = self.new_block();
                let latch_bb = self.new_block();
                let exit_bb = self.new_block();

                self.terminate(Terminator::Goto(hdr_bb));

                self.switch_to(hdr_bb);
                let cmp_local = self.alloc_local(Ty::Bool);
                self.push_stmt(MirStmt::Assign(
                    cmp_local,
                    Rvalue::Binary {
                        op: BinaryOp::Lt,
                        lhs: Operand::Local(idx_local, Ty::Usize),
                        rhs: Operand::Local(len_local, Ty::Usize),
                        ty: Ty::Bool,
                    },
                ));
                self.terminate(Terminator::Branch {
                    cond: Operand::Local(cmp_local, Ty::Bool),
                    then_bb: body_bb,
                    else_bb: exit_bb,
                });

                self.switch_to(body_bb);
                let elem_local = self.alloc_local(elem_ty.clone());
                match iter_kind {
                    IterKind::Slice(slice_local, slice_ty, volatile) => {
                        self.push_stmt(MirStmt::Assign(
                            elem_local,
                            Rvalue::SliceIndex {
                                slice: Operand::Local(slice_local, slice_ty),
                                index: Operand::Local(idx_local, Ty::Usize),
                                elem_ty: elem_ty.clone(),
                                volatile,
                            },
                        ));
                    }
                    IterKind::ArrayPlace(mut arr_place, len) => {
                        arr_place.projs.push(MirProj::ArrayIndex {
                            elem_ty: elem_ty.clone(),
                            len,
                            index: Operand::Local(idx_local, Ty::Usize),
                        });
                        arr_place.ty = elem_ty.clone();
                        let dst = MirPlace {
                            base: MirPlaceBase::Local(elem_local),
                            projs: Vec::new(),
                            ty: elem_ty.clone(),
                            volatile: false,
                        };
                        self.lower_copy_place_to_place(dst, arr_place, &elem_ty);
                    }
                }

                let loop_action_mark = self.scope_actions.len();
                self.loops.push(LoopCtx {
                    break_bb: exit_bb,
                    continue_bb: latch_bb,
                    action_depth: loop_action_mark,
                });
                self.scopes.push(HashMap::new());
                self.scopes
                    .last_mut()
                    .unwrap()
                    .insert(*var, LocalBinding::Local(elem_local, elem_ty));
                self.lower_stmts(body);
                if !self.cur_terminated {
                    self.run_scope_actions_from(loop_action_mark);
                }
                self.scope_actions.truncate(loop_action_mark);
                self.scopes.pop();
                self.loops.pop();
                if !self.cur_terminated {
                    self.terminate(Terminator::Goto(latch_bb));
                }

                self.switch_to(latch_bb);
                let next_idx = self.alloc_local(Ty::Usize);
                self.push_stmt(MirStmt::Assign(
                    next_idx,
                    Rvalue::Binary {
                        op: BinaryOp::WrapAdd,
                        lhs: Operand::Local(idx_local, Ty::Usize),
                        rhs: Operand::IntConst(1, Ty::Usize),
                        ty: Ty::Usize,
                    },
                ));
                self.push_stmt(MirStmt::Assign(
                    idx_local,
                    Rvalue::Use(Operand::Local(next_idx, Ty::Usize)),
                ));
                self.terminate(Terminator::Goto(hdr_bb));

                self.switch_to(exit_bb);
            }
            StmtKind::ForRange {
                var,
                start,
                end,
                inclusive,
                body,
                ..
            } => {
                let elem_ty = self.checked.for_range_tys[&stmt_id].clone();
                let start_op = self.lower_expr(*start);
                let end_op = self.lower_expr(*end);
                let cur_local = self.alloc_local(elem_ty.clone());
                let end_local = self.alloc_local(elem_ty.clone());
                self.push_stmt(MirStmt::Assign(cur_local, Rvalue::Use(start_op)));
                self.push_stmt(MirStmt::Assign(end_local, Rvalue::Use(end_op)));

                let body_bb = self.new_block();
                let latch_bb = self.new_block();
                let exit_bb = self.new_block();

                if *inclusive {
                    // Safe inclusive loop: never overflows even when `end == T::MAX`.
                    let entry_ok = self.alloc_local(Ty::Bool);
                    self.push_stmt(MirStmt::Assign(
                        entry_ok,
                        Rvalue::Binary {
                            op: BinaryOp::Le,
                            lhs: Operand::Local(cur_local, elem_ty.clone()),
                            rhs: Operand::Local(end_local, elem_ty.clone()),
                            ty: Ty::Bool,
                        },
                    ));
                    self.terminate(Terminator::Branch {
                        cond: Operand::Local(entry_ok, Ty::Bool),
                        then_bb: body_bb,
                        else_bb: exit_bb,
                    });

                    self.switch_to(body_bb);
                    let var_local = self.alloc_local(elem_ty.clone());
                    self.push_stmt(MirStmt::Assign(
                        var_local,
                        Rvalue::Use(Operand::Local(cur_local, elem_ty.clone())),
                    ));
                    let loop_action_mark = self.scope_actions.len();
                    self.loops.push(LoopCtx {
                        break_bb: exit_bb,
                        continue_bb: latch_bb,
                        action_depth: loop_action_mark,
                    });
                    self.scopes.push(HashMap::new());
                    self.scopes
                        .last_mut()
                        .unwrap()
                        .insert(*var, LocalBinding::Local(var_local, elem_ty.clone()));
                    self.lower_stmts(body);
                    if !self.cur_terminated {
                        self.run_scope_actions_from(loop_action_mark);
                    }
                    self.scope_actions.truncate(loop_action_mark);
                    self.scopes.pop();
                    self.loops.pop();
                    if !self.cur_terminated {
                        self.terminate(Terminator::Goto(latch_bb));
                    }

                    self.switch_to(latch_bb);
                    let at_end = self.alloc_local(Ty::Bool);
                    self.push_stmt(MirStmt::Assign(
                        at_end,
                        Rvalue::Binary {
                            op: BinaryOp::Eq,
                            lhs: Operand::Local(cur_local, elem_ty.clone()),
                            rhs: Operand::Local(end_local, elem_ty.clone()),
                            ty: Ty::Bool,
                        },
                    ));
                    let inc_bb = self.new_block();
                    self.terminate(Terminator::Branch {
                        cond: Operand::Local(at_end, Ty::Bool),
                        then_bb: exit_bb,
                        else_bb: inc_bb,
                    });

                    self.switch_to(inc_bb);
                    let next_cur = self.alloc_local(elem_ty.clone());
                    self.push_stmt(MirStmt::Assign(
                        next_cur,
                        Rvalue::Binary {
                            op: BinaryOp::WrapAdd,
                            lhs: Operand::Local(cur_local, elem_ty.clone()),
                            rhs: Operand::IntConst(1, elem_ty.clone()),
                            ty: elem_ty.clone(),
                        },
                    ));
                    self.push_stmt(MirStmt::Assign(
                        cur_local,
                        Rvalue::Use(Operand::Local(next_cur, elem_ty)),
                    ));
                    self.terminate(Terminator::Goto(body_bb));
                } else {
                    let hdr_bb = self.new_block();
                    self.terminate(Terminator::Goto(hdr_bb));

                    self.switch_to(hdr_bb);
                    let cmp_local = self.alloc_local(Ty::Bool);
                    self.push_stmt(MirStmt::Assign(
                        cmp_local,
                        Rvalue::Binary {
                            op: BinaryOp::Lt,
                            lhs: Operand::Local(cur_local, elem_ty.clone()),
                            rhs: Operand::Local(end_local, elem_ty.clone()),
                            ty: Ty::Bool,
                        },
                    ));
                    self.terminate(Terminator::Branch {
                        cond: Operand::Local(cmp_local, Ty::Bool),
                        then_bb: body_bb,
                        else_bb: exit_bb,
                    });

                    self.switch_to(body_bb);
                    let var_local = self.alloc_local(elem_ty.clone());
                    self.push_stmt(MirStmt::Assign(
                        var_local,
                        Rvalue::Use(Operand::Local(cur_local, elem_ty.clone())),
                    ));
                    let loop_action_mark = self.scope_actions.len();
                    self.loops.push(LoopCtx {
                        break_bb: exit_bb,
                        continue_bb: latch_bb,
                        action_depth: loop_action_mark,
                    });
                    self.scopes.push(HashMap::new());
                    self.scopes
                        .last_mut()
                        .unwrap()
                        .insert(*var, LocalBinding::Local(var_local, elem_ty.clone()));
                    self.lower_stmts(body);
                    if !self.cur_terminated {
                        self.run_scope_actions_from(loop_action_mark);
                    }
                    self.scope_actions.truncate(loop_action_mark);
                    self.scopes.pop();
                    self.loops.pop();
                    if !self.cur_terminated {
                        self.terminate(Terminator::Goto(latch_bb));
                    }

                    self.switch_to(latch_bb);
                    let next_cur = self.alloc_local(elem_ty.clone());
                    self.push_stmt(MirStmt::Assign(
                        next_cur,
                        Rvalue::Binary {
                            op: BinaryOp::WrapAdd,
                            lhs: Operand::Local(cur_local, elem_ty.clone()),
                            rhs: Operand::IntConst(1, elem_ty.clone()),
                            ty: elem_ty.clone(),
                        },
                    ));
                    self.push_stmt(MirStmt::Assign(
                        cur_local,
                        Rvalue::Use(Operand::Local(next_cur, elem_ty)),
                    ));
                    self.terminate(Terminator::Goto(hdr_bb));
                }

                self.switch_to(exit_bb);
            }
            StmtKind::StaticAssert { .. } => {}
            StmtKind::Break => {
                if let Some(ctx) = self.loops.last() {
                    let target = ctx.break_bb;
                    let adepth = ctx.action_depth;
                    self.run_scope_actions_from(adepth);
                    if !self.cur_terminated {
                        self.terminate(Terminator::Goto(target));
                    }
                }
            }
            StmtKind::Continue => {
                if let Some(ctx) = self.loops.last() {
                    let target = ctx.continue_bb;
                    let adepth = ctx.action_depth;
                    self.run_scope_actions_from(adepth);
                    if !self.cur_terminated {
                        self.terminate(Terminator::Goto(target));
                    }
                }
            }
            StmtKind::Asm { .. } => {
                if let Some(rasm) = self.checked.resolved_asms.get(&stmt_id).cloned() {
                    let mut outputs = Vec::new();
                    let mut inputs = Vec::new();
                    for op in &rasm.operands {
                        match op {
                            ResolvedAsmOperand::OutReg {
                                place,
                                early_clobber,
                                reg,
                            } => {
                                let mp = self.lower_resolved_place(place);
                                outputs.push(MirAsmOutput {
                                    place: mp,
                                    early_clobber: *early_clobber,
                                    reg: reg.clone(),
                                    tied_input: None,
                                });
                            }
                            ResolvedAsmOperand::InOutReg { place, reg } => {
                                let mp = self.lower_resolved_place(place);
                                let old = self.alloc_local(mp.ty.clone());
                                self.push_stmt(MirStmt::Assign(old, Rvalue::PlaceRead(mp.clone())));
                                let old_op = Operand::Local(old, mp.ty.clone());
                                outputs.push(MirAsmOutput {
                                    place: mp,
                                    early_clobber: false,
                                    reg: reg.clone(),
                                    tied_input: Some(old_op),
                                });
                            }
                            ResolvedAsmOperand::InReg { expr, reg } => {
                                let v = self.lower_expr(*expr);
                                inputs.push(MirAsmInput::Reg(v, reg.clone()));
                            }
                            ResolvedAsmOperand::InImm { value, ty } => {
                                inputs.push(MirAsmInput::Imm(*value, ty.clone()));
                            }
                        }
                    }
                    let noreturn = rasm.noreturn;
                    self.push_stmt(MirStmt::Asm(MirAsm {
                        llvm_template: rasm.llvm_template,
                        raw_template: rasm.raw_template,
                        outputs,
                        inputs,
                        clobbers: rasm.clobbers,
                        noreturn,
                        nomem: rasm.nomem,
                        pure_asm: rasm.pure_asm,
                    }));
                    if noreturn {
                        self.terminate(Terminator::Unreachable);
                    }
                }
            }
        }
    }

    fn emit_bounds_check(&mut self, index: &Operand, len: Operand) {
        if let (Operand::IntConst(iv, _), Operand::IntConst(lv, _)) = (index, &len)
            && *iv < *lv
        {
            return;
        }
        let oob = self.alloc_local(Ty::Bool);
        self.push_stmt(MirStmt::Assign(
            oob,
            Rvalue::Binary {
                op: BinaryOp::Ge,
                lhs: index.clone(),
                rhs: len,
                ty: Ty::Bool,
            },
        ));
        let trap_bb = self.new_block();
        let ok_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: Operand::Local(oob, Ty::Bool),
            then_bb: trap_bb,
            else_bb: ok_bb,
        });
        self.switch_to(trap_bb);
        self.push_stmt(MirStmt::Trap);
        self.terminate(Terminator::Unreachable);
        self.switch_to(ok_bb);
    }

    fn lower_resolved_place(&mut self, rp: &ResolvedPlace) -> MirPlace {
        let mut base = match &rp.base {
            PlaceBase::Local(sym) => match self.lookup_binding(*sym) {
                LocalBinding::Local(lid, _) => MirPlaceBase::Local(lid),
                LocalBinding::ConstStatic(sid, _) => MirPlaceBase::Static(sid),
                LocalBinding::SretPtr(lid, vty) => MirPlaceBase::Ptr(Operand::Local(
                    lid,
                    Ty::Ptr {
                        mutable: true,
                        volatile: false,
                        elem: Box::new(vty),
                    },
                )),
            },
            PlaceBase::DerefLocal(sym, _) => match self.lookup_binding(*sym) {
                LocalBinding::Local(lid, pty) => MirPlaceBase::Ptr(Operand::Local(lid, pty)),
                LocalBinding::ConstStatic(_, _) => unreachable!("pointer cannot be const array"),
                LocalBinding::SretPtr(_, _) => unreachable!("sret aggregate cannot be pointer"),
            },
            PlaceBase::Static(sid) => MirPlaceBase::Static(*sid),
            PlaceBase::Deref(ptr_expr, _) => MirPlaceBase::Ptr(self.lower_expr(*ptr_expr)),
            PlaceBase::PtrElem {
                ptr,
                index,
                elem_ty,
            } => {
                let p = self.lower_expr(*ptr);
                let idx = self.lower_expr(*index);
                let res_ty = Ty::Ptr {
                    mutable: rp.mutable,
                    volatile: rp.volatile,
                    elem: Box::new(elem_ty.clone()),
                };
                let lid = self.alloc_local(res_ty.clone());
                self.push_stmt(MirStmt::Assign(
                    lid,
                    Rvalue::PtrAdd {
                        ptr: p,
                        index: idx,
                        elem_ty: elem_ty.clone(),
                    },
                ));
                MirPlaceBase::Ptr(Operand::Local(lid, res_ty))
            }
            PlaceBase::SliceElem {
                slice,
                index,
                elem_ty,
            } => {
                let s = self.lower_expr(*slice);
                let idx = self.lower_expr(*index);
                let slen = self.alloc_local(Ty::Usize);
                self.push_stmt(MirStmt::Assign(slen, Rvalue::SliceLen(s.clone())));
                self.emit_bounds_check(&idx, Operand::Local(slen, Ty::Usize));
                let base_ptr_ty = Ty::Ptr {
                    mutable: rp.mutable,
                    volatile: rp.volatile,
                    elem: Box::new(elem_ty.clone()),
                };
                let bptr = self.alloc_local(base_ptr_ty.clone());
                self.push_stmt(MirStmt::Assign(bptr, Rvalue::SlicePtr(s)));
                let eptr = self.alloc_local(base_ptr_ty.clone());
                self.push_stmt(MirStmt::Assign(
                    eptr,
                    Rvalue::PtrAdd {
                        ptr: Operand::Local(bptr, base_ptr_ty.clone()),
                        index: idx,
                        elem_ty: elem_ty.clone(),
                    },
                ));
                MirPlaceBase::Ptr(Operand::Local(eptr, base_ptr_ty))
            }
        };
        let mut projs = Vec::with_capacity(rp.projs.len());
        for proj in &rp.projs {
            match proj {
                PlaceProj::Field {
                    struct_idx,
                    field_idx,
                    field_ty,
                } => projs.push(MirProj::Field {
                    struct_idx: *struct_idx,
                    field_idx: *field_idx,
                    field_ty: field_ty.clone(),
                }),
                PlaceProj::Index {
                    index,
                    elem_ty,
                    len,
                } => {
                    let idx_op = self.lower_expr(*index);
                    self.emit_bounds_check(&idx_op, Operand::IntConst(*len as u128, Ty::Usize));
                    projs.push(MirProj::ArrayIndex {
                        elem_ty: elem_ty.clone(),
                        len: *len,
                        index: idx_op,
                    });
                }
                PlaceProj::SliceIndex { index, elem_ty } => {
                    let slice_ty = Ty::Slice {
                        mutable: rp.mutable,
                        volatile: rp.volatile,
                        elem: Box::new(elem_ty.clone()),
                    };
                    let slice_place = MirPlace {
                        base,
                        projs,
                        ty: slice_ty.clone(),
                        volatile: false,
                    };
                    let slice_lid = self.alloc_local(slice_ty.clone());
                    self.push_stmt(MirStmt::Assign(slice_lid, Rvalue::PlaceRead(slice_place)));
                    let slice_op = Operand::Local(slice_lid, slice_ty);
                    let idx_op = self.lower_expr(*index);
                    let slen = self.alloc_local(Ty::Usize);
                    self.push_stmt(MirStmt::Assign(slen, Rvalue::SliceLen(slice_op.clone())));
                    self.emit_bounds_check(&idx_op, Operand::Local(slen, Ty::Usize));
                    let ptr_ty = Ty::Ptr {
                        mutable: rp.mutable,
                        volatile: rp.volatile,
                        elem: Box::new(elem_ty.clone()),
                    };
                    let bptr = self.alloc_local(ptr_ty.clone());
                    self.push_stmt(MirStmt::Assign(bptr, Rvalue::SlicePtr(slice_op)));
                    let eptr = self.alloc_local(ptr_ty.clone());
                    self.push_stmt(MirStmt::Assign(
                        eptr,
                        Rvalue::PtrAdd {
                            ptr: Operand::Local(bptr, ptr_ty.clone()),
                            index: idx_op,
                            elem_ty: elem_ty.clone(),
                        },
                    ));
                    base = MirPlaceBase::Ptr(Operand::Local(eptr, ptr_ty));
                    projs = Vec::new();
                }
                PlaceProj::PtrIndex { index, elem_ty } => {
                    let idx_op = self.lower_expr(*index);
                    projs.push(MirProj::PtrIndex {
                        elem_ty: elem_ty.clone(),
                        index: idx_op,
                    });
                }
            }
        }
        MirPlace {
            base,
            projs,
            ty: rp.ty.clone(),
            volatile: rp.volatile,
        }
    }

    /// Attempts to lower an expression directly into an addressable `MirPlace` (zero copy!).
    fn try_lower_expr_as_place(&mut self, id: ExprId) -> Option<MirPlace> {
        let ty = self.resolved_expr_ty(id);
        match &self.checked.expr_res[id.0 as usize] {
            ExprResolution::Static(sid) => {
                return Some(MirPlace {
                    base: MirPlaceBase::Static(*sid),
                    projs: Vec::new(),
                    ty,
                    volatile: false,
                });
            }
            ExprResolution::StructField {
                struct_idx,
                field_idx,
            } => {
                let ExprKind::Field { base, .. } = &self.ast.expr(id).kind else {
                    return None;
                };
                let mut bp = self.try_lower_expr_as_place(*base)?;
                bp.projs.push(MirProj::Field {
                    struct_idx: *struct_idx,
                    field_idx: *field_idx,
                    field_ty: ty.clone(),
                });
                bp.ty = ty;
                return Some(bp);
            }
            ExprResolution::DerefStructField {
                struct_idx,
                field_idx,
            } => {
                let ExprKind::Field { base, .. } = &self.ast.expr(id).kind else {
                    return None;
                };
                let volatile =
                    matches!(self.resolved_expr_ty(*base), Ty::Ptr { volatile: true, .. });
                let ptr_op = self.lower_expr(*base);
                return Some(MirPlace {
                    base: MirPlaceBase::Ptr(ptr_op),
                    projs: vec![MirProj::Field {
                        struct_idx: *struct_idx,
                        field_idx: *field_idx,
                        field_ty: ty.clone(),
                    }],
                    ty,
                    volatile,
                });
            }
            ExprResolution::MmioRead { .. }
            | ExprResolution::MmioBitfieldRead { .. }
            | ExprResolution::MmioAtDynamic { .. }
            | ExprResolution::ConstInt(_)
            | ExprResolution::EnumVariant { .. }
            | ExprResolution::TaggedEnumInit { .. }
            | ExprResolution::StructBitfieldRead { .. }
            | ExprResolution::BitfieldLit { .. }
            | ExprResolution::BitIntrinsic(_)
            | ExprResolution::RotIntrinsic(_)
            | ExprResolution::Barrier(_)
            | ExprResolution::CacheOp(_)
            | ExprResolution::TlbInvalidateAddr
            | ExprResolution::ImplMethodCall { .. }
            | ExprResolution::MaybeUninitUninit(_)
            | ExprResolution::MaybeUninitZeroed(_)
            | ExprResolution::MaybeUninitMethod { .. }
            | ExprResolution::TryOp { .. }
            | ExprResolution::FnValue(_)
            | ExprResolution::IndirectCall { .. }
            | ExprResolution::AddrOf(_)
            | ExprResolution::Slice { .. }
            | ExprResolution::AtomicOp { .. }
            | ExprResolution::Assert
            | ExprResolution::AssertEq
            | ExprResolution::ExternSymbol(_) => return None,
            ExprResolution::None => {}
        }

        match &self.ast.expr(id).kind {
            ExprKind::Ident(sym) => match self.lookup_binding(*sym) {
                LocalBinding::Local(lid, vty) => Some(MirPlace {
                    base: MirPlaceBase::Local(lid),
                    projs: Vec::new(),
                    ty: vty,
                    volatile: false,
                }),
                LocalBinding::ConstStatic(sid, vty) => Some(MirPlace {
                    base: MirPlaceBase::Static(sid),
                    projs: Vec::new(),
                    ty: vty,
                    volatile: false,
                }),
                LocalBinding::SretPtr(lid, vty) => Some(MirPlace {
                    base: MirPlaceBase::Ptr(Operand::Local(
                        lid,
                        Ty::Ptr {
                            mutable: true,
                            volatile: false,
                            elem: Box::new(vty.clone()),
                        },
                    )),
                    projs: Vec::new(),
                    ty: vty,
                    volatile: false,
                }),
            },
            ExprKind::Unary {
                op: UnaryOp::Deref,
                expr,
            } => {
                let volatile =
                    matches!(self.resolved_expr_ty(*expr), Ty::Ptr { volatile: true, .. });
                let ptr_op = self.lower_expr(*expr);
                Some(MirPlace {
                    base: MirPlaceBase::Ptr(ptr_op),
                    projs: Vec::new(),
                    ty,
                    volatile,
                })
            }
            ExprKind::Index { base, index } => {
                let base_ty = self.resolved_expr_ty(*base);
                match base_ty {
                    Ty::Array { elem, len } => {
                        let mut bp = self.try_lower_expr_as_place(*base)?;
                        let idx_op = self.lower_expr(*index);
                        self.emit_bounds_check(&idx_op, Operand::IntConst(len as u128, Ty::Usize));
                        bp.projs.push(MirProj::ArrayIndex {
                            elem_ty: *elem,
                            len,
                            index: idx_op,
                        });
                        bp.ty = ty;
                        Some(bp)
                    }
                    Ty::Slice {
                        elem,
                        mutable,
                        volatile,
                    } => {
                        let s = self.lower_expr(*base);
                        let idx_op = self.lower_expr(*index);
                        let slen = self.alloc_local(Ty::Usize);
                        self.push_stmt(MirStmt::Assign(slen, Rvalue::SliceLen(s.clone())));
                        self.emit_bounds_check(&idx_op, Operand::Local(slen, Ty::Usize));
                        let ptr_ty = Ty::Ptr {
                            mutable,
                            volatile,
                            elem: elem.clone(),
                        };
                        let bptr = self.alloc_local(ptr_ty.clone());
                        self.push_stmt(MirStmt::Assign(bptr, Rvalue::SlicePtr(s)));
                        let eptr = self.alloc_local(ptr_ty.clone());
                        self.push_stmt(MirStmt::Assign(
                            eptr,
                            Rvalue::PtrAdd {
                                ptr: Operand::Local(bptr, ptr_ty.clone()),
                                index: idx_op,
                                elem_ty: *elem,
                            },
                        ));
                        Some(MirPlace {
                            base: MirPlaceBase::Ptr(Operand::Local(eptr, ptr_ty)),
                            projs: Vec::new(),
                            ty,
                            volatile,
                        })
                    }
                    Ty::Ptr {
                        elem,
                        mutable,
                        volatile,
                    } => {
                        let p = self.lower_expr(*base);
                        let idx_op = self.lower_expr(*index);
                        let ptr_ty = Ty::Ptr {
                            mutable,
                            volatile,
                            elem: elem.clone(),
                        };
                        let eptr = self.alloc_local(ptr_ty.clone());
                        self.push_stmt(MirStmt::Assign(
                            eptr,
                            Rvalue::PtrAdd {
                                ptr: p,
                                index: idx_op,
                                elem_ty: *elem,
                            },
                        ));
                        Some(MirPlace {
                            base: MirPlaceBase::Ptr(Operand::Local(eptr, ptr_ty)),
                            projs: Vec::new(),
                            ty,
                            volatile,
                        })
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn is_aggregate_ty(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Array { .. } | Ty::Struct(_) | Ty::MaybeUninit(_))
            || matches!(ty, Ty::Enum(i) if self.checked.enums[*i].is_tagged)
    }

    fn lower_read_place(&mut self, place: MirPlace, ty: Ty) -> Operand {
        let lid = self.alloc_local(ty.clone());
        if self.is_aggregate_ty(&ty) {
            let dst = MirPlace {
                base: MirPlaceBase::Local(lid),
                projs: Vec::new(),
                ty: ty.clone(),
                volatile: false,
            };
            self.lower_copy_place_to_place(dst, place, &ty);
        } else {
            self.push_stmt(MirStmt::Assign(lid, Rvalue::PlaceRead(place)));
        }
        Operand::Local(lid, ty)
    }

    /// Lowers an expression into a `MirPlace`, materializing any non-place rvalue base
    /// into a temporary local before applying chained field or array-index projections.
    fn lower_place_or_materialize(&mut self, id: ExprId) -> MirPlace {
        if let Some(place) = self.try_lower_expr_as_place(id) {
            return place;
        }
        let ty = self.resolved_expr_ty(id);
        match self.checked.expr_res[id.0 as usize] {
            ExprResolution::StructField {
                struct_idx,
                field_idx,
            } => {
                let ExprKind::Field { base, .. } = self.ast.expr(id).kind else {
                    unreachable!();
                };
                let mut bp = self.lower_place_or_materialize(base);
                bp.projs.push(MirProj::Field {
                    struct_idx,
                    field_idx,
                    field_ty: ty.clone(),
                });
                bp.ty = ty;
                return bp;
            }
            ExprResolution::None => {
                if let ExprKind::Index { base, index } = self.ast.expr(id).kind
                    && let Ty::Array { elem, len } = self.resolved_expr_ty(base)
                {
                    let mut bp = self.lower_place_or_materialize(base);
                    let idx_op = self.lower_expr(index);
                    self.emit_bounds_check(&idx_op, Operand::IntConst(len as u128, Ty::Usize));
                    bp.projs.push(MirProj::ArrayIndex {
                        elem_ty: *elem,
                        len,
                        index: idx_op,
                    });
                    bp.ty = ty;
                    return bp;
                }
            }
            _ => {}
        }
        let lid = self.lower_expr_to_local(id);
        MirPlace {
            base: MirPlaceBase::Local(lid),
            projs: Vec::new(),
            ty,
            volatile: false,
        }
    }

    fn place_endian(&self, place: &MirPlace) -> Option<Endianness> {
        for proj in place.projs.iter().rev() {
            if let MirProj::Field { struct_idx, .. } = proj {
                return self.checked.structs[*struct_idx].endian;
            }
        }
        None
    }

    /// Copies `src` into `dst` without emitting large aggregate loads/stores (zero stealth memcpy).
    fn lower_copy_place_to_place(&mut self, dst: MirPlace, src: MirPlace, ty: &Ty) {
        match ty {
            Ty::Array { elem, len } => {
                let word_bytes = (self.ptr_bits / 8) as u64;
                let word_ty = if self.ptr_bits == 32 {
                    Ty::U32
                } else {
                    Ty::U64
                };
                let endian_compatible = self.place_endian(&dst) == self.place_endian(&src);
                if !dst.volatile
                    && !src.volatile
                    && let Some(elem_bytes) = narrow_scalar_bytes(elem, word_bytes)
                    && (elem_bytes == 1 || endian_compatible)
                    && let Some(total_bytes) = len.checked_mul(elem_bytes)
                    && total_bytes >= word_bytes
                {
                    let elems_per_word = word_bytes / elem_bytes;
                    let word_count = len / elems_per_word;
                    let dst_aligned = self.ensure_place_word_aligned(&dst, word_bytes);
                    let src_aligned = self.ensure_place_word_aligned(&src, word_bytes);
                    if dst_aligned && src_aligned {
                        self.emit_word_array_copy(
                            &dst,
                            &src,
                            elem,
                            *len,
                            &word_ty,
                            word_count,
                            elems_per_word,
                        );
                        return;
                    }
                    if total_bytes >= word_bytes * 4 {
                        // Runtime alignment guard: fast word-width copy when both pointers are
                        // word-aligned, safe scalar fallback otherwise (no faults on strict CPUs).
                        let p_ty = Ty::Ptr {
                            mutable: false,
                            volatile: false,
                            elem: Box::new(Ty::U8),
                        };
                        let dp = self.alloc_local(p_ty.clone());
                        self.push_stmt(MirStmt::Assign(dp, Rvalue::AddrOf(dst.clone())));
                        let sp = self.alloc_local(p_ty.clone());
                        self.push_stmt(MirStmt::Assign(sp, Rvalue::AddrOf(src.clone())));
                        let d_int = self.alloc_local(Ty::Usize);
                        self.push_stmt(MirStmt::Assign(
                            d_int,
                            Rvalue::Cast {
                                operand: Operand::Local(dp, p_ty.clone()),
                                from: p_ty.clone(),
                                to: Ty::Usize,
                            },
                        ));
                        let s_int = self.alloc_local(Ty::Usize);
                        self.push_stmt(MirStmt::Assign(
                            s_int,
                            Rvalue::Cast {
                                operand: Operand::Local(sp, p_ty.clone()),
                                from: p_ty,
                                to: Ty::Usize,
                            },
                        ));
                        let ored = self.alloc_local(Ty::Usize);
                        self.push_stmt(MirStmt::Assign(
                            ored,
                            Rvalue::Binary {
                                op: BinaryOp::BitOr,
                                lhs: Operand::Local(d_int, Ty::Usize),
                                rhs: Operand::Local(s_int, Ty::Usize),
                                ty: Ty::Usize,
                            },
                        ));
                        let rem = self.alloc_local(Ty::Usize);
                        self.push_stmt(MirStmt::Assign(
                            rem,
                            Rvalue::Binary {
                                op: BinaryOp::BitAnd,
                                lhs: Operand::Local(ored, Ty::Usize),
                                rhs: Operand::IntConst((word_bytes - 1) as u128, Ty::Usize),
                                ty: Ty::Usize,
                            },
                        ));
                        let is_aligned = self.alloc_local(Ty::Bool);
                        self.push_stmt(MirStmt::Assign(
                            is_aligned,
                            Rvalue::Binary {
                                op: BinaryOp::Eq,
                                lhs: Operand::Local(rem, Ty::Usize),
                                rhs: Operand::IntConst(0, Ty::Usize),
                                ty: Ty::Bool,
                            },
                        ));
                        let fast_bb = self.new_block();
                        let slow_bb = self.new_block();
                        let merge_bb = self.new_block();
                        self.terminate(Terminator::Branch {
                            cond: Operand::Local(is_aligned, Ty::Bool),
                            then_bb: fast_bb,
                            else_bb: slow_bb,
                        });
                        self.switch_to(fast_bb);
                        self.emit_word_array_copy(
                            &dst,
                            &src,
                            elem,
                            *len,
                            &word_ty,
                            word_count,
                            elems_per_word,
                        );
                        self.terminate(Terminator::Goto(merge_bb));
                        self.switch_to(slow_bb);
                        self.emit_scalar_array_copy(&dst, &src, elem, *len);
                        self.terminate(Terminator::Goto(merge_bb));
                        self.switch_to(merge_bb);
                        return;
                    }
                }
                self.emit_scalar_array_copy(&dst, &src, elem, *len);
            }
            Ty::MaybeUninit(inner) => {
                let mut d_in = dst;
                d_in.ty = inner.as_ref().clone();
                let mut s_in = src;
                s_in.ty = inner.as_ref().clone();
                self.lower_copy_place_to_place(d_in, s_in, inner);
            }
            Ty::Struct(struct_idx) => {
                let fields: Vec<Ty> = self.checked.structs[*struct_idx]
                    .fields
                    .iter()
                    .map(|(_, t)| t.clone())
                    .collect();
                for (fi, fty) in fields.into_iter().enumerate() {
                    let mut df = dst.clone();
                    df.projs.push(MirProj::Field {
                        struct_idx: *struct_idx,
                        field_idx: fi,
                        field_ty: fty.clone(),
                    });
                    df.ty = fty.clone();
                    let mut sf = src.clone();
                    sf.projs.push(MirProj::Field {
                        struct_idx: *struct_idx,
                        field_idx: fi,
                        field_ty: fty.clone(),
                    });
                    sf.ty = fty.clone();
                    self.lower_copy_place_to_place(df, sf, &fty);
                }
            }
            Ty::Enum(enum_idx) if self.checked.enums[*enum_idx].is_tagged => {
                let en = &self.checked.enums[*enum_idx];
                let tag_ty = en.backing_ty.clone();
                let (chunk_ty, count) = tagged_payload_chunk(en.payload_size, en.payload_align);

                // Copy tag field
                let mut d_tag = dst.clone();
                d_tag.projs.push(MirProj::TaggedTag {
                    enum_idx: *enum_idx,
                });
                d_tag.ty = tag_ty.clone();
                let mut s_tag = src.clone();
                s_tag.projs.push(MirProj::TaggedTag {
                    enum_idx: *enum_idx,
                });
                s_tag.ty = tag_ty.clone();
                let t_tmp = self.alloc_local(tag_ty.clone());
                self.push_stmt(MirStmt::Assign(t_tmp, Rvalue::PlaceRead(s_tag)));
                self.push_stmt(MirStmt::PlaceAssign {
                    place: d_tag,
                    value: Operand::Local(t_tmp, tag_ty),
                });

                // Copy payload storage words (unrolled for small payloads <= 4 words; explicit loop otherwise).
                if count <= 4 {
                    for wi in 0..count {
                        let mut d_p = dst.clone();
                        d_p.projs.push(MirProj::TaggedPayload {
                            enum_idx: *enum_idx,
                        });
                        d_p.projs.push(MirProj::ArrayIndex {
                            elem_ty: chunk_ty.clone(),
                            len: count,
                            index: Operand::IntConst(wi as u128, Ty::Usize),
                        });
                        d_p.ty = chunk_ty.clone();
                        let mut s_p = src.clone();
                        s_p.projs.push(MirProj::TaggedPayload {
                            enum_idx: *enum_idx,
                        });
                        s_p.projs.push(MirProj::ArrayIndex {
                            elem_ty: chunk_ty.clone(),
                            len: count,
                            index: Operand::IntConst(wi as u128, Ty::Usize),
                        });
                        s_p.ty = chunk_ty.clone();
                        let w_tmp = self.alloc_local(chunk_ty.clone());
                        self.push_stmt(MirStmt::Assign(w_tmp, Rvalue::PlaceRead(s_p)));
                        self.push_stmt(MirStmt::PlaceAssign {
                            place: d_p,
                            value: Operand::Local(w_tmp, chunk_ty.clone()),
                        });
                    }
                } else {
                    let idx_local = self.alloc_local(Ty::Usize);
                    self.push_stmt(MirStmt::Assign(
                        idx_local,
                        Rvalue::Use(Operand::IntConst(0, Ty::Usize)),
                    ));
                    let hdr_bb = self.new_block();
                    let body_bb = self.new_block();
                    let done_bb = self.new_block();
                    self.terminate(Terminator::Goto(hdr_bb));

                    self.switch_to(hdr_bb);
                    let cmp = self.alloc_local(Ty::Bool);
                    self.push_stmt(MirStmt::Assign(
                        cmp,
                        Rvalue::Binary {
                            op: BinaryOp::Lt,
                            lhs: Operand::Local(idx_local, Ty::Usize),
                            rhs: Operand::IntConst(count as u128, Ty::Usize),
                            ty: Ty::Bool,
                        },
                    ));
                    self.terminate(Terminator::Branch {
                        cond: Operand::Local(cmp, Ty::Bool),
                        then_bb: body_bb,
                        else_bb: done_bb,
                    });

                    self.switch_to(body_bb);
                    let mut d_p = dst.clone();
                    d_p.projs.push(MirProj::TaggedPayload {
                        enum_idx: *enum_idx,
                    });
                    d_p.projs.push(MirProj::ArrayIndex {
                        elem_ty: chunk_ty.clone(),
                        len: count,
                        index: Operand::Local(idx_local, Ty::Usize),
                    });
                    d_p.ty = chunk_ty.clone();
                    let mut s_p = src.clone();
                    s_p.projs.push(MirProj::TaggedPayload {
                        enum_idx: *enum_idx,
                    });
                    s_p.projs.push(MirProj::ArrayIndex {
                        elem_ty: chunk_ty.clone(),
                        len: count,
                        index: Operand::Local(idx_local, Ty::Usize),
                    });
                    s_p.ty = chunk_ty.clone();
                    let w_tmp = self.alloc_local(chunk_ty.clone());
                    self.push_stmt(MirStmt::Assign(w_tmp, Rvalue::PlaceRead(s_p)));
                    self.push_stmt(MirStmt::PlaceAssign {
                        place: d_p,
                        value: Operand::Local(w_tmp, chunk_ty),
                    });

                    let next_idx = self.alloc_local(Ty::Usize);
                    self.push_stmt(MirStmt::Assign(
                        next_idx,
                        Rvalue::Binary {
                            op: BinaryOp::WrapAdd,
                            lhs: Operand::Local(idx_local, Ty::Usize),
                            rhs: Operand::IntConst(1, Ty::Usize),
                            ty: Ty::Usize,
                        },
                    ));
                    self.push_stmt(MirStmt::Assign(
                        idx_local,
                        Rvalue::Use(Operand::Local(next_idx, Ty::Usize)),
                    ));
                    self.terminate(Terminator::Goto(hdr_bb));
                    self.switch_to(done_bb);
                }
            }
            _ => {
                let tmp = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(tmp, Rvalue::PlaceRead(src)));
                self.push_stmt(MirStmt::PlaceAssign {
                    place: dst,
                    value: Operand::Local(tmp, ty.clone()),
                });
            }
        }
    }

    fn is_zero_const_expr(&self, id: ExprId) -> bool {
        match &self.ast.expr(id).kind {
            ExprKind::IntLit(0) | ExprKind::BoolLit(false) => true,
            ExprKind::ArrayRepeat { value, .. } => self.is_zero_const_expr(*value),
            ExprKind::ArrayLit(elems) => elems.iter().all(|&e| self.is_zero_const_expr(e)),
            _ => false,
        }
    }

    fn lower_zero_place(&mut self, dst: MirPlace, ty: &Ty) {
        match ty {
            Ty::Unit | Ty::Never | Ty::Error => {}
            Ty::Bool | Ty::Atomic(AtomicKind::Bool) => {
                self.push_stmt(MirStmt::PlaceAssign {
                    place: dst,
                    value: Operand::BoolConst(false),
                });
            }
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
            | Ty::MmioHandle(_)
            | Ty::Atomic(_) => {
                self.push_stmt(MirStmt::PlaceAssign {
                    place: dst,
                    value: Operand::IntConst(0, ty.clone()),
                });
            }
            Ty::F32 | Ty::F64 => {
                self.push_stmt(MirStmt::PlaceAssign {
                    place: dst,
                    value: Operand::FloatConst(0.0, ty.clone()),
                });
            }
            Ty::Ptr { .. } => {
                let z = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(
                    z,
                    Rvalue::Cast {
                        operand: Operand::IntConst(0, Ty::Usize),
                        from: Ty::Usize,
                        to: ty.clone(),
                    },
                ));
                self.push_stmt(MirStmt::PlaceAssign {
                    place: dst,
                    value: Operand::Local(z, ty.clone()),
                });
            }
            Ty::Slice {
                mutable,
                volatile,
                elem,
            } => {
                let pty = Ty::Ptr {
                    mutable: *mutable,
                    volatile: *volatile,
                    elem: elem.clone(),
                };
                let p = self.alloc_local(pty.clone());
                self.push_stmt(MirStmt::Assign(
                    p,
                    Rvalue::Cast {
                        operand: Operand::IntConst(0, Ty::Usize),
                        from: Ty::Usize,
                        to: pty.clone(),
                    },
                ));
                let sl = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(
                    sl,
                    Rvalue::MakeSlice {
                        ptr: Operand::Local(p, pty),
                        len: Operand::IntConst(0, Ty::Usize),
                    },
                ));
                self.push_stmt(MirStmt::PlaceAssign {
                    place: dst,
                    value: Operand::Local(sl, ty.clone()),
                });
            }
            Ty::MaybeUninit(inner) => {
                let mut d_in = dst;
                d_in.ty = inner.as_ref().clone();
                self.lower_zero_place(d_in, inner);
            }
            Ty::Struct(struct_idx) => {
                let fields: Vec<Ty> = self.checked.structs[*struct_idx]
                    .fields
                    .iter()
                    .map(|(_, t)| t.clone())
                    .collect();
                for (fi, fty) in fields.into_iter().enumerate() {
                    let mut df = dst.clone();
                    df.projs.push(MirProj::Field {
                        struct_idx: *struct_idx,
                        field_idx: fi,
                        field_ty: fty.clone(),
                    });
                    df.ty = fty.clone();
                    self.lower_zero_place(df, &fty);
                }
            }
            Ty::Enum(enum_idx) => {
                let en = &self.checked.enums[*enum_idx];
                if en.is_tagged {
                    let tag_ty = en.backing_ty.clone();
                    let (chunk_ty, count) = tagged_payload_chunk(en.payload_size, en.payload_align);
                    let mut d_tag = dst.clone();
                    d_tag.projs.push(MirProj::TaggedTag {
                        enum_idx: *enum_idx,
                    });
                    d_tag.ty = tag_ty.clone();
                    self.push_stmt(MirStmt::PlaceAssign {
                        place: d_tag,
                        value: Operand::IntConst(0, tag_ty),
                    });
                    let mut d_pay = dst;
                    d_pay.projs.push(MirProj::TaggedPayload {
                        enum_idx: *enum_idx,
                    });
                    let pay_ty = Ty::Array {
                        elem: Box::new(chunk_ty.clone()),
                        len: count,
                    };
                    d_pay.ty = pay_ty.clone();
                    self.lower_zero_place(d_pay, &pay_ty);
                } else {
                    self.push_stmt(MirStmt::PlaceAssign {
                        place: dst,
                        value: Operand::IntConst(0, ty.clone()),
                    });
                }
            }
            Ty::Array { elem, len } => {
                let idx_local = self.alloc_local(Ty::Usize);
                self.push_stmt(MirStmt::Assign(
                    idx_local,
                    Rvalue::Use(Operand::IntConst(0, Ty::Usize)),
                ));
                let cond_bb = self.new_block();
                let body_bb = self.new_block();
                let exit_bb = self.new_block();
                self.terminate(Terminator::Goto(cond_bb));

                self.switch_to(cond_bb);
                let cmp = self.alloc_local(Ty::Bool);
                self.push_stmt(MirStmt::Assign(
                    cmp,
                    Rvalue::Binary {
                        op: BinaryOp::Lt,
                        lhs: Operand::Local(idx_local, Ty::Usize),
                        rhs: Operand::IntConst(*len as u128, Ty::Usize),
                        ty: Ty::Usize,
                    },
                ));
                self.terminate(Terminator::Branch {
                    cond: Operand::Local(cmp, Ty::Bool),
                    then_bb: body_bb,
                    else_bb: exit_bb,
                });

                self.switch_to(body_bb);
                let mut elem_place = dst;
                elem_place.projs.push(MirProj::ArrayIndex {
                    elem_ty: elem.as_ref().clone(),
                    len: *len,
                    index: Operand::Local(idx_local, Ty::Usize),
                });
                elem_place.ty = elem.as_ref().clone();
                self.lower_zero_place(elem_place, elem);
                let next = self.alloc_local(Ty::Usize);
                self.push_stmt(MirStmt::Assign(
                    next,
                    Rvalue::Binary {
                        op: BinaryOp::WrapAdd,
                        lhs: Operand::Local(idx_local, Ty::Usize),
                        rhs: Operand::IntConst(1, Ty::Usize),
                        ty: Ty::Usize,
                    },
                ));
                self.push_stmt(MirStmt::Assign(
                    idx_local,
                    Rvalue::Use(Operand::Local(next, Ty::Usize)),
                ));
                self.terminate(Terminator::Goto(cond_bb));

                self.switch_to(exit_bb);
            }
            _ => {}
        }
    }

    fn lower_expr_into_place(&mut self, dst: MirPlace, id: ExprId) {
        self.lower_expr_into_place_with_freshness(dst, id, false);
    }

    fn lower_expr_into_place_with_freshness(&mut self, dst: MirPlace, id: ExprId, dst_fresh: bool) {
        let ty = self.resolved_expr_ty(id);
        match self.checked.expr_res[id.0 as usize].clone() {
            ExprResolution::MaybeUninitUninit(_) => {
                return;
            }
            ExprResolution::MaybeUninitZeroed(inner) => {
                let mut d_in = dst;
                d_in.ty = inner.clone();
                self.lower_zero_place(d_in, &inner);
                return;
            }
            ExprResolution::TaggedEnumInit {
                enum_idx,
                tag,
                payload_ty,
            } => {
                let tag_ty = self.checked.enums[enum_idx].backing_ty.clone();
                let mut tag_place = dst.clone();
                tag_place.projs.push(MirProj::TaggedTag { enum_idx });
                tag_place.ty = tag_ty.clone();
                self.push_stmt(MirStmt::PlaceAssign {
                    place: tag_place,
                    value: Operand::IntConst(tag, tag_ty),
                });
                if let ExprKind::PathCall { args, .. } = &self.ast.expr(id).kind
                    && let Some(&arg_id) = args.first()
                {
                    let mut p_place = dst;
                    p_place.projs.push(MirProj::TaggedPayload { enum_idx });
                    p_place.ty = payload_ty;
                    self.lower_expr_into_place_with_freshness(p_place, arg_id, dst_fresh);
                }
                return;
            }
            ExprResolution::EnumVariant { enum_idx, value }
                if self.checked.enums[enum_idx].is_tagged =>
            {
                let tag_ty = self.checked.enums[enum_idx].backing_ty.clone();
                let mut tag_place = dst;
                tag_place.projs.push(MirProj::TaggedTag { enum_idx });
                tag_place.ty = tag_ty.clone();
                self.push_stmt(MirStmt::PlaceAssign {
                    place: tag_place,
                    value: Operand::IntConst(value, tag_ty),
                });
                return;
            }
            ExprResolution::ImplMethodCall {
                fn_id,
                receiver_place,
                take_addr,
            } => {
                let _ = self.lower_impl_method_call(
                    id,
                    fn_id,
                    receiver_place,
                    take_addr,
                    Some((dst, dst_fresh)),
                );
                return;
            }
            ExprResolution::TryOp {
                src_enum_idx,
                ok_tag,
                ok_ty,
                err_payload_ty,
                ret_enum_idx,
                ret_err_tag,
            } if self.is_aggregate_ty(&ok_ty) => {
                let _ = self.lower_try_op(
                    id,
                    src_enum_idx,
                    ok_tag,
                    ok_ty,
                    err_payload_ty,
                    ret_enum_idx,
                    ret_err_tag,
                    Some((dst, dst_fresh)),
                );
                return;
            }
            ExprResolution::MaybeUninitMethod {
                method: MaybeUninitMethod::AssumeInit,
                inner_ty,
                receiver_place,
                is_ptr,
            } if self.is_aggregate_ty(&inner_ty) && dst_fresh => {
                let target_place =
                    self.lower_maybe_uninit_place(id, &inner_ty, receiver_place, is_ptr);
                self.lower_copy_place_to_place(dst, target_place, &inner_ty);
                return;
            }
            ExprResolution::None => {
                if let ExprKind::Call { args, .. }
                | ExprKind::NsCall { args, .. }
                | ExprKind::PathCall { args, .. } = &self.ast.expr(id).kind
                    && let Some(&fn_id) = self.checked.call_targets.get(&id)
                {
                    let args = args.clone();
                    let _ = self.lower_direct_call(fn_id, &args, ty, Some((dst, dst_fresh)));
                    return;
                }
            }
            _ => {}
        }
        match &self.ast.expr(id).kind {
            ExprKind::StructLit { .. } | ExprKind::ArrayLit(_) | ExprKind::ArrayRepeat { .. } => {
                self.lower_aggregate_into_place(dst, id, dst_fresh);
            }
            ExprKind::Match { scrutinee, arms } => {
                let scrutinee = *scrutinee;
                let arms = arms.clone();
                let resolved = self.checked.match_exprs[&id].clone();
                if ty == Ty::Unit || ty == Ty::Never {
                    self.lower_match(scrutinee, &arms, &resolved, None);
                } else {
                    self.lower_match(scrutinee, &arms, &resolved, Some((dst, dst_fresh)));
                }
            }
            ExprKind::If {
                cond,
                then_stmts,
                then_tail,
                else_branch,
            } => {
                let cond = *cond;
                let then_stmts = then_stmts.clone();
                let then_tail = *then_tail;
                let else_branch = else_branch.clone();
                let res_dst = if ty != Ty::Unit && ty != Ty::Never {
                    Some((dst, dst_fresh))
                } else {
                    None
                };
                self.lower_if_into_place(cond, &then_stmts, then_tail, &else_branch, res_dst);
            }
            _ => {
                if self.is_aggregate_ty(&ty) {
                    if let Some(src_place) = self.try_lower_expr_as_place(id) {
                        self.lower_copy_place_to_place(dst, src_place, &ty);
                        return;
                    }
                    let can_materialize_proj =
                        matches!(
                            self.checked.expr_res[id.0 as usize],
                            ExprResolution::StructField { .. }
                                | ExprResolution::DerefStructField { .. }
                        ) || (matches!(self.checked.expr_res[id.0 as usize], ExprResolution::None)
                            && matches!(self.ast.expr(id).kind, ExprKind::Index { .. }));
                    if can_materialize_proj {
                        let src_place = self.lower_place_or_materialize(id);
                        self.lower_copy_place_to_place(dst, src_place, &ty);
                        return;
                    }
                }
                let val = self.lower_expr(id);
                if self.is_aggregate_ty(&ty)
                    && let Operand::Local(src_lid, _) = val
                {
                    let src_place = MirPlace {
                        base: MirPlaceBase::Local(src_lid),
                        projs: Vec::new(),
                        ty: ty.clone(),
                        volatile: false,
                    };
                    self.lower_copy_place_to_place(dst, src_place, &ty);
                    return;
                }
                if let MirPlaceBase::Local(lid) = dst.base
                    && dst.projs.is_empty()
                {
                    self.push_stmt(MirStmt::Assign(lid, Rvalue::Use(val)));
                } else {
                    self.push_stmt(MirStmt::PlaceAssign {
                        place: dst,
                        value: val,
                    });
                }
            }
        }
    }

    fn lower_if_into_place(
        &mut self,
        cond: ExprId,
        then_stmts: &[StmtId],
        then_tail: Option<ExprId>,
        else_branch: &Option<IfElseExpr>,
        result_dst: Option<(MirPlace, bool)>,
    ) {
        let c = self.lower_expr(cond);
        let then_bb = self.new_block();
        let else_bb = self.new_block();
        let merge_bb = self.new_block();

        self.terminate(Terminator::Branch {
            cond: c,
            then_bb,
            else_bb,
        });

        self.switch_to(then_bb);
        let then_mark = self.scope_actions.len();
        self.scopes.push(HashMap::new());
        self.lower_stmts(then_stmts);
        if !self.cur_terminated
            && let Some(t) = then_tail
        {
            if let Some((ref dst, fresh)) = result_dst {
                self.lower_expr_into_place_with_freshness(dst.clone(), t, fresh);
            } else {
                let _ = self.lower_expr(t);
            }
        }
        if !self.cur_terminated {
            self.run_scope_actions_from(then_mark);
        }
        self.scope_actions.truncate(then_mark);
        self.scopes.pop();
        let then_live = !self.cur_terminated;
        if then_live {
            self.terminate(Terminator::Goto(merge_bb));
        }

        self.switch_to(else_bb);
        match else_branch {
            Some(IfElseExpr::Block { stmts, tail }) => {
                let else_mark = self.scope_actions.len();
                self.scopes.push(HashMap::new());
                self.lower_stmts(stmts);
                if !self.cur_terminated
                    && let Some(t) = tail
                {
                    if let Some((ref dst, fresh)) = result_dst {
                        self.lower_expr_into_place_with_freshness(dst.clone(), *t, fresh);
                    } else {
                        let _ = self.lower_expr(*t);
                    }
                }
                if !self.cur_terminated {
                    self.run_scope_actions_from(else_mark);
                }
                self.scope_actions.truncate(else_mark);
                self.scopes.pop();
            }
            Some(IfElseExpr::If(nested_id)) => {
                if let Some((ref dst, fresh)) = result_dst {
                    self.lower_expr_into_place_with_freshness(dst.clone(), *nested_id, fresh);
                } else {
                    let _ = self.lower_expr(*nested_id);
                }
            }
            None => {}
        }
        let else_live = !self.cur_terminated;
        if else_live {
            self.terminate(Terminator::Goto(merge_bb));
        }

        self.switch_to(merge_bb);
        if !then_live && !else_live {
            self.terminate(Terminator::Unreachable);
        }
    }

    fn lower_match(
        &mut self,
        scrutinee: ExprId,
        arms: &[MatchArm],
        resolved: &ResolvedMatch,
        result_dst: Option<(MirPlace, bool)>,
    ) {
        let scrut_ty = resolved.scrutinee_ty.clone();
        let tagged_enum_idx = match scrut_ty {
            Ty::Enum(idx) if self.checked.enums[idx].is_tagged => Some(idx),
            _ => None,
        };
        let (scrut_val, tagged_scrut_place) = if let Some(enum_idx) = tagged_enum_idx {
            let place = if let Some(p) = self.try_lower_expr_as_place(scrutinee) {
                p
            } else {
                let sl = self.alloc_local(scrut_ty.clone());
                let p = MirPlace {
                    base: MirPlaceBase::Local(sl),
                    projs: Vec::new(),
                    ty: scrut_ty.clone(),
                    volatile: false,
                };
                self.lower_expr_into_place_with_freshness(p.clone(), scrutinee, true);
                p
            };
            let tag_ty = self.checked.enums[enum_idx].backing_ty.clone();
            let mut tag_place = place.clone();
            tag_place.projs.push(MirProj::TaggedTag { enum_idx });
            tag_place.ty = tag_ty.clone();
            let tag_lid = self.alloc_local(tag_ty.clone());
            self.push_stmt(MirStmt::Assign(tag_lid, Rvalue::PlaceRead(tag_place)));
            (Operand::Local(tag_lid, tag_ty), Some((enum_idx, place)))
        } else {
            let scrut_op = self.lower_expr(scrutinee);
            let scrut_local = self.alloc_local(scrut_ty.clone());
            self.push_stmt(MirStmt::Assign(scrut_local, Rvalue::Use(scrut_op)));
            (Operand::Local(scrut_local, scrut_ty.clone()), None)
        };

        let arm_bbs: Vec<BlockId> = (0..arms.len()).map(|_| self.new_block()).collect();
        let merge_bb = self.new_block();

        let mut switch_targets: Vec<(u128, BlockId)> = Vec::new();
        let mut seen_switch_vals: HashSet<u128> = HashSet::new();
        let mut large_ranges: Vec<(i128, i128, bool, BlockId)> = Vec::new();
        let mut wildcard_bb: Option<BlockId> = None;

        let scrut_bits = scrut_ty.int_bits_for(self.ptr_bits).unwrap_or(64);
        let scrut_mask = if scrut_bits == 64 {
            u64::MAX as u128
        } else {
            (1u128 << scrut_bits) - 1
        };
        let scrut_signed = scrut_ty.is_signed();

        let covered_by_large_range = |val: i128, ranges: &[(i128, i128, bool, BlockId)]| -> bool {
            ranges.iter().any(|&(lo, hi, _, _)| lo <= val && val <= hi)
        };

        for (i, r_arm) in resolved.arms.iter().enumerate() {
            let target_bb = arm_bbs[i];
            for pat in &r_arm.patterns {
                match pat {
                    ResolvedPattern::Wildcard => {
                        if wildcard_bb.is_none() {
                            wildcard_bb = Some(target_bb);
                        }
                    }
                    ResolvedPattern::Value(raw) => {
                        let raw_masked = *raw & scrut_mask;
                        let val_i128 = if scrut_signed {
                            let shift = 128 - scrut_bits;
                            ((raw_masked << shift) as i128) >> shift
                        } else {
                            raw_masked as i128
                        };
                        if !covered_by_large_range(val_i128, &large_ranges)
                            && seen_switch_vals.insert(*raw)
                        {
                            switch_targets.push((*raw, target_bb));
                        }
                    }
                    ResolvedPattern::Range { lo, hi, signed } => {
                        let span_len = (*hi - *lo) + 1;
                        if span_len <= 16 {
                            for v in *lo..=*hi {
                                if covered_by_large_range(v, &large_ranges) {
                                    continue;
                                }
                                let raw = (v as u128) & scrut_mask;
                                if seen_switch_vals.insert(raw) {
                                    switch_targets.push((raw, target_bb));
                                }
                            }
                        } else {
                            large_ranges.push((*lo, *hi, *signed, target_bb));
                        }
                    }
                }
            }
        }

        let fallback_bb = match wildcard_bb {
            Some(wbb) => wbb,
            None => {
                let unreach = self.new_block();
                let saved = self.cur_bb;
                let saved_term = self.cur_terminated;
                self.switch_to(unreach);
                self.terminate(Terminator::Unreachable);
                self.cur_bb = saved;
                self.cur_terminated = saved_term;
                unreach
            }
        };

        let otherwise_bb = if large_ranges.is_empty() {
            fallback_bb
        } else {
            self.new_block()
        };

        self.terminate(Terminator::Switch {
            value: scrut_val.clone(),
            targets: switch_targets,
            otherwise: otherwise_bb,
        });

        // Emit compact range-check chain for large ranges (>16 values)
        if !large_ranges.is_empty() {
            let mut cur_check_bb = otherwise_bb;
            for (idx, (lo, hi, _signed, target_bb)) in large_ranges.iter().enumerate() {
                let next_bb = if idx + 1 < large_ranges.len() {
                    self.new_block()
                } else {
                    fallback_bb
                };
                self.switch_to(cur_check_bb);
                let lo_ok = self.alloc_local(Ty::Bool);
                self.push_stmt(MirStmt::Assign(
                    lo_ok,
                    Rvalue::Binary {
                        op: BinaryOp::Ge,
                        lhs: scrut_val.clone(),
                        rhs: Operand::IntConst((*lo as u128) & scrut_mask, scrut_ty.clone()),
                        ty: Ty::Bool,
                    },
                ));
                let hi_check_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: Operand::Local(lo_ok, Ty::Bool),
                    then_bb: hi_check_bb,
                    else_bb: next_bb,
                });

                self.switch_to(hi_check_bb);
                let hi_ok = self.alloc_local(Ty::Bool);
                self.push_stmt(MirStmt::Assign(
                    hi_ok,
                    Rvalue::Binary {
                        op: BinaryOp::Le,
                        lhs: scrut_val.clone(),
                        rhs: Operand::IntConst((*hi as u128) & scrut_mask, scrut_ty.clone()),
                        ty: Ty::Bool,
                    },
                ));
                self.terminate(Terminator::Branch {
                    cond: Operand::Local(hi_ok, Ty::Bool),
                    then_bb: *target_bb,
                    else_bb: next_bb,
                });

                cur_check_bb = next_bb;
            }
        }

        let mut any_live = false;
        for (i, arm) in arms.iter().enumerate() {
            self.switch_to(arm_bbs[i]);
            self.scopes.push(HashMap::new());
            if let (Some((enum_idx, splace)), Some((bsym, bty))) =
                (&tagged_scrut_place, &resolved.arms[i].binding)
            {
                let bind_lid = self.alloc_local(bty.clone());
                let dst = MirPlace {
                    base: MirPlaceBase::Local(bind_lid),
                    projs: Vec::new(),
                    ty: bty.clone(),
                    volatile: false,
                };
                let mut src = splace.clone();
                src.projs.push(MirProj::TaggedPayload {
                    enum_idx: *enum_idx,
                });
                src.ty = bty.clone();
                self.lower_copy_place_to_place(dst, src, bty);
                self.scopes
                    .last_mut()
                    .unwrap()
                    .insert(*bsym, LocalBinding::Local(bind_lid, bty.clone()));
            }
            match &arm.body {
                MatchBody::Expr(e) => {
                    if let Some((ref dst, fresh)) = result_dst {
                        self.lower_expr_into_place_with_freshness(dst.clone(), *e, fresh);
                    } else {
                        let _ = self.lower_expr(*e);
                    }
                }
                MatchBody::Block { stmts, tail } => {
                    let arm_mark = self.scope_actions.len();
                    self.lower_stmts(stmts);
                    if !self.cur_terminated
                        && let Some(t) = *tail
                    {
                        if let Some((ref dst, fresh)) = result_dst {
                            self.lower_expr_into_place_with_freshness(dst.clone(), t, fresh);
                        } else {
                            let _ = self.lower_expr(t);
                        }
                    }
                    if !self.cur_terminated {
                        self.run_scope_actions_from(arm_mark);
                    }
                    self.scope_actions.truncate(arm_mark);
                }
            }
            self.scopes.pop();
            if !self.cur_terminated {
                any_live = true;
                self.terminate(Terminator::Goto(merge_bb));
            }
        }

        self.switch_to(merge_bb);
        if !any_live {
            self.terminate(Terminator::Unreachable);
        }
    }

    fn lower_expr(&mut self, id: ExprId) -> Operand {
        let raw_ty = self.checked.expr_types[id.0 as usize].clone();
        let ty = if raw_ty == Ty::IntLit {
            Ty::U64
        } else {
            raw_ty
        };

        match self.checked.expr_res[id.0 as usize].clone() {
            ExprResolution::FnValue(fid) => {
                let sym = self.checked.fn_sigs[fid].link_name.clone();
                return Operand::FnAddr(sym, ty);
            }
            ExprResolution::IndirectCall { target, ret_ty, .. } => {
                let args: Vec<ExprId> = match &self.ast.expr(id).kind {
                    ExprKind::Call { args, .. }
                    | ExprKind::NsCall { args, .. }
                    | ExprKind::MethodCall { args, .. }
                    | ExprKind::IndirectCall { args, .. } => args.clone(),
                    _ => Vec::new(),
                };
                let callee_op = match target {
                    IndirectCallTarget::Expr(ce) => self.lower_expr(ce),
                    IndirectCallTarget::Local(sym) => match self.lookup_binding(sym) {
                        LocalBinding::Local(lid, vty) => Operand::Local(lid, vty),
                        LocalBinding::ConstStatic(sid, vty) => {
                            let place = MirPlace {
                                base: MirPlaceBase::Static(sid),
                                projs: Vec::new(),
                                ty: vty.clone(),
                                volatile: false,
                            };
                            let lid = self.alloc_local(vty.clone());
                            self.push_stmt(MirStmt::Assign(lid, Rvalue::PlaceRead(place)));
                            Operand::Local(lid, vty)
                        }
                        LocalBinding::SretPtr(_, _) => {
                            unreachable!("sret aggregate cannot be fn ptr")
                        }
                    },
                    IndirectCallTarget::Static(sid) => {
                        let vty = self.checked.statics[sid].ty.clone();
                        let place = MirPlace {
                            base: MirPlaceBase::Static(sid),
                            projs: Vec::new(),
                            ty: vty.clone(),
                            volatile: false,
                        };
                        let lid = self.alloc_local(vty.clone());
                        self.push_stmt(MirStmt::Assign(lid, Rvalue::PlaceRead(place)));
                        Operand::Local(lid, vty)
                    }
                    IndirectCallTarget::StructField {
                        receiver_place,
                        receiver_expr,
                        struct_idx,
                        field_idx,
                        is_ptr,
                    } => {
                        let fty = self.checked.structs[struct_idx].fields[field_idx].1.clone();
                        let mut mp = if is_ptr {
                            let ptr_op = if let Some(rp) = receiver_place {
                                let p = self.lower_resolved_place(&rp);
                                let lid = self.alloc_local(p.ty.clone());
                                self.push_stmt(MirStmt::Assign(lid, Rvalue::PlaceRead(p.clone())));
                                Operand::Local(lid, p.ty)
                            } else {
                                self.lower_expr(receiver_expr.unwrap())
                            };
                            MirPlace {
                                base: MirPlaceBase::Ptr(ptr_op),
                                projs: Vec::new(),
                                ty: Ty::Struct(struct_idx),
                                volatile: false,
                            }
                        } else if let Some(rp) = receiver_place {
                            self.lower_resolved_place(&rp)
                        } else {
                            self.lower_place_or_materialize(receiver_expr.unwrap())
                        };
                        mp.projs.push(MirProj::Field {
                            struct_idx,
                            field_idx,
                            field_ty: fty.clone(),
                        });
                        mp.ty = fty.clone();
                        let lid = self.alloc_local(fty.clone());
                        self.push_stmt(MirStmt::Assign(lid, Rvalue::PlaceRead(mp)));
                        Operand::Local(lid, fty)
                    }
                };
                let lowered_args: Vec<Operand> = args.iter().map(|&a| self.lower_expr(a)).collect();
                if ret_ty == Ty::Unit || ret_ty == Ty::Never {
                    self.push_stmt(MirStmt::IndirectCallVoid {
                        callee: callee_op,
                        args: lowered_args,
                    });
                    if ret_ty == Ty::Never {
                        self.terminate(Terminator::Unreachable);
                    }
                    return Operand::IntConst(0, Ty::Unit);
                }
                let lid = self.alloc_local(ret_ty.clone());
                self.push_stmt(MirStmt::Assign(
                    lid,
                    Rvalue::IndirectCall {
                        callee: callee_op,
                        args: lowered_args,
                        ret_ty: ret_ty.clone(),
                    },
                ));
                return Operand::Local(lid, ret_ty);
            }
            ExprResolution::MmioRead { loc, width } => {
                let addr = self.lower_mmio_location(&loc);
                let lid = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(lid, Rvalue::MmioRead { addr, width }));
                return Operand::Local(lid, ty);
            }
            ExprResolution::MmioBitfieldRead {
                loc,
                width,
                lo,
                hi,
                is_single_bit,
            } => {
                let addr = self.lower_mmio_location(&loc);
                let lid = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(
                    lid,
                    Rvalue::MmioBitfieldRead {
                        addr,
                        width,
                        lo,
                        hi,
                        is_single_bit,
                    },
                ));
                return Operand::Local(lid, ty);
            }
            ExprResolution::MmioAtDynamic { required_align } => {
                let ExprKind::MmioAt { addr, .. } = self.ast.expr(id).kind else {
                    unreachable!();
                };
                let addr_op = self.lower_expr(addr);
                if required_align > 1 {
                    let rem = self.alloc_local(Ty::Usize);
                    self.push_stmt(MirStmt::Assign(
                        rem,
                        Rvalue::Binary {
                            op: BinaryOp::BitAnd,
                            lhs: addr_op.clone(),
                            rhs: Operand::IntConst((required_align - 1) as u128, Ty::Usize),
                            ty: Ty::Usize,
                        },
                    ));
                    let bad = self.alloc_local(Ty::Bool);
                    self.push_stmt(MirStmt::Assign(
                        bad,
                        Rvalue::Binary {
                            op: BinaryOp::Ne,
                            lhs: Operand::Local(rem, Ty::Usize),
                            rhs: Operand::IntConst(0, Ty::Usize),
                            ty: Ty::Bool,
                        },
                    ));
                    let trap_bb = self.new_block();
                    let ok_bb = self.new_block();
                    self.terminate(Terminator::Branch {
                        cond: Operand::Local(bad, Ty::Bool),
                        then_bb: trap_bb,
                        else_bb: ok_bb,
                    });
                    self.switch_to(trap_bb);
                    self.push_stmt(MirStmt::Trap);
                    self.terminate(Terminator::Unreachable);
                    self.switch_to(ok_bb);
                }
                let lid = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(lid, Rvalue::Use(addr_op)));
                return Operand::Local(lid, ty);
            }
            ExprResolution::ConstInt(val) => {
                return Operand::IntConst(val, ty);
            }
            ExprResolution::EnumVariant { enum_idx, value } => {
                if self.checked.enums[enum_idx].is_tagged {
                    let lid = self.alloc_local(Ty::Enum(enum_idx));
                    let tag_ty = self.checked.enums[enum_idx].backing_ty.clone();
                    let tag_place = MirPlace {
                        base: MirPlaceBase::Local(lid),
                        projs: vec![MirProj::TaggedTag { enum_idx }],
                        ty: tag_ty.clone(),
                        volatile: false,
                    };
                    self.push_stmt(MirStmt::PlaceAssign {
                        place: tag_place,
                        value: Operand::IntConst(value, tag_ty),
                    });
                    return Operand::Local(lid, Ty::Enum(enum_idx));
                }
                return Operand::IntConst(value, Ty::Enum(enum_idx));
            }
            ExprResolution::TaggedEnumInit {
                enum_idx,
                tag,
                payload_ty,
            } => {
                let lid = self.alloc_local(Ty::Enum(enum_idx));
                let tag_ty = self.checked.enums[enum_idx].backing_ty.clone();
                let tag_place = MirPlace {
                    base: MirPlaceBase::Local(lid),
                    projs: vec![MirProj::TaggedTag { enum_idx }],
                    ty: tag_ty.clone(),
                    volatile: false,
                };
                self.push_stmt(MirStmt::PlaceAssign {
                    place: tag_place,
                    value: Operand::IntConst(tag, tag_ty),
                });
                if let ExprKind::PathCall { args, .. } = &self.ast.expr(id).kind
                    && let Some(&arg_id) = args.first()
                {
                    let p_place = MirPlace {
                        base: MirPlaceBase::Local(lid),
                        projs: vec![MirProj::TaggedPayload { enum_idx }],
                        ty: payload_ty,
                        volatile: false,
                    };
                    self.lower_expr_into_place(p_place, arg_id);
                }
                return Operand::Local(lid, Ty::Enum(enum_idx));
            }
            ExprResolution::MaybeUninitUninit(inner) => {
                let ty = Ty::MaybeUninit(Box::new(inner));
                let lid = self.alloc_local(ty.clone());
                return Operand::Local(lid, ty);
            }
            ExprResolution::MaybeUninitZeroed(inner) => {
                let ty = Ty::MaybeUninit(Box::new(inner.clone()));
                let lid = self.alloc_local(ty.clone());
                let dst = MirPlace {
                    base: MirPlaceBase::Local(lid),
                    projs: Vec::new(),
                    ty: inner.clone(),
                    volatile: false,
                };
                self.lower_zero_place(dst, &inner);
                return Operand::Local(lid, ty);
            }
            ExprResolution::MaybeUninitMethod {
                method,
                inner_ty,
                receiver_place,
                is_ptr,
            } => {
                let target_place =
                    self.lower_maybe_uninit_place(id, &inner_ty, receiver_place, is_ptr);
                let explicit_args = match &self.ast.expr(id).kind {
                    ExprKind::NsCall { args, .. } | ExprKind::MethodCall { args, .. } => args,
                    _ => unreachable!(),
                };
                return match method {
                    MaybeUninitMethod::Write => {
                        self.lower_expr_into_place(target_place, explicit_args[0]);
                        Operand::IntConst(0, Ty::Unit)
                    }
                    MaybeUninitMethod::AssumeInit => {
                        let lid = self.alloc_local(inner_ty.clone());
                        let dst = MirPlace {
                            base: MirPlaceBase::Local(lid),
                            projs: Vec::new(),
                            ty: inner_ty.clone(),
                            volatile: false,
                        };
                        self.lower_copy_place_to_place(dst, target_place, &inner_ty);
                        Operand::Local(lid, inner_ty)
                    }
                    MaybeUninitMethod::AsPtr | MaybeUninitMethod::AsMutPtr => {
                        let res_ty = self.resolved_expr_ty(id);
                        let lid = self.alloc_local(res_ty.clone());
                        self.push_stmt(MirStmt::Assign(lid, Rvalue::AddrOf(target_place)));
                        Operand::Local(lid, res_ty)
                    }
                };
            }
            ExprResolution::TryOp {
                src_enum_idx,
                ok_tag,
                ok_ty,
                err_payload_ty,
                ret_enum_idx,
                ret_err_tag,
            } => {
                return self.lower_try_op(
                    id,
                    src_enum_idx,
                    ok_tag,
                    ok_ty,
                    err_payload_ty,
                    ret_enum_idx,
                    ret_err_tag,
                    None,
                );
            }
            ExprResolution::ImplMethodCall {
                fn_id,
                receiver_place,
                take_addr,
            } => {
                return self.lower_impl_method_call(id, fn_id, receiver_place, take_addr, None);
            }
            ExprResolution::AddrOf(rp) => {
                let mp = self.lower_resolved_place(&rp);
                let lid = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(lid, Rvalue::AddrOf(mp)));
                return Operand::Local(lid, ty);
            }
            ExprResolution::StructBitfieldRead {
                struct_idx,
                width,
                lo,
                hi,
                is_single_bit,
                deref,
            } => {
                let ExprKind::Field { base, .. } = &self.ast.expr(id).kind else {
                    unreachable!();
                };
                let reg_ty = Ty::from_reg_width(width);
                let raw_place = if deref {
                    let volatile =
                        matches!(self.resolved_expr_ty(*base), Ty::Ptr { volatile: true, .. });
                    let ptr_op = self.lower_expr(*base);
                    MirPlace {
                        base: MirPlaceBase::Ptr(ptr_op),
                        projs: vec![MirProj::Field {
                            struct_idx,
                            field_idx: 0,
                            field_ty: reg_ty.clone(),
                        }],
                        ty: reg_ty.clone(),
                        volatile,
                    }
                } else {
                    let mut bp = self.lower_place_or_materialize(*base);
                    bp.projs.push(MirProj::Field {
                        struct_idx,
                        field_idx: 0,
                        field_ty: reg_ty.clone(),
                    });
                    bp.ty = reg_ty.clone();
                    bp
                };
                let raw_lid = self.alloc_local(reg_ty.clone());
                self.push_stmt(MirStmt::Assign(raw_lid, Rvalue::PlaceRead(raw_place)));
                let shifted = self.alloc_local(reg_ty.clone());
                self.push_stmt(MirStmt::Assign(
                    shifted,
                    Rvalue::Binary {
                        op: BinaryOp::Shr,
                        lhs: Operand::Local(raw_lid, reg_ty.clone()),
                        rhs: Operand::IntConst(lo as u128, reg_ty.clone()),
                        ty: reg_ty.clone(),
                    },
                ));
                let bf_bits = (hi - lo) as u32 + 1;
                let fmask: u128 = if bf_bits >= 64 {
                    u64::MAX as u128
                } else {
                    (1u128 << bf_bits) - 1
                };
                let masked = self.alloc_local(reg_ty.clone());
                self.push_stmt(MirStmt::Assign(
                    masked,
                    Rvalue::Binary {
                        op: BinaryOp::BitAnd,
                        lhs: Operand::Local(shifted, reg_ty.clone()),
                        rhs: Operand::IntConst(fmask, reg_ty.clone()),
                        ty: reg_ty.clone(),
                    },
                ));
                if is_single_bit {
                    let b = self.alloc_local(Ty::Bool);
                    self.push_stmt(MirStmt::Assign(
                        b,
                        Rvalue::Binary {
                            op: BinaryOp::Ne,
                            lhs: Operand::Local(masked, reg_ty.clone()),
                            rhs: Operand::IntConst(0, reg_ty),
                            ty: Ty::Bool,
                        },
                    ));
                    return Operand::Local(b, Ty::Bool);
                }
                return Operand::Local(masked, reg_ty);
            }
            ExprResolution::BitIntrinsic(op) => {
                if let ExprKind::Call { args, .. } = &self.ast.expr(id).kind {
                    let operand = self.lower_expr(args[0]);
                    let lid = self.alloc_local(ty.clone());
                    self.push_stmt(MirStmt::Assign(
                        lid,
                        Rvalue::BitIntrinsic {
                            op,
                            operand,
                            ty: ty.clone(),
                        },
                    ));
                    return Operand::Local(lid, ty);
                }
            }
            ExprResolution::RotIntrinsic(op) => {
                if let ExprKind::Call { args, .. } = &self.ast.expr(id).kind {
                    let value = self.lower_expr(args[0]);
                    let shift = self.lower_expr(args[1]);
                    let lid = self.alloc_local(ty.clone());
                    self.push_stmt(MirStmt::Assign(
                        lid,
                        Rvalue::RotIntrinsic {
                            op,
                            value,
                            shift,
                            ty: ty.clone(),
                        },
                    ));
                    return Operand::Local(lid, ty);
                }
            }
            ExprResolution::Barrier(op) => {
                self.push_stmt(MirStmt::Barrier(op));
                return Operand::IntConst(0, Ty::Unit);
            }
            ExprResolution::CacheOp(op) => {
                let args: Vec<ExprId> = match &self.ast.expr(id).kind {
                    ExprKind::Call { args, .. } => args.clone(),
                    _ => Vec::new(),
                };
                let addr = self.lower_expr(args[0]);
                let len = self.lower_expr(args[1]);
                self.push_stmt(MirStmt::CacheOp { op, addr, len });
                return Operand::IntConst(0, Ty::Unit);
            }
            ExprResolution::TlbInvalidateAddr => {
                let args: Vec<ExprId> = match &self.ast.expr(id).kind {
                    ExprKind::Call { args, .. } => args.clone(),
                    _ => Vec::new(),
                };
                let vaddr = self.lower_expr(args[0]);
                self.push_stmt(MirStmt::TlbInvalidateAddr(vaddr));
                return Operand::IntConst(0, Ty::Unit);
            }
            ExprResolution::Assert => {
                let span = self.ast.expr(id).span;
                if let ExprKind::Call { args, .. } = &self.ast.expr(id).kind {
                    let cond = self.lower_expr(args[0]);
                    let ok_bb = self.new_block();
                    let fail_bb = self.new_block();
                    self.terminate(Terminator::Branch {
                        cond,
                        then_bb: ok_bb,
                        else_bb: fail_bb,
                    });
                    self.switch_to(fail_bb);
                    self.push_stmt(MirStmt::AssertFail { span });
                    self.terminate(Terminator::Unreachable);
                    self.switch_to(ok_bb);
                }
                return Operand::IntConst(0, Ty::Unit);
            }
            ExprResolution::AssertEq => {
                let span = self.ast.expr(id).span;
                if let ExprKind::Call { args, .. } = &self.ast.expr(id).kind {
                    let lhs = self.lower_expr(args[0]);
                    let rhs = self.lower_expr(args[1]);
                    let eq_lid = self.alloc_local(Ty::Bool);
                    self.push_stmt(MirStmt::Assign(
                        eq_lid,
                        Rvalue::Binary {
                            op: BinaryOp::Eq,
                            lhs,
                            rhs,
                            ty: Ty::Bool,
                        },
                    ));
                    let ok_bb = self.new_block();
                    let fail_bb = self.new_block();
                    self.terminate(Terminator::Branch {
                        cond: Operand::Local(eq_lid, Ty::Bool),
                        then_bb: ok_bb,
                        else_bb: fail_bb,
                    });
                    self.switch_to(fail_bb);
                    self.push_stmt(MirStmt::AssertFail { span });
                    self.terminate(Terminator::Unreachable);
                    self.switch_to(ok_bb);
                }
                return Operand::IntConst(0, Ty::Unit);
            }
            ExprResolution::ExternSymbol(esid) => {
                return Operand::ExternSymbolAddr(esid);
            }
            ExprResolution::AtomicOp {
                place,
                kind,
                method,
                order,
                fail_order,
            } => {
                let args: Vec<ExprId> = match &self.ast.expr(id).kind {
                    ExprKind::NsCall { args, .. } | ExprKind::MethodCall { args, .. } => {
                        args.clone()
                    }
                    _ => Vec::new(),
                };
                let mp = self.lower_resolved_place(&place);
                match method {
                    AtomicMethod::Load => {
                        let lid = self.alloc_local(ty.clone());
                        self.push_stmt(MirStmt::Assign(
                            lid,
                            Rvalue::AtomicLoad {
                                place: mp,
                                kind,
                                order,
                            },
                        ));
                        return Operand::Local(lid, ty);
                    }
                    AtomicMethod::Store => {
                        let v = self.lower_expr(args[0]);
                        self.push_stmt(MirStmt::AtomicStore {
                            place: mp,
                            kind,
                            value: v,
                            order,
                        });
                        return Operand::IntConst(0, Ty::Unit);
                    }
                    AtomicMethod::Swap
                    | AtomicMethod::Add
                    | AtomicMethod::Sub
                    | AtomicMethod::Or
                    | AtomicMethod::And => {
                        let v = self.lower_expr(args[0]);
                        let lid = self.alloc_local(ty.clone());
                        self.push_stmt(MirStmt::Assign(
                            lid,
                            Rvalue::AtomicRmw {
                                place: mp,
                                kind,
                                op: method,
                                value: v,
                                order,
                            },
                        ));
                        return Operand::Local(lid, ty);
                    }
                    AtomicMethod::Cas => {
                        let exp = self.lower_expr(args[0]);
                        let new_v = self.lower_expr(args[1]);
                        let lid = self.alloc_local(Ty::Bool);
                        self.push_stmt(MirStmt::Assign(
                            lid,
                            Rvalue::AtomicCas {
                                place: mp,
                                kind,
                                expected: exp,
                                new: new_v,
                                order,
                                fail_order,
                            },
                        ));
                        return Operand::Local(lid, Ty::Bool);
                    }
                }
            }
            ExprResolution::Slice {
                base_place,
                elem_ty,
                array_len,
                is_ptr,
                ..
            } => {
                let ExprKind::Slice { base, start, end } = self.ast.expr(id).kind else {
                    unreachable!();
                };
                let (mutable, volatile) = match &ty {
                    Ty::Slice {
                        mutable, volatile, ..
                    } => (*mutable, *volatile),
                    _ => (false, false),
                };
                let ptr_ty = Ty::Ptr {
                    mutable,
                    volatile,
                    elem: Box::new(elem_ty.clone()),
                };
                let (base_ptr, base_len) = if is_ptr {
                    let p_op = self.lower_expr(base);
                    (p_op, None)
                } else if let Some(len) = array_len {
                    let arr_place = if let Some(rp) = base_place {
                        self.lower_resolved_place(&rp)
                    } else {
                        let tmp = self.alloc_local(Ty::Array {
                            elem: Box::new(elem_ty.clone()),
                            len,
                        });
                        let p = MirPlace {
                            base: MirPlaceBase::Local(tmp),
                            projs: Vec::new(),
                            ty: Ty::Array {
                                elem: Box::new(elem_ty.clone()),
                                len,
                            },
                            volatile: false,
                        };
                        self.lower_expr_into_place(p.clone(), base);
                        p
                    };
                    let mut elem0 = arr_place;
                    elem0.projs.push(MirProj::ArrayIndex {
                        elem_ty: elem_ty.clone(),
                        len,
                        index: Operand::IntConst(0, Ty::Usize),
                    });
                    elem0.ty = elem_ty.clone();
                    let ptr_lid = self.alloc_local(ptr_ty.clone());
                    self.push_stmt(MirStmt::Assign(ptr_lid, Rvalue::AddrOf(elem0)));
                    (
                        Operand::Local(ptr_lid, ptr_ty.clone()),
                        Some(Operand::IntConst(len as u128, Ty::Usize)),
                    )
                } else {
                    let s_op = self.lower_expr(base);
                    let s_local = self.alloc_local(s_op.ty());
                    self.push_stmt(MirStmt::Assign(s_local, Rvalue::Use(s_op.clone())));
                    let s_ref = Operand::Local(s_local, s_op.ty());
                    let ptr_lid = self.alloc_local(ptr_ty.clone());
                    self.push_stmt(MirStmt::Assign(ptr_lid, Rvalue::SlicePtr(s_ref.clone())));
                    let len_lid = self.alloc_local(Ty::Usize);
                    self.push_stmt(MirStmt::Assign(len_lid, Rvalue::SliceLen(s_ref)));
                    (
                        Operand::Local(ptr_lid, ptr_ty.clone()),
                        Some(Operand::Local(len_lid, Ty::Usize)),
                    )
                };

                let lo_op = match start {
                    Some(s) => self.lower_expr(s),
                    None => Operand::IntConst(0, Ty::Usize),
                };
                let hi_op = match end {
                    Some(e) => self.lower_expr(e),
                    None => base_len.clone().unwrap_or(Operand::IntConst(0, Ty::Usize)),
                };

                // Dynamic bounds check: trap via `@llvm.trap()` if `(hi > base_len) || lo > hi`
                let check_lo_bb = self.new_block();
                let trap_bb = self.new_block();
                if let Some(blen) = base_len {
                    let ok_hi = self.alloc_local(Ty::Bool);
                    self.push_stmt(MirStmt::Assign(
                        ok_hi,
                        Rvalue::Binary {
                            op: BinaryOp::Le,
                            lhs: hi_op.clone(),
                            rhs: blen,
                            ty: Ty::Bool,
                        },
                    ));
                    self.terminate(Terminator::Branch {
                        cond: Operand::Local(ok_hi, Ty::Bool),
                        then_bb: check_lo_bb,
                        else_bb: trap_bb,
                    });
                } else {
                    self.terminate(Terminator::Goto(check_lo_bb));
                }
                let ok_bb = self.new_block();

                self.switch_to(check_lo_bb);
                let ok_lo = self.alloc_local(Ty::Bool);
                self.push_stmt(MirStmt::Assign(
                    ok_lo,
                    Rvalue::Binary {
                        op: BinaryOp::Le,
                        lhs: lo_op.clone(),
                        rhs: hi_op.clone(),
                        ty: Ty::Bool,
                    },
                ));
                self.terminate(Terminator::Branch {
                    cond: Operand::Local(ok_lo, Ty::Bool),
                    then_bb: ok_bb,
                    else_bb: trap_bb,
                });

                self.switch_to(trap_bb);
                self.push_stmt(MirStmt::Trap);
                self.terminate(Terminator::Unreachable);

                self.switch_to(ok_bb);
                let new_ptr = self.alloc_local(ptr_ty.clone());
                self.push_stmt(MirStmt::Assign(
                    new_ptr,
                    Rvalue::PtrAdd {
                        ptr: base_ptr,
                        index: lo_op.clone(),
                        elem_ty,
                    },
                ));
                let new_len = self.alloc_local(Ty::Usize);
                self.push_stmt(MirStmt::Assign(
                    new_len,
                    Rvalue::Binary {
                        op: BinaryOp::WrapSub,
                        lhs: hi_op,
                        rhs: lo_op,
                        ty: Ty::Usize,
                    },
                ));
                let slice_lid = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(
                    slice_lid,
                    Rvalue::MakeSlice {
                        ptr: Operand::Local(new_ptr, ptr_ty),
                        len: Operand::Local(new_len, Ty::Usize),
                    },
                ));
                return Operand::Local(slice_lid, ty);
            }
            ExprResolution::Static(_)
            | ExprResolution::StructField { .. }
            | ExprResolution::DerefStructField { .. } => {
                let place = self.lower_place_or_materialize(id);
                return self.lower_read_place(place, ty);
            }
            ExprResolution::None | ExprResolution::BitfieldLit { .. } => {}
        }

        match &self.ast.expr(id).kind {
            ExprKind::IntLit(v) => Operand::IntConst(*v, ty),
            ExprKind::FloatLit(v) => {
                let fty = if ty == Ty::FloatLit {
                    if self.checked.ptr_bits < 64 {
                        Ty::F32
                    } else {
                        Ty::F64
                    }
                } else {
                    ty
                };
                Operand::FloatConst(*v, fty)
            }
            ExprKind::BoolLit(b) => Operand::BoolConst(*b),
            ExprKind::StrLit(bytes) => {
                let str_id = self.rodata.len();
                let len = bytes.len();
                self.rodata.push(bytes.clone());
                Operand::StrConst { id: str_id, len }
            }
            ExprKind::Ident(sym) => match self.lookup_binding(*sym) {
                LocalBinding::Local(lid, vty) => Operand::Local(lid, vty),
                LocalBinding::ConstStatic(sid, vty) => {
                    let lid = self.alloc_local(vty.clone());
                    let dst = MirPlace {
                        base: MirPlaceBase::Local(lid),
                        projs: Vec::new(),
                        ty: vty.clone(),
                        volatile: false,
                    };
                    let src = MirPlace {
                        base: MirPlaceBase::Static(sid),
                        projs: Vec::new(),
                        ty: vty.clone(),
                        volatile: false,
                    };
                    self.lower_copy_place_to_place(dst, src, &vty);
                    Operand::Local(lid, vty)
                }
                LocalBinding::SretPtr(sret_lid, vty) => {
                    let lid = self.alloc_local(vty.clone());
                    let dst = MirPlace {
                        base: MirPlaceBase::Local(lid),
                        projs: Vec::new(),
                        ty: vty.clone(),
                        volatile: false,
                    };
                    let src = MirPlace {
                        base: MirPlaceBase::Ptr(Operand::Local(
                            sret_lid,
                            Ty::Ptr {
                                mutable: true,
                                volatile: false,
                                elem: Box::new(vty.clone()),
                            },
                        )),
                        projs: Vec::new(),
                        ty: vty.clone(),
                        volatile: false,
                    };
                    self.lower_copy_place_to_place(dst, src, &vty);
                    Operand::Local(lid, vty)
                }
            },
            ExprKind::Field { base, field, .. } => {
                // Only remaining non-MMIO/non-struct field is `slice.len`.
                let base_op = self.lower_expr(*base);
                assert_eq!(self.interner.resolve(*field), "len");
                let lid = self.alloc_local(Ty::Usize);
                self.push_stmt(MirStmt::Assign(lid, Rvalue::SliceLen(base_op)));
                Operand::Local(lid, Ty::Usize)
            }
            ExprKind::Index { base, index } => {
                if let Some(place) = self.try_lower_expr_as_place(id) {
                    return self.lower_read_place(place, ty);
                }
                let base_ty = self.resolved_expr_ty(*base);
                match base_ty {
                    Ty::Slice { volatile, .. } => {
                        let idx_op = self.lower_expr(*index);
                        let lid = self.alloc_local(ty.clone());
                        let slice_op = self.lower_expr(*base);
                        let slen = self.alloc_local(Ty::Usize);
                        self.push_stmt(MirStmt::Assign(slen, Rvalue::SliceLen(slice_op.clone())));
                        self.emit_bounds_check(&idx_op, Operand::Local(slen, Ty::Usize));
                        self.push_stmt(MirStmt::Assign(
                            lid,
                            Rvalue::SliceIndex {
                                slice: slice_op,
                                index: idx_op,
                                elem_ty: ty.clone(),
                                volatile,
                            },
                        ));
                        Operand::Local(lid, ty)
                    }
                    Ty::Array { .. } => {
                        let place = self.lower_place_or_materialize(id);
                        self.lower_read_place(place, ty)
                    }
                    other => panic!("cannot index into {other:?}"),
                }
            }
            ExprKind::Slice { .. } => unreachable!("handled via ExprResolution::Slice"),
            ExprKind::MmioAt { .. } => unreachable!("handled via ExprResolution"),
            ExprKind::Match { scrutinee, arms } => {
                let resolved = self.checked.match_exprs[&id].clone();
                if ty == Ty::Unit || ty == Ty::Never {
                    self.lower_match(*scrutinee, arms, &resolved, None);
                    Operand::IntConst(0, ty)
                } else {
                    let res_lid = self.alloc_local(ty.clone());
                    let dst = MirPlace {
                        base: MirPlaceBase::Local(res_lid),
                        projs: Vec::new(),
                        ty: ty.clone(),
                        volatile: false,
                    };
                    self.lower_match(*scrutinee, arms, &resolved, Some((dst, true)));
                    Operand::Local(res_lid, ty)
                }
            }
            ExprKind::If {
                cond,
                then_stmts,
                then_tail,
                else_branch,
            } => {
                let res_lid = if ty != Ty::Unit && ty != Ty::Never {
                    Some(self.alloc_local(ty.clone()))
                } else {
                    None
                };
                let res_dst = res_lid.map(|rl| {
                    (
                        MirPlace {
                            base: MirPlaceBase::Local(rl),
                            projs: Vec::new(),
                            ty: ty.clone(),
                            volatile: false,
                        },
                        true,
                    )
                });
                self.lower_if_into_place(*cond, then_stmts, *then_tail, else_branch, res_dst);
                match res_lid {
                    Some(rl) => Operand::Local(rl, ty),
                    None => Operand::IntConst(0, ty),
                }
            }
            ExprKind::MethodCall { .. } => unreachable!("method calls handled via ExprResolution"),
            ExprKind::Call { args, .. }
            | ExprKind::NsCall { args, .. }
            | ExprKind::PathCall { args, .. } => {
                let fn_id = self.checked.call_targets[&id];
                self.lower_direct_call(fn_id, args, ty, None)
            }
            ExprKind::Unary { op, expr } => match op {
                UnaryOp::Deref => {
                    let volatile =
                        matches!(self.resolved_expr_ty(*expr), Ty::Ptr { volatile: true, .. });
                    let ptr_op = self.lower_expr(*expr);
                    let place = MirPlace {
                        base: MirPlaceBase::Ptr(ptr_op),
                        projs: Vec::new(),
                        ty: ty.clone(),
                        volatile,
                    };
                    self.lower_read_place(place, ty)
                }
                UnaryOp::AddrOf | UnaryOp::AddrOfMut => {
                    unreachable!("handled via ExprResolution::AddrOf")
                }
                UnaryOp::Neg => {
                    if ty.is_float() {
                        let fty = if ty == Ty::FloatLit {
                            if self.checked.ptr_bits < 64 {
                                Ty::F32
                            } else {
                                Ty::F64
                            }
                        } else {
                            ty
                        };
                        if let ExprKind::FloatLit(val) = self.ast.expr(*expr).kind {
                            return Operand::FloatConst(-val, fty);
                        }
                        let inner = self.lower_expr(*expr);
                        let lid = self.alloc_local(fty.clone());
                        self.push_stmt(MirStmt::Assign(
                            lid,
                            Rvalue::Unary {
                                op: UnaryOp::Neg,
                                operand: inner,
                                ty: fty.clone(),
                            },
                        ));
                        return Operand::Local(lid, fty);
                    }
                    if let ExprKind::IntLit(val) = self.ast.expr(*expr).kind
                        && ty.is_signed()
                    {
                        return Operand::IntConst(0u128.wrapping_sub(val), ty);
                    }
                    let inner = self.lower_expr(*expr);
                    self.lower_binary_op(BinaryOp::Sub, Operand::IntConst(0, ty.clone()), inner, ty)
                }
                UnaryOp::Not | UnaryOp::BitNot => {
                    let inner = self.lower_expr(*expr);
                    let lid = self.alloc_local(ty.clone());
                    self.push_stmt(MirStmt::Assign(
                        lid,
                        Rvalue::Unary {
                            op: *op,
                            operand: inner,
                            ty: ty.clone(),
                        },
                    ));
                    Operand::Local(lid, ty)
                }
            },
            ExprKind::Binary { op, lhs, rhs } => {
                // Short-circuit && and ||
                if matches!(op, BinaryOp::And | BinaryOp::Or) {
                    let res_local = self.alloc_local(Ty::Bool);
                    let lhs_op = self.lower_expr(*lhs);
                    let rhs_bb = self.new_block();
                    let short_bb = self.new_block();
                    let merge_bb = self.new_block();
                    if *op == BinaryOp::And {
                        self.terminate(Terminator::Branch {
                            cond: lhs_op,
                            then_bb: rhs_bb,
                            else_bb: short_bb,
                        });
                    } else {
                        self.terminate(Terminator::Branch {
                            cond: lhs_op,
                            then_bb: short_bb,
                            else_bb: rhs_bb,
                        });
                    }

                    self.switch_to(short_bb);
                    self.push_stmt(MirStmt::Assign(
                        res_local,
                        Rvalue::Use(Operand::BoolConst(*op == BinaryOp::Or)),
                    ));
                    self.terminate(Terminator::Goto(merge_bb));

                    self.switch_to(rhs_bb);
                    let rhs_op = self.lower_expr(*rhs);
                    self.push_stmt(MirStmt::Assign(res_local, Rvalue::Use(rhs_op)));
                    self.terminate(Terminator::Goto(merge_bb));

                    self.switch_to(merge_bb);
                    return Operand::Local(res_local, Ty::Bool);
                }

                let lhs_op = self.lower_expr(*lhs);
                let rhs_op = self.lower_expr(*rhs);
                self.lower_binary_op(*op, lhs_op, rhs_op, ty)
            }
            ExprKind::Cast { expr, .. } => {
                let inner = self.lower_expr(*expr);
                let from = inner.ty();
                let lid = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(
                    lid,
                    Rvalue::Cast {
                        operand: inner,
                        from,
                        to: ty.clone(),
                    },
                ));
                Operand::Local(lid, ty)
            }
            ExprKind::Try(_) => unreachable!("TryOp handled via ExprResolution"),
            ExprKind::IndirectCall { .. } => {
                unreachable!("IndirectCall handled via ExprResolution")
            }
            ExprKind::Path { .. } => unreachable!("enum variant handled via ExprResolution"),
            ExprKind::SizeOf(_) | ExprKind::AlignOf(_) | ExprKind::OffsetOf { .. } => {
                unreachable!("layout queries handled via ExprResolution::ConstInt")
            }
            ExprKind::StructLit { .. } | ExprKind::ArrayLit(_) | ExprKind::ArrayRepeat { .. } => {
                let lid = self.alloc_local(ty.clone());
                let dst = MirPlace {
                    base: MirPlaceBase::Local(lid),
                    projs: Vec::new(),
                    ty: ty.clone(),
                    volatile: false,
                };
                self.lower_aggregate_into_place(dst, id, true);
                Operand::Local(lid, ty)
            }
        }
    }

    fn lower_maybe_uninit_place(
        &mut self,
        id: ExprId,
        inner_ty: &Ty,
        receiver_place: Option<ResolvedPlace>,
        is_ptr: bool,
    ) -> MirPlace {
        if is_ptr {
            let ptr_op = if let Some(rp) = receiver_place {
                let mp = self.lower_resolved_place(&rp);
                let pty = mp.ty.clone();
                let plid = self.alloc_local(pty.clone());
                self.push_stmt(MirStmt::Assign(plid, Rvalue::PlaceRead(mp)));
                Operand::Local(plid, pty)
            } else {
                match &self.ast.expr(id).kind {
                    ExprKind::MethodCall { receiver, .. } => self.lower_expr(*receiver),
                    _ => unreachable!(),
                }
            };
            let vol = matches!(ptr_op.ty(), Ty::Ptr { volatile: true, .. });
            MirPlace {
                base: MirPlaceBase::Ptr(ptr_op),
                projs: Vec::new(),
                ty: inner_ty.clone(),
                volatile: vol,
            }
        } else if let Some(rp) = receiver_place {
            let mut mp = self.lower_resolved_place(&rp);
            mp.ty = inner_ty.clone();
            mp
        } else {
            let receiver = match &self.ast.expr(id).kind {
                ExprKind::MethodCall { receiver, .. } => *receiver,
                _ => unreachable!(),
            };
            let lid = self.lower_expr_to_local(receiver);
            MirPlace {
                base: MirPlaceBase::Local(lid),
                projs: Vec::new(),
                ty: inner_ty.clone(),
                volatile: false,
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_try_op(
        &mut self,
        id: ExprId,
        src_enum_idx: usize,
        ok_tag: u128,
        ok_ty: Ty,
        err_payload_ty: Option<Ty>,
        ret_enum_idx: usize,
        ret_err_tag: u128,
        ok_dst: Option<(MirPlace, bool)>,
    ) -> Operand {
        let ExprKind::Try(inner_id) = self.ast.expr(id).kind else {
            unreachable!();
        };
        let src_ty = Ty::Enum(src_enum_idx);
        let src_local = self.alloc_local(src_ty.clone());
        let src_place = MirPlace {
            base: MirPlaceBase::Local(src_local),
            projs: Vec::new(),
            ty: src_ty,
            volatile: false,
        };
        self.lower_expr_into_place_with_freshness(src_place.clone(), inner_id, true);

        let tag_ty = self.checked.enums[src_enum_idx].backing_ty.clone();
        let mut tag_place = src_place.clone();
        tag_place.projs.push(MirProj::TaggedTag {
            enum_idx: src_enum_idx,
        });
        tag_place.ty = tag_ty.clone();
        let tag_lid = self.alloc_local(tag_ty.clone());
        self.push_stmt(MirStmt::Assign(tag_lid, Rvalue::PlaceRead(tag_place)));

        let is_ok = self.alloc_local(Ty::Bool);
        self.push_stmt(MirStmt::Assign(
            is_ok,
            Rvalue::Binary {
                op: BinaryOp::Eq,
                lhs: Operand::Local(tag_lid, tag_ty.clone()),
                rhs: Operand::IntConst(ok_tag, tag_ty),
                ty: Ty::Bool,
            },
        ));

        let ok_bb = self.new_block();
        let err_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: Operand::Local(is_ok, Ty::Bool),
            then_bb: ok_bb,
            else_bb: err_bb,
        });

        self.switch_to(err_bb);
        let ret_ty = Ty::Enum(ret_enum_idx);
        let (ret_place, ret_val_opt) = if let Some(sret_dst) = self.sret_dst_place() {
            (sret_dst, None)
        } else {
            let ret_local = self.alloc_local(ret_ty.clone());
            let rp = MirPlace {
                base: MirPlaceBase::Local(ret_local),
                projs: Vec::new(),
                ty: ret_ty.clone(),
                volatile: false,
            };
            (rp, Some(Operand::Local(ret_local, ret_ty)))
        };
        let ret_tag_ty = self.checked.enums[ret_enum_idx].backing_ty.clone();
        let mut r_tag_place = ret_place.clone();
        r_tag_place.projs.push(MirProj::TaggedTag {
            enum_idx: ret_enum_idx,
        });
        r_tag_place.ty = ret_tag_ty.clone();
        self.push_stmt(MirStmt::PlaceAssign {
            place: r_tag_place,
            value: Operand::IntConst(ret_err_tag, ret_tag_ty),
        });
        if let Some(ety) = err_payload_ty {
            let mut dst_pay = ret_place;
            dst_pay.projs.push(MirProj::TaggedPayload {
                enum_idx: ret_enum_idx,
            });
            dst_pay.ty = ety.clone();
            let mut src_pay = src_place.clone();
            src_pay.projs.push(MirProj::TaggedPayload {
                enum_idx: src_enum_idx,
            });
            src_pay.ty = ety.clone();
            self.lower_copy_place_to_place(dst_pay, src_pay, &ety);
        }
        self.run_scope_actions_from(0);
        if !self.cur_terminated {
            self.terminate(Terminator::Return(ret_val_opt));
        }

        self.switch_to(ok_bb);
        let mut src_ok = src_place;
        src_ok.projs.push(MirProj::TaggedPayload {
            enum_idx: src_enum_idx,
        });
        src_ok.ty = ok_ty.clone();
        if let Some((dst_ok, _)) = ok_dst {
            self.lower_copy_place_to_place(dst_ok, src_ok, &ok_ty);
            return Operand::IntConst(0, Ty::Unit);
        }
        let ok_local = self.alloc_local(ok_ty.clone());
        let dst_ok = MirPlace {
            base: MirPlaceBase::Local(ok_local),
            projs: Vec::new(),
            ty: ok_ty.clone(),
            volatile: false,
        };
        self.lower_copy_place_to_place(dst_ok, src_ok, &ok_ty);
        Operand::Local(ok_local, ok_ty)
    }

    fn lower_impl_method_call(
        &mut self,
        id: ExprId,
        fn_id: usize,
        receiver_place: Option<ResolvedPlace>,
        take_addr: bool,
        dst: Option<(MirPlace, bool)>,
    ) -> Operand {
        let sig = &self.checked.fn_sigs[fn_id];
        let callee_name = sig.link_name.clone();
        let ret_ty = sig.ret_ty.clone();
        let self_param_ty = sig.params[0].1.clone();
        let self_op = if let Some(rp) = receiver_place {
            let mp = self.lower_resolved_place(&rp);
            if take_addr {
                let plid = self.alloc_local(self_param_ty.clone());
                self.push_stmt(MirStmt::Assign(plid, Rvalue::AddrOf(mp)));
                Operand::Local(plid, self_param_ty)
            } else {
                let vlid = self.alloc_local(mp.ty.clone());
                let dst_tmp = MirPlace {
                    base: MirPlaceBase::Local(vlid),
                    projs: Vec::new(),
                    ty: mp.ty.clone(),
                    volatile: false,
                };
                let mpty = mp.ty.clone();
                self.lower_copy_place_to_place(dst_tmp, mp, &mpty);
                Operand::Local(vlid, mpty)
            }
        } else {
            match &self.ast.expr(id).kind {
                ExprKind::MethodCall { receiver, .. } => {
                    if take_addr {
                        // Auto-materialize temporary rvalue into an immutable stack slot for `&self`.
                        let mut mp = self.lower_place_or_materialize(*receiver);
                        if self.place_is_packed(&mp) {
                            let aligned_ty = mp.ty.clone();
                            let aligned_lid = self.alloc_local(aligned_ty.clone());
                            let aligned_place = MirPlace {
                                base: MirPlaceBase::Local(aligned_lid),
                                projs: Vec::new(),
                                ty: aligned_ty.clone(),
                                volatile: false,
                            };
                            self.lower_copy_place_to_place(aligned_place.clone(), mp, &aligned_ty);
                            mp = aligned_place;
                        }
                        let plid = self.alloc_local(self_param_ty.clone());
                        self.push_stmt(MirStmt::Assign(plid, Rvalue::AddrOf(mp)));
                        Operand::Local(plid, self_param_ty)
                    } else {
                        self.lower_expr(*receiver)
                    }
                }
                _ => unreachable!(),
            }
        };
        let explicit_args: Vec<ExprId> = match &self.ast.expr(id).kind {
            ExprKind::NsCall { args, .. } | ExprKind::MethodCall { args, .. } => args.clone(),
            _ => unreachable!(),
        };
        let mut lowered_args = Vec::with_capacity(1 + explicit_args.len());
        lowered_args.push(self_op);
        for a in explicit_args {
            lowered_args.push(self.lower_expr(a));
        }
        self.emit_direct_call_with_args(fn_id, callee_name, lowered_args, ret_ty, dst)
    }

    fn lower_direct_call(
        &mut self,
        fn_id: usize,
        args: &[ExprId],
        ty: Ty,
        dst: Option<(MirPlace, bool)>,
    ) -> Operand {
        let callee_name = self.checked.fn_sigs[fn_id].link_name.clone();
        let lowered_args: Vec<Operand> = args.iter().map(|&a| self.lower_expr(a)).collect();
        self.emit_direct_call_with_args(fn_id, callee_name, lowered_args, ty, dst)
    }

    fn emit_direct_call_with_args(
        &mut self,
        fn_id: usize,
        callee_name: String,
        lowered_args: Vec<Operand>,
        ret_ty: Ty,
        dst: Option<(MirPlace, bool)>,
    ) -> Operand {
        if ret_ty == Ty::Unit || ret_ty == Ty::Never {
            self.push_stmt(MirStmt::CallVoid {
                callee: callee_name,
                args: lowered_args,
            });
            if ret_ty == Ty::Never {
                self.terminate(Terminator::Unreachable);
            }
            return Operand::IntConst(0, ret_ty);
        }
        if self.fn_uses_sret(fn_id) {
            if let Some((dst_place, dst_fresh)) = dst {
                if self.can_sret_direct(&dst_place, dst_fresh) {
                    self.push_stmt(MirStmt::CallSret {
                        callee: callee_name,
                        dst: dst_place,
                        args: lowered_args,
                        ret_ty,
                    });
                } else {
                    let tmp_lid = self.alloc_local(ret_ty.clone());
                    let tmp_place = MirPlace {
                        base: MirPlaceBase::Local(tmp_lid),
                        projs: Vec::new(),
                        ty: ret_ty.clone(),
                        volatile: false,
                    };
                    self.push_stmt(MirStmt::CallSret {
                        callee: callee_name,
                        dst: tmp_place.clone(),
                        args: lowered_args,
                        ret_ty: ret_ty.clone(),
                    });
                    self.lower_copy_place_to_place(dst_place, tmp_place, &ret_ty);
                }
                return Operand::IntConst(0, Ty::Unit);
            }
            let lid = self.alloc_local(ret_ty.clone());
            let dst_place = MirPlace {
                base: MirPlaceBase::Local(lid),
                projs: Vec::new(),
                ty: ret_ty.clone(),
                volatile: false,
            };
            self.push_stmt(MirStmt::CallSret {
                callee: callee_name,
                dst: dst_place,
                args: lowered_args,
                ret_ty: ret_ty.clone(),
            });
            return Operand::Local(lid, ret_ty);
        }
        if let Some((dst_place, _)) = dst {
            if let MirPlaceBase::Local(lid) = dst_place.base
                && dst_place.projs.is_empty()
            {
                self.push_stmt(MirStmt::Assign(
                    lid,
                    Rvalue::Call {
                        callee: callee_name,
                        args: lowered_args,
                        ret_ty,
                    },
                ));
                return Operand::IntConst(0, Ty::Unit);
            }
            let tmp_lid = self.alloc_local(ret_ty.clone());
            self.push_stmt(MirStmt::Assign(
                tmp_lid,
                Rvalue::Call {
                    callee: callee_name,
                    args: lowered_args,
                    ret_ty: ret_ty.clone(),
                },
            ));
            if self.is_aggregate_ty(&ret_ty) {
                let tmp_place = MirPlace {
                    base: MirPlaceBase::Local(tmp_lid),
                    projs: Vec::new(),
                    ty: ret_ty.clone(),
                    volatile: false,
                };
                self.lower_copy_place_to_place(dst_place, tmp_place, &ret_ty);
            } else {
                self.push_stmt(MirStmt::PlaceAssign {
                    place: dst_place,
                    value: Operand::Local(tmp_lid, ret_ty),
                });
            }
            return Operand::IntConst(0, Ty::Unit);
        }
        let lid = self.alloc_local(ret_ty.clone());
        self.push_stmt(MirStmt::Assign(
            lid,
            Rvalue::Call {
                callee: callee_name,
                args: lowered_args,
                ret_ty: ret_ty.clone(),
            },
        ));
        Operand::Local(lid, ret_ty)
    }

    fn lower_mmio_location(&mut self, loc: &MmioLocation) -> Operand {
        let base_plus_off = match loc.base {
            MmioBase::Fixed(fixed) => {
                let base_off = fixed.wrapping_add(loc.offset);
                if loc.index.is_none() {
                    return Operand::IntConst(base_off as u128, Ty::Usize);
                }
                Operand::IntConst(base_off as u128, Ty::Usize)
            }
            MmioBase::Dynamic(expr) => {
                let handle_op = self.lower_expr(expr);
                let base_lid = self.alloc_local(Ty::Usize);
                self.push_stmt(MirStmt::Assign(base_lid, Rvalue::Use(handle_op)));
                let base_u = Operand::Local(base_lid, Ty::Usize);
                if loc.offset == 0 {
                    base_u
                } else {
                    let off_lid = self.alloc_local(Ty::Usize);
                    self.push_stmt(MirStmt::Assign(
                        off_lid,
                        Rvalue::Binary {
                            op: BinaryOp::WrapAdd,
                            lhs: base_u,
                            rhs: Operand::IntConst(loc.offset as u128, Ty::Usize),
                            ty: Ty::Usize,
                        },
                    ));
                    Operand::Local(off_lid, Ty::Usize)
                }
            }
        };

        let Some((idx_expr, len, stride)) = loc.index else {
            return base_plus_off;
        };

        let idx_op = self.lower_expr(idx_expr);
        if let (Operand::IntConst(base_c, _), Operand::IntConst(idx_c, _)) =
            (&base_plus_off, &idx_op)
        {
            let final_addr = (*base_c as u64).wrapping_add((*idx_c as u64).wrapping_mul(stride));
            return Operand::IntConst(final_addr as u128, Ty::Usize);
        }

        // Dynamic bounds check: trap via `@llvm.trap()` if `idx >= len`
        let in_bounds = self.alloc_local(Ty::Bool);
        self.push_stmt(MirStmt::Assign(
            in_bounds,
            Rvalue::Binary {
                op: BinaryOp::Lt,
                lhs: idx_op.clone(),
                rhs: Operand::IntConst(len as u128, Ty::Usize),
                ty: Ty::Bool,
            },
        ));
        let ok_bb = self.new_block();
        let trap_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: Operand::Local(in_bounds, Ty::Bool),
            then_bb: ok_bb,
            else_bb: trap_bb,
        });
        self.switch_to(trap_bb);
        self.push_stmt(MirStmt::Trap);
        self.terminate(Terminator::Unreachable);
        self.switch_to(ok_bb);

        let byte_off = if stride == 1 {
            idx_op
        } else {
            let mul_lid = self.alloc_local(Ty::Usize);
            self.push_stmt(MirStmt::Assign(
                mul_lid,
                Rvalue::Binary {
                    op: BinaryOp::WrapMul,
                    lhs: idx_op,
                    rhs: Operand::IntConst(stride as u128, Ty::Usize),
                    ty: Ty::Usize,
                },
            ));
            Operand::Local(mul_lid, Ty::Usize)
        };

        let final_lid = self.alloc_local(Ty::Usize);
        self.push_stmt(MirStmt::Assign(
            final_lid,
            Rvalue::Binary {
                op: BinaryOp::WrapAdd,
                lhs: base_plus_off,
                rhs: byte_off,
                ty: Ty::Usize,
            },
        ));
        Operand::Local(final_lid, Ty::Usize)
    }

    fn lower_binary_op(&mut self, op: BinaryOp, lhs: Operand, rhs: Operand, ty: Ty) -> Operand {
        if lhs.ty().is_float() || ty.is_float() {
            let res_ty = if ty == Ty::FloatLit { lhs.ty() } else { ty };
            let lid = self.alloc_local(res_ty.clone());
            self.push_stmt(MirStmt::Assign(
                lid,
                Rvalue::Binary {
                    op,
                    lhs,
                    rhs,
                    ty: res_ty.clone(),
                },
            ));
            return Operand::Local(lid, res_ty);
        }
        match op {
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul => {
                let ov_op = match op {
                    BinaryOp::Add => MirOverflowOp::Add,
                    BinaryOp::Sub => MirOverflowOp::Sub,
                    BinaryOp::Mul => MirOverflowOp::Mul,
                    _ => unreachable!(),
                };
                let res = self.alloc_local(ty.clone());
                let ov = self.alloc_local(Ty::Bool);
                self.push_stmt(MirStmt::CheckedArith {
                    dst: res,
                    overflow: ov,
                    op: ov_op,
                    lhs,
                    rhs,
                    ty: ty.clone(),
                });
                let trap_bb = self.new_block();
                let ok_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: Operand::Local(ov, Ty::Bool),
                    then_bb: trap_bb,
                    else_bb: ok_bb,
                });
                self.switch_to(trap_bb);
                self.push_stmt(MirStmt::Trap);
                self.terminate(Terminator::Unreachable);
                self.switch_to(ok_bb);
                Operand::Local(res, ty)
            }
            BinaryOp::Div | BinaryOp::Rem => {
                // Guard against divide-by-zero (and signed INT_MIN / -1) via `@llvm.trap()`.
                // Skip statically-impossible trap checks when dividing by a safe constant.
                let op_ty = lhs.ty();
                let bits = op_ty.int_bits_for(self.ptr_bits).unwrap_or(64);
                let mask = if bits == 64 {
                    u128::from(u64::MAX)
                } else {
                    (1u128 << bits) - 1
                };
                let const_rhs = match &rhs {
                    Operand::IntConst(v, _) => Some(*v & mask),
                    _ => None,
                };
                let needs_zero_check = !matches!(const_rhs, Some(k) if k != 0);
                let needs_signed_min_check =
                    op_ty.is_signed() && !matches!(const_rhs, Some(k) if k != mask);

                if needs_zero_check || needs_signed_min_check {
                    let trap_bb = self.new_block();
                    let ok_bb = self.new_block();
                    if needs_zero_check {
                        let is_zero = self.alloc_local(Ty::Bool);
                        self.push_stmt(MirStmt::Assign(
                            is_zero,
                            Rvalue::Binary {
                                op: BinaryOp::Eq,
                                lhs: rhs.clone(),
                                rhs: Operand::IntConst(0, op_ty.clone()),
                                ty: Ty::Bool,
                            },
                        ));
                        if needs_signed_min_check {
                            let check_min_bb = self.new_block();
                            self.terminate(Terminator::Branch {
                                cond: Operand::Local(is_zero, Ty::Bool),
                                then_bb: trap_bb,
                                else_bb: check_min_bb,
                            });
                            self.switch_to(check_min_bb);
                        } else {
                            self.terminate(Terminator::Branch {
                                cond: Operand::Local(is_zero, Ty::Bool),
                                then_bb: trap_bb,
                                else_bb: ok_bb,
                            });
                        }
                    }
                    if needs_signed_min_check {
                        let is_min_ov = self.alloc_local(Ty::Bool);
                        self.push_stmt(MirStmt::Assign(
                            is_min_ov,
                            Rvalue::SignedDivOverflow {
                                lhs: lhs.clone(),
                                rhs: rhs.clone(),
                                ty: op_ty,
                            },
                        ));
                        self.terminate(Terminator::Branch {
                            cond: Operand::Local(is_min_ov, Ty::Bool),
                            then_bb: trap_bb,
                            else_bb: ok_bb,
                        });
                    }
                    self.switch_to(trap_bb);
                    self.push_stmt(MirStmt::Trap);
                    self.terminate(Terminator::Unreachable);
                    self.switch_to(ok_bb);
                }

                let lid = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(
                    lid,
                    Rvalue::Binary {
                        op,
                        lhs,
                        rhs,
                        ty: ty.clone(),
                    },
                ));
                Operand::Local(lid, ty)
            }
            BinaryOp::Shl | BinaryOp::Shr => {
                // Guard against shift amount >= bitwidth (or negative signed shift) via `@llvm.trap()`.
                let op_ty = lhs.ty();
                let bits = op_ty.int_bits_for(self.ptr_bits).unwrap_or(64) as u128;
                let statically_ok = matches!(&rhs, Operand::IntConst(v, _) if *v < bits);
                if !statically_ok {
                    let oob = self.alloc_local(Ty::Bool);
                    self.push_stmt(MirStmt::Assign(
                        oob,
                        Rvalue::ShiftOutOfBounds {
                            rhs: rhs.clone(),
                            ty: op_ty,
                        },
                    ));
                    let trap_bb = self.new_block();
                    let ok_bb = self.new_block();
                    self.terminate(Terminator::Branch {
                        cond: Operand::Local(oob, Ty::Bool),
                        then_bb: trap_bb,
                        else_bb: ok_bb,
                    });
                    self.switch_to(trap_bb);
                    self.push_stmt(MirStmt::Trap);
                    self.terminate(Terminator::Unreachable);
                    self.switch_to(ok_bb);
                }
                let lid = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(
                    lid,
                    Rvalue::Binary {
                        op,
                        lhs,
                        rhs,
                        ty: ty.clone(),
                    },
                ));
                Operand::Local(lid, ty)
            }
            _ => {
                let lid = self.alloc_local(ty.clone());
                self.push_stmt(MirStmt::Assign(
                    lid,
                    Rvalue::Binary {
                        op,
                        lhs,
                        rhs,
                        ty: ty.clone(),
                    },
                ));
                Operand::Local(lid, ty)
            }
        }
    }

    fn resolved_expr_ty(&self, id: ExprId) -> Ty {
        let raw = self.checked.expr_types[id.0 as usize].clone();
        if raw == Ty::IntLit { Ty::U64 } else { raw }
    }

    fn lower_expr_to_local(&mut self, id: ExprId) -> LocalId {
        if let ExprKind::Ident(sym) = self.ast.expr(id).kind
            && !matches!(
                self.checked.expr_res[id.0 as usize],
                ExprResolution::Static(_)
            )
            && let LocalBinding::Local(lid, _) = self.lookup_binding(sym)
        {
            return lid;
        }
        let ty = self.resolved_expr_ty(id);
        if self.is_aggregate_ty(&ty) {
            let lid = self.alloc_local(ty.clone());
            let dst = MirPlace {
                base: MirPlaceBase::Local(lid),
                projs: Vec::new(),
                ty,
                volatile: false,
            };
            self.lower_expr_into_place_with_freshness(dst, id, true);
            return lid;
        }
        let op = self.lower_expr(id);
        match op {
            Operand::Local(lid, _) => lid,
            other => {
                let lid = self.alloc_local(other.ty());
                self.push_stmt(MirStmt::Assign(lid, Rvalue::Use(other)));
                lid
            }
        }
    }

    fn lower_aggregate_into_place(&mut self, dst: MirPlace, id: ExprId, dst_fresh: bool) {
        let ty = self.resolved_expr_ty(id);
        match &self.ast.expr(id).kind {
            ExprKind::StructLit { fields, .. } => {
                if let ExprResolution::BitfieldLit {
                    struct_idx,
                    width,
                    is_raw,
                } = self.checked.expr_res[id.0 as usize]
                {
                    let reg_ty = Ty::from_reg_width(width);
                    let packed_op = if is_raw {
                        self.lower_expr(fields[0].2)
                    } else {
                        let acc = self.alloc_local(reg_ty.clone());
                        self.push_stmt(MirStmt::Assign(
                            acc,
                            Rvalue::Use(Operand::IntConst(0, reg_ty.clone())),
                        ));
                        let bfs = self.checked.structs[struct_idx].bitfields.clone();
                        for &(f_sym, _, f_expr) in fields {
                            let bf = bfs[&f_sym];
                            let fv = self.lower_expr(f_expr);
                            let fv_w = if bf.is_single_bit {
                                let c = self.alloc_local(reg_ty.clone());
                                self.push_stmt(MirStmt::Assign(
                                    c,
                                    Rvalue::Cast {
                                        operand: fv,
                                        from: Ty::Bool,
                                        to: reg_ty.clone(),
                                    },
                                ));
                                Operand::Local(c, reg_ty.clone())
                            } else {
                                fv
                            };
                            let bf_bits = (bf.hi - bf.lo) as u32 + 1;
                            let fmask: u128 = if bf_bits >= 64 {
                                u64::MAX as u128
                            } else {
                                (1u128 << bf_bits) - 1
                            };
                            let m = self.alloc_local(reg_ty.clone());
                            self.push_stmt(MirStmt::Assign(
                                m,
                                Rvalue::Binary {
                                    op: BinaryOp::BitAnd,
                                    lhs: fv_w,
                                    rhs: Operand::IntConst(fmask, reg_ty.clone()),
                                    ty: reg_ty.clone(),
                                },
                            ));
                            let sh = self.alloc_local(reg_ty.clone());
                            self.push_stmt(MirStmt::Assign(
                                sh,
                                Rvalue::Binary {
                                    op: BinaryOp::Shl,
                                    lhs: Operand::Local(m, reg_ty.clone()),
                                    rhs: Operand::IntConst(bf.lo as u128, reg_ty.clone()),
                                    ty: reg_ty.clone(),
                                },
                            ));
                            let next = self.alloc_local(reg_ty.clone());
                            self.push_stmt(MirStmt::Assign(
                                next,
                                Rvalue::Binary {
                                    op: BinaryOp::BitOr,
                                    lhs: Operand::Local(acc, reg_ty.clone()),
                                    rhs: Operand::Local(sh, reg_ty.clone()),
                                    ty: reg_ty.clone(),
                                },
                            ));
                            self.push_stmt(MirStmt::Assign(
                                acc,
                                Rvalue::Use(Operand::Local(next, reg_ty.clone())),
                            ));
                        }
                        Operand::Local(acc, reg_ty.clone())
                    };
                    let mut raw_dst = dst;
                    raw_dst.projs.push(MirProj::Field {
                        struct_idx,
                        field_idx: 0,
                        field_ty: reg_ty.clone(),
                    });
                    raw_dst.ty = reg_ty;
                    self.push_stmt(MirStmt::PlaceAssign {
                        place: raw_dst,
                        value: packed_op,
                    });
                    return;
                }
                let Ty::Struct(struct_idx) = ty else {
                    unreachable!();
                };
                let st = &self.checked.structs[struct_idx];
                for &(f_sym, _, f_expr) in fields {
                    let field_idx = st.field_index[&f_sym];
                    let field_ty = st.fields[field_idx].1.clone();
                    let mut field_place = dst.clone();
                    field_place.projs.push(MirProj::Field {
                        struct_idx,
                        field_idx,
                        field_ty: field_ty.clone(),
                    });
                    field_place.ty = field_ty;
                    self.lower_expr_into_place_with_freshness(field_place, f_expr, dst_fresh);
                }
            }
            ExprKind::ArrayLit(elems) => {
                let Ty::Array { elem, len } = ty else {
                    unreachable!();
                };
                for (i, &e) in elems.iter().enumerate() {
                    let mut elem_place = dst.clone();
                    elem_place.projs.push(MirProj::ArrayIndex {
                        elem_ty: (*elem).clone(),
                        len,
                        index: Operand::IntConst(i as u128, Ty::Usize),
                    });
                    elem_place.ty = (*elem).clone();
                    self.lower_expr_into_place_with_freshness(elem_place, e, dst_fresh);
                }
            }
            ExprKind::ArrayRepeat { value, .. } => {
                let Ty::Array { elem, len } = ty else {
                    unreachable!();
                };
                if matches!(
                    self.checked.expr_res[value.0 as usize],
                    ExprResolution::MaybeUninitUninit(_)
                ) {
                    return;
                }
                if matches!(
                    self.checked.expr_res[value.0 as usize],
                    ExprResolution::MaybeUninitZeroed(_)
                ) || (!dst.volatile
                    && matches!(elem.as_ref(), Ty::Array { .. })
                    && self.is_zero_const_expr(*value))
                {
                    self.lower_zero_place(dst, &Ty::Array { elem, len });
                    return;
                }
                if self.is_aggregate_ty(&elem) {
                    if len == 0 {
                        let _ = self.lower_expr(*value);
                        return;
                    }
                    if self.can_sret_direct(&dst, dst_fresh) {
                        let mut elem0 = dst.clone();
                        elem0.projs.push(MirProj::ArrayIndex {
                            elem_ty: (*elem).clone(),
                            len,
                            index: Operand::IntConst(0, Ty::Usize),
                        });
                        elem0.ty = (*elem).clone();
                        self.lower_expr_into_place_with_freshness(elem0.clone(), *value, true);
                        if len > 1 {
                            self.emit_aggregate_array_repeat(&dst, &elem0, &elem, 1, len);
                        }
                        return;
                    }
                    let tmp_lid = self.alloc_local((*elem).clone());
                    let tmp_place = MirPlace {
                        base: MirPlaceBase::Local(tmp_lid),
                        projs: Vec::new(),
                        ty: (*elem).clone(),
                        volatile: false,
                    };
                    self.lower_expr_into_place_with_freshness(tmp_place.clone(), *value, true);
                    self.emit_aggregate_array_repeat(&dst, &tmp_place, &elem, 0, len);
                    return;
                }
                let val_op = self.lower_expr(*value);
                let word_bytes = (self.ptr_bits / 8) as u64;
                let word_ty = if self.ptr_bits == 32 {
                    Ty::U32
                } else {
                    Ty::U64
                };
                // Word-width in-place lowering for aligned non-volatile narrow-scalar arrays
                // (4x-8x faster than byte loops while emitting zero hidden `memset` calls).
                let dst_has_endian = self.place_endian(&dst).is_some();
                if !dst.volatile
                    && let Some(elem_bytes) = narrow_scalar_bytes(&elem, word_bytes)
                    && (elem_bytes == 1 || !dst_has_endian)
                    && let Some(total_bytes) = len.checked_mul(elem_bytes)
                    && total_bytes >= word_bytes
                {
                    let elems_per_word = word_bytes / elem_bytes;
                    let word_count = len / elems_per_word;
                    if self.ensure_place_word_aligned(&dst, word_bytes) {
                        self.emit_word_array_repeat(
                            &dst,
                            &elem,
                            len,
                            &val_op,
                            &word_ty,
                            word_count,
                            elems_per_word,
                            elem_bytes,
                            word_bytes,
                        );
                        return;
                    }
                    if total_bytes >= word_bytes * 4 {
                        // Runtime alignment guard for pointer / unaligned-offset destinations
                        // (fast word-width loop when aligned, safe scalar fallback on strict CPUs).
                        let p_ty = Ty::Ptr {
                            mutable: false,
                            volatile: false,
                            elem: Box::new(Ty::U8),
                        };
                        let dp = self.alloc_local(p_ty.clone());
                        self.push_stmt(MirStmt::Assign(dp, Rvalue::AddrOf(dst.clone())));
                        let d_int = self.alloc_local(Ty::Usize);
                        self.push_stmt(MirStmt::Assign(
                            d_int,
                            Rvalue::Cast {
                                operand: Operand::Local(dp, p_ty),
                                from: Ty::Ptr {
                                    mutable: false,
                                    volatile: false,
                                    elem: Box::new(Ty::U8),
                                },
                                to: Ty::Usize,
                            },
                        ));
                        let rem = self.alloc_local(Ty::Usize);
                        self.push_stmt(MirStmt::Assign(
                            rem,
                            Rvalue::Binary {
                                op: BinaryOp::BitAnd,
                                lhs: Operand::Local(d_int, Ty::Usize),
                                rhs: Operand::IntConst((word_bytes - 1) as u128, Ty::Usize),
                                ty: Ty::Usize,
                            },
                        ));
                        let is_aligned = self.alloc_local(Ty::Bool);
                        self.push_stmt(MirStmt::Assign(
                            is_aligned,
                            Rvalue::Binary {
                                op: BinaryOp::Eq,
                                lhs: Operand::Local(rem, Ty::Usize),
                                rhs: Operand::IntConst(0, Ty::Usize),
                                ty: Ty::Bool,
                            },
                        ));
                        let fast_bb = self.new_block();
                        let slow_bb = self.new_block();
                        let merge_bb = self.new_block();
                        self.terminate(Terminator::Branch {
                            cond: Operand::Local(is_aligned, Ty::Bool),
                            then_bb: fast_bb,
                            else_bb: slow_bb,
                        });
                        self.switch_to(fast_bb);
                        self.emit_word_array_repeat(
                            &dst,
                            &elem,
                            len,
                            &val_op,
                            &word_ty,
                            word_count,
                            elems_per_word,
                            elem_bytes,
                            word_bytes,
                        );
                        self.terminate(Terminator::Goto(merge_bb));
                        self.switch_to(slow_bb);
                        self.emit_scalar_array_repeat(&dst, &elem, len, val_op);
                        self.terminate(Terminator::Goto(merge_bb));
                        self.switch_to(merge_bb);
                        return;
                    }
                }

                // Lower `[val; N]` to an explicit MIR loop so LLVM never synthesizes memset.
                self.emit_scalar_array_repeat(&dst, &elem, len, val_op);
            }
            _ => unreachable!(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_word_array_repeat(
        &mut self,
        dst: &MirPlace,
        elem: &Ty,
        len: u64,
        val_op: &Operand,
        word_ty: &Ty,
        word_count: u64,
        elems_per_word: u64,
        elem_bytes: u64,
        word_bytes: u64,
    ) {
        let word_val = self.splat_scalar_to_word(val_op, elem, elem_bytes, word_ty, word_bytes);
        let wptr_ty = Ty::Ptr {
            mutable: true,
            volatile: false,
            elem: Box::new(word_ty.clone()),
        };
        let base_wptr = self.alloc_local(wptr_ty.clone());
        self.push_stmt(MirStmt::Assign(base_wptr, Rvalue::AddrOf(dst.clone())));

        if word_count <= 4 {
            for wi in 0..word_count {
                let wptr = self.alloc_local(wptr_ty.clone());
                self.push_stmt(MirStmt::Assign(
                    wptr,
                    Rvalue::PtrAdd {
                        ptr: Operand::Local(base_wptr, wptr_ty.clone()),
                        index: Operand::IntConst(wi as u128, Ty::Usize),
                        elem_ty: word_ty.clone(),
                    },
                ));
                self.push_stmt(MirStmt::PlaceAssign {
                    place: MirPlace {
                        base: MirPlaceBase::Ptr(Operand::Local(wptr, wptr_ty.clone())),
                        projs: Vec::new(),
                        ty: word_ty.clone(),
                        volatile: false,
                    },
                    value: word_val.clone(),
                });
            }
        } else {
            let idx_local = self.alloc_local(Ty::Usize);
            self.push_stmt(MirStmt::Assign(
                idx_local,
                Rvalue::Use(Operand::IntConst(0, Ty::Usize)),
            ));
            let hdr_bb = self.new_block();
            let body_bb = self.new_block();
            let done_bb = self.new_block();
            self.terminate(Terminator::Goto(hdr_bb));

            self.switch_to(hdr_bb);
            let cmp = self.alloc_local(Ty::Bool);
            self.push_stmt(MirStmt::Assign(
                cmp,
                Rvalue::Binary {
                    op: BinaryOp::Lt,
                    lhs: Operand::Local(idx_local, Ty::Usize),
                    rhs: Operand::IntConst(word_count as u128, Ty::Usize),
                    ty: Ty::Bool,
                },
            ));
            self.terminate(Terminator::Branch {
                cond: Operand::Local(cmp, Ty::Bool),
                then_bb: body_bb,
                else_bb: done_bb,
            });

            self.switch_to(body_bb);
            let wptr = self.alloc_local(wptr_ty.clone());
            self.push_stmt(MirStmt::Assign(
                wptr,
                Rvalue::PtrAdd {
                    ptr: Operand::Local(base_wptr, wptr_ty.clone()),
                    index: Operand::Local(idx_local, Ty::Usize),
                    elem_ty: word_ty.clone(),
                },
            ));
            self.push_stmt(MirStmt::PlaceAssign {
                place: MirPlace {
                    base: MirPlaceBase::Ptr(Operand::Local(wptr, wptr_ty)),
                    projs: Vec::new(),
                    ty: word_ty.clone(),
                    volatile: false,
                },
                value: word_val,
            });
            let next_idx = self.alloc_local(Ty::Usize);
            self.push_stmt(MirStmt::Assign(
                next_idx,
                Rvalue::Binary {
                    op: BinaryOp::WrapAdd,
                    lhs: Operand::Local(idx_local, Ty::Usize),
                    rhs: Operand::IntConst(1, Ty::Usize),
                    ty: Ty::Usize,
                },
            ));
            self.push_stmt(MirStmt::Assign(
                idx_local,
                Rvalue::Use(Operand::Local(next_idx, Ty::Usize)),
            ));
            self.terminate(Terminator::Goto(hdr_bb));

            self.switch_to(done_bb);
        }

        // Scalar tail for remaining `len % elems_per_word` elements (at most 7).
        for ti in (word_count * elems_per_word)..len {
            let mut elem_place = dst.clone();
            elem_place.projs.push(MirProj::ArrayIndex {
                elem_ty: elem.clone(),
                len,
                index: Operand::IntConst(ti as u128, Ty::Usize),
            });
            elem_place.ty = elem.clone();
            self.push_stmt(MirStmt::PlaceAssign {
                place: elem_place,
                value: val_op.clone(),
            });
        }
    }

    fn emit_scalar_array_repeat(&mut self, dst: &MirPlace, elem: &Ty, len: u64, val_op: Operand) {
        let idx_local = self.alloc_local(Ty::Usize);
        self.push_stmt(MirStmt::Assign(
            idx_local,
            Rvalue::Use(Operand::IntConst(0, Ty::Usize)),
        ));
        let hdr_bb = self.new_block();
        let body_bb = self.new_block();
        let done_bb = self.new_block();
        self.terminate(Terminator::Goto(hdr_bb));

        self.switch_to(hdr_bb);
        let cmp = self.alloc_local(Ty::Bool);
        self.push_stmt(MirStmt::Assign(
            cmp,
            Rvalue::Binary {
                op: BinaryOp::Lt,
                lhs: Operand::Local(idx_local, Ty::Usize),
                rhs: Operand::IntConst(len as u128, Ty::Usize),
                ty: Ty::Bool,
            },
        ));
        self.terminate(Terminator::Branch {
            cond: Operand::Local(cmp, Ty::Bool),
            then_bb: body_bb,
            else_bb: done_bb,
        });

        self.switch_to(body_bb);
        let mut elem_place = dst.clone();
        elem_place.projs.push(MirProj::ArrayIndex {
            elem_ty: elem.clone(),
            len,
            index: Operand::Local(idx_local, Ty::Usize),
        });
        elem_place.ty = elem.clone();
        self.push_stmt(MirStmt::PlaceAssign {
            place: elem_place,
            value: val_op,
        });
        let next_idx = self.alloc_local(Ty::Usize);
        self.push_stmt(MirStmt::Assign(
            next_idx,
            Rvalue::Binary {
                op: BinaryOp::WrapAdd,
                lhs: Operand::Local(idx_local, Ty::Usize),
                rhs: Operand::IntConst(1, Ty::Usize),
                ty: Ty::Usize,
            },
        ));
        self.push_stmt(MirStmt::Assign(
            idx_local,
            Rvalue::Use(Operand::Local(next_idx, Ty::Usize)),
        ));
        self.terminate(Terminator::Goto(hdr_bb));

        self.switch_to(done_bb);
    }

    fn emit_aggregate_array_repeat(
        &mut self,
        dst: &MirPlace,
        src: &MirPlace,
        elem: &Ty,
        start_idx: u64,
        len: u64,
    ) {
        let idx_local = self.alloc_local(Ty::Usize);
        self.push_stmt(MirStmt::Assign(
            idx_local,
            Rvalue::Use(Operand::IntConst(start_idx as u128, Ty::Usize)),
        ));
        let hdr_bb = self.new_block();
        let body_bb = self.new_block();
        let done_bb = self.new_block();
        self.terminate(Terminator::Goto(hdr_bb));

        self.switch_to(hdr_bb);
        let cmp = self.alloc_local(Ty::Bool);
        self.push_stmt(MirStmt::Assign(
            cmp,
            Rvalue::Binary {
                op: BinaryOp::Lt,
                lhs: Operand::Local(idx_local, Ty::Usize),
                rhs: Operand::IntConst(len as u128, Ty::Usize),
                ty: Ty::Bool,
            },
        ));
        self.terminate(Terminator::Branch {
            cond: Operand::Local(cmp, Ty::Bool),
            then_bb: body_bb,
            else_bb: done_bb,
        });

        self.switch_to(body_bb);
        let mut elem_place = dst.clone();
        elem_place.projs.push(MirProj::ArrayIndex {
            elem_ty: elem.clone(),
            len,
            index: Operand::Local(idx_local, Ty::Usize),
        });
        elem_place.ty = elem.clone();
        self.lower_copy_place_to_place(elem_place, src.clone(), elem);

        let next_idx = self.alloc_local(Ty::Usize);
        self.push_stmt(MirStmt::Assign(
            next_idx,
            Rvalue::Binary {
                op: BinaryOp::WrapAdd,
                lhs: Operand::Local(idx_local, Ty::Usize),
                rhs: Operand::IntConst(1, Ty::Usize),
                ty: Ty::Usize,
            },
        ));
        self.push_stmt(MirStmt::Assign(
            idx_local,
            Rvalue::Use(Operand::Local(next_idx, Ty::Usize)),
        ));
        self.terminate(Terminator::Goto(hdr_bb));

        self.switch_to(done_bb);
    }
}

fn is_aggregate_ty_checked(ty: &Ty, checked: &CheckedProgram) -> bool {
    matches!(ty, Ty::Array { .. } | Ty::Struct(_) | Ty::MaybeUninit(_))
        || matches!(ty, Ty::Enum(i) if checked.enums[*i].is_tagged)
}

fn ty_uses_sret(ty: &Ty, checked: &CheckedProgram) -> bool {
    if !is_aggregate_ty_checked(ty, checked) {
        return false;
    }
    let threshold = ((checked.ptr_bits / 8) as u64) * 2;
    checked_ty_size(ty, checked) > threshold
}

fn fn_sig_uses_sret(fn_id: usize, checked: &CheckedProgram) -> bool {
    let sig = &checked.fn_sigs[fn_id];
    if sig.meta.is_extern
        || sig.meta.is_no_mangle
        || sig.meta.is_entry
        || sig.meta.is_naked
        || sig.meta.is_irq
        || sig.meta.is_test
        || sig.meta.is_task
        || sig.meta.section.is_some()
        || checked.address_taken_fns.contains(&fn_id)
    {
        return false;
    }
    ty_uses_sret(&sig.ret_ty, checked)
}

/// Identifies a single top-level `let [mut] v = init;` in an `sret` function that is the sole
/// return value along every return path (with no `defer`, no `?`, and no shadowing), so `v` can
/// be constructed directly inside the caller's `sret` destination (safe NRVO).
fn find_nrvo_let(
    ast: &Ast,
    checked: &CheckedProgram,
    decl: &FnDecl,
    ret_ty: &Ty,
) -> Option<(StmtId, SymbolId)> {
    struct Scan {
        disqualified: bool,
        ret_sym: Option<SymbolId>,
        return_count: usize,
        all_bindings: Vec<SymbolId>,
    }

    fn scan_expr(ast: &Ast, checked: &CheckedProgram, id: ExprId, s: &mut Scan) {
        if s.disqualified {
            return;
        }
        match &ast.expr(id).kind {
            ExprKind::Try(_) => {
                s.disqualified = true;
            }
            ExprKind::Field { base, .. }
            | ExprKind::Unary { expr: base, .. }
            | ExprKind::Cast { expr: base, .. }
            | ExprKind::MmioAt { addr: base, .. } => scan_expr(ast, checked, *base, s),
            ExprKind::Index { base, index } => {
                scan_expr(ast, checked, *base, s);
                scan_expr(ast, checked, *index, s);
            }
            ExprKind::Slice { base, start, end } => {
                scan_expr(ast, checked, *base, s);
                if let Some(st) = start {
                    scan_expr(ast, checked, *st, s);
                }
                if let Some(en) = end {
                    scan_expr(ast, checked, *en, s);
                }
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                scan_expr(ast, checked, *lhs, s);
                scan_expr(ast, checked, *rhs, s);
            }
            ExprKind::Call { args, .. }
            | ExprKind::NsCall { args, .. }
            | ExprKind::PathCall { args, .. } => {
                for &a in args {
                    scan_expr(ast, checked, a, s);
                }
            }
            ExprKind::MethodCall { receiver, args, .. } => {
                scan_expr(ast, checked, *receiver, s);
                for &a in args {
                    scan_expr(ast, checked, a, s);
                }
            }
            ExprKind::IndirectCall { callee, args } => {
                scan_expr(ast, checked, *callee, s);
                for &a in args {
                    scan_expr(ast, checked, a, s);
                }
            }
            ExprKind::StructLit { fields, .. } => {
                for &(_, _, e) in fields {
                    scan_expr(ast, checked, e, s);
                }
            }
            ExprKind::ArrayLit(elems) => {
                for &e in elems {
                    scan_expr(ast, checked, e, s);
                }
            }
            ExprKind::ArrayRepeat { value, len } => {
                scan_expr(ast, checked, *value, s);
                scan_expr(ast, checked, *len, s);
            }
            ExprKind::If {
                cond,
                then_stmts,
                then_tail,
                else_branch,
            } => {
                scan_expr(ast, checked, *cond, s);
                scan_stmts(ast, checked, then_stmts, s);
                if let Some(t) = then_tail {
                    scan_expr(ast, checked, *t, s);
                }
                match else_branch {
                    Some(IfElseExpr::Block { stmts, tail }) => {
                        scan_stmts(ast, checked, stmts, s);
                        if let Some(t) = tail {
                            scan_expr(ast, checked, *t, s);
                        }
                    }
                    Some(IfElseExpr::If(nested)) => scan_expr(ast, checked, *nested, s),
                    None => {}
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                scan_expr(ast, checked, *scrutinee, s);
                if let Some(rm) = checked.match_exprs.get(&id) {
                    for ra in &rm.arms {
                        if let Some((bsym, _)) = ra.binding {
                            s.all_bindings.push(bsym);
                        }
                    }
                }
                for arm in arms {
                    match &arm.body {
                        MatchBody::Expr(e) => scan_expr(ast, checked, *e, s),
                        MatchBody::Block { stmts, tail } => {
                            scan_stmts(ast, checked, stmts, s);
                            if let Some(t) = tail {
                                scan_expr(ast, checked, *t, s);
                            }
                        }
                    }
                }
            }
            ExprKind::IntLit(_)
            | ExprKind::FloatLit(_)
            | ExprKind::BoolLit(_)
            | ExprKind::StrLit(_)
            | ExprKind::Ident(_)
            | ExprKind::Path { .. }
            | ExprKind::SizeOf(_)
            | ExprKind::AlignOf(_)
            | ExprKind::OffsetOf { .. } => {}
        }
    }

    fn scan_stmts(ast: &Ast, checked: &CheckedProgram, stmts: &[StmtId], s: &mut Scan) {
        for &sid in stmts {
            if s.disqualified {
                return;
            }
            match &ast.stmt(sid).kind {
                StmtKind::Defer { .. } => {
                    s.disqualified = true;
                }
                StmtKind::Return(opt) => {
                    s.return_count += 1;
                    let Some(e) = opt else {
                        s.disqualified = true;
                        return;
                    };
                    if let ExprKind::Ident(sym) = ast.expr(*e).kind
                        && matches!(checked.expr_res[e.0 as usize], ExprResolution::None)
                    {
                        match s.ret_sym {
                            None => s.ret_sym = Some(sym),
                            Some(prev) if prev == sym => {}
                            Some(_) => {
                                s.disqualified = true;
                            }
                        }
                    } else {
                        s.disqualified = true;
                    }
                }
                StmtKind::Let { name, init, .. } => {
                    s.all_bindings.push(*name);
                    scan_expr(ast, checked, *init, s);
                }
                StmtKind::LetDestructure { fields, init, .. } => {
                    for f in fields {
                        if let Some((bname, _, _)) = f.binding {
                            s.all_bindings.push(bname);
                        }
                    }
                    scan_expr(ast, checked, *init, s);
                }
                StmtKind::Assign { target, value, .. } => {
                    scan_expr(ast, checked, *target, s);
                    scan_expr(ast, checked, *value, s);
                }
                StmtKind::Expr(e) => scan_expr(ast, checked, *e, s),
                StmtKind::Wait { cond, timeout } => {
                    scan_expr(ast, checked, *cond, s);
                    if let Some((lim, body)) = timeout {
                        scan_expr(ast, checked, *lim, s);
                        scan_stmts(ast, checked, body, s);
                    }
                }
                StmtKind::Critical { body }
                | StmtKind::EffectScope { body, .. }
                | StmtKind::Loop { body } => {
                    scan_stmts(ast, checked, body, s);
                }
                StmtKind::If {
                    cond,
                    then_body,
                    else_body,
                } => {
                    scan_expr(ast, checked, *cond, s);
                    scan_stmts(ast, checked, then_body, s);
                    if let Some(eb) = else_body {
                        scan_stmts(ast, checked, eb, s);
                    }
                }
                StmtKind::Match { scrutinee, arms } => {
                    scan_expr(ast, checked, *scrutinee, s);
                    if let Some(rm) = checked.match_stmts.get(&sid) {
                        for ra in &rm.arms {
                            if let Some((bsym, _)) = ra.binding {
                                s.all_bindings.push(bsym);
                            }
                        }
                    }
                    for arm in arms {
                        match &arm.body {
                            MatchBody::Expr(e) => scan_expr(ast, checked, *e, s),
                            MatchBody::Block { stmts, tail } => {
                                scan_stmts(ast, checked, stmts, s);
                                if let Some(t) = tail {
                                    scan_expr(ast, checked, *t, s);
                                }
                            }
                        }
                    }
                }
                StmtKind::While { cond, body } => {
                    scan_expr(ast, checked, *cond, s);
                    scan_stmts(ast, checked, body, s);
                }
                StmtKind::For {
                    var, iter, body, ..
                } => {
                    s.all_bindings.push(*var);
                    scan_expr(ast, checked, *iter, s);
                    scan_stmts(ast, checked, body, s);
                }
                StmtKind::ForRange {
                    var,
                    start,
                    end,
                    body,
                    ..
                } => {
                    s.all_bindings.push(*var);
                    scan_expr(ast, checked, *start, s);
                    scan_expr(ast, checked, *end, s);
                    scan_stmts(ast, checked, body, s);
                }
                StmtKind::Asm { operands, .. } => {
                    for op in operands {
                        scan_expr(ast, checked, op.expr, s);
                    }
                }
                StmtKind::Break | StmtKind::Continue | StmtKind::StaticAssert { .. } => {}
            }
        }
    }

    let mut scan = Scan {
        disqualified: false,
        ret_sym: None,
        return_count: 0,
        all_bindings: Vec::new(),
    };
    scan_stmts(ast, checked, &decl.body, &mut scan);
    if scan.disqualified || scan.return_count == 0 {
        return None;
    }
    let target_sym = scan.ret_sym?;
    if decl.params.iter().any(|p| p.name == target_sym) {
        return None;
    }
    if scan
        .all_bindings
        .iter()
        .filter(|&&b| b == target_sym)
        .count()
        != 1
    {
        return None;
    }
    for &sid in &decl.body {
        if let StmtKind::Let { name, init, .. } = ast.stmt(sid).kind
            && name == target_sym
        {
            let init_ty = checked.expr_types[init.0 as usize].clone();
            if init_ty == *ret_ty {
                return Some((sid, target_sym));
            }
            return None;
        }
    }
    None
}

fn checked_ty_align(ty: &Ty, checked: &CheckedProgram) -> u64 {
    let ptr_bytes = (checked.ptr_bits / 8) as u64;
    match ty {
        Ty::Unit | Ty::Never | Ty::Error | Ty::Bool | Ty::U8 | Ty::I8 => 1,
        Ty::U16 | Ty::I16 => 2,
        Ty::U32 | Ty::I32 | Ty::F32 => 4,
        Ty::U64 | Ty::I64 | Ty::F64 | Ty::IntLit | Ty::FloatLit => 8,
        Ty::Usize | Ty::Isize | Ty::Ptr { .. } | Ty::MmioHandle(_) | Ty::Slice { .. } => ptr_bytes,
        Ty::Atomic(ak) => match ak {
            AtomicKind::Bool | AtomicKind::U8 => 1,
            AtomicKind::U16 => 2,
            AtomicKind::U32 => 4,
            AtomicKind::U64 => 8,
            AtomicKind::Usize => ptr_bytes,
        },
        Ty::Enum(idx) => {
            let en = &checked.enums[*idx];
            if en.is_tagged {
                checked_ty_align(&en.backing_ty, checked).max(en.payload_align.max(1))
            } else {
                checked_ty_align(&en.backing_ty, checked)
            }
        }
        Ty::Array { elem, .. } | Ty::MaybeUninit(elem) => checked_ty_align(elem, checked),
        Ty::Struct(idx) => {
            let st = &checked.structs[*idx];
            if st.packed {
                return 1;
            }
            let mut a = st.align.unwrap_or(1).max(1);
            for (_, ft) in &st.fields {
                a = a.max(checked_ty_align(ft, checked));
            }
            a
        }
        _ => 1,
    }
}

fn checked_ty_size(ty: &Ty, checked: &CheckedProgram) -> u64 {
    let ptr_bytes = (checked.ptr_bits / 8) as u64;
    match ty {
        Ty::Unit | Ty::Never | Ty::Error => 0,
        Ty::Bool | Ty::U8 | Ty::I8 => 1,
        Ty::U16 | Ty::I16 => 2,
        Ty::U32 | Ty::I32 | Ty::F32 => 4,
        Ty::U64 | Ty::I64 | Ty::F64 | Ty::IntLit | Ty::FloatLit => 8,
        Ty::Usize | Ty::Isize | Ty::Ptr { .. } | Ty::MmioHandle(_) => ptr_bytes,
        Ty::Slice { .. } => ptr_bytes * 2,
        Ty::Atomic(ak) => match ak {
            AtomicKind::Bool | AtomicKind::U8 => 1,
            AtomicKind::U16 => 2,
            AtomicKind::U32 => 4,
            AtomicKind::U64 => 8,
            AtomicKind::Usize => ptr_bytes,
        },
        Ty::Array { elem, len } => checked_ty_size(elem, checked).saturating_mul(*len),
        Ty::MaybeUninit(elem) => checked_ty_size(elem, checked),
        Ty::Enum(idx) => {
            let en = &checked.enums[*idx];
            if en.is_tagged {
                let tag_sz = checked_ty_size(&en.backing_ty, checked);
                let align = checked_ty_align(ty, checked).max(1);
                let pa = en.payload_align.max(1);
                let pay_off = tag_sz.div_ceil(pa) * pa;
                let total = pay_off.saturating_add(en.payload_size);
                total.div_ceil(align) * align
            } else {
                checked_ty_size(&en.backing_ty, checked)
            }
        }
        Ty::Struct(idx) => {
            let st = &checked.structs[*idx];
            let mut off = 0u64;
            for (_, ft) in &st.fields {
                if !st.packed {
                    let fa = checked_ty_align(ft, checked).max(1);
                    off = off.div_ceil(fa) * fa;
                }
                off = off.saturating_add(checked_ty_size(ft, checked));
            }
            if !st.packed {
                off = off.saturating_add(st.tail_pad);
            }
            off
        }
        _ => 0,
    }
}

fn checked_struct_field_offset(
    struct_idx: usize,
    field_idx: usize,
    checked: &CheckedProgram,
) -> Option<u64> {
    let st = &checked.structs[struct_idx];
    if st.packed {
        return None;
    }
    let mut off = 0u64;
    for (i, (_, ft)) in st.fields.iter().enumerate() {
        let fa = checked_ty_align(ft, checked).max(1);
        off = off.div_ceil(fa).checked_mul(fa)?;
        if i == field_idx {
            return Some(off);
        }
        off = off.checked_add(checked_ty_size(ft, checked))?;
    }
    None
}

fn narrow_scalar_bytes(ty: &Ty, word_bytes: u64) -> Option<u64> {
    match ty {
        Ty::U8 | Ty::I8 | Ty::Bool => Some(1),
        Ty::U16 | Ty::I16 if word_bytes >= 4 => Some(2),
        Ty::U32 | Ty::I32 if word_bytes >= 8 => Some(4),
        _ => None,
    }
}

fn splat_const_word(val: u128, elem_bytes: u64, word_bytes: u64) -> u128 {
    let elem_bits = elem_bytes * 8;
    let lane_mask = (1u128 << elem_bits) - 1;
    let lane = val & lane_mask;
    let mut acc = 0u128;
    let lanes = word_bytes / elem_bytes;
    for i in 0..lanes {
        acc |= lane << (i * elem_bits);
    }
    acc
}

fn assign_to_bin(op: AssignOp) -> BinaryOp {
    match op {
        AssignOp::AddAssign => BinaryOp::Add,
        AssignOp::SubAssign => BinaryOp::Sub,
        AssignOp::MulAssign => BinaryOp::Mul,
        AssignOp::WrapAddAssign => BinaryOp::WrapAdd,
        AssignOp::WrapSubAssign => BinaryOp::WrapSub,
        AssignOp::WrapMulAssign => BinaryOp::WrapMul,
        AssignOp::SatAddAssign => BinaryOp::SatAdd,
        AssignOp::SatSubAssign => BinaryOp::SatSub,
        AssignOp::SatMulAssign => BinaryOp::SatMul,
        AssignOp::BitAndAssign => BinaryOp::BitAnd,
        AssignOp::BitOrAssign => BinaryOp::BitOr,
        AssignOp::BitXorAssign => BinaryOp::BitXor,
        AssignOp::Assign => unreachable!(),
    }
}
