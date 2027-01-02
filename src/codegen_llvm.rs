use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::{self, Write};
use std::path::Path;

use crate::ast::{BinaryOp, Endianness, RegWidth, UnaryOp};
use crate::diag::{Diagnostics, FileMap, Span};
use crate::layout::PrivilegeMode;
use crate::mir::*;
use crate::sema::{
    AtomicKind, AtomicMethod, BarrierIntrinsicOp, BitIntrinsicOp, CacheIntrinsicOp, RotIntrinsicOp,
    Ty,
};

struct DebugMetadata<'a> {
    files: &'a FileMap,
    next_id: u32,
    cu_id: u32,
    subr_type_id: u32,
    file_ids: HashMap<String, u32>,
    loc_ids: HashMap<(u32, usize, usize), u32>,
    last_span_loc: Option<(u32, Span, u32)>,
    defs: Vec<String>,
}

impl<'a> DebugMetadata<'a> {
    fn new(files: &'a FileMap) -> Self {
        let mut d = Self {
            files,
            next_id: 3, // !0 = CU, !1 = Dwarf Version, !2 = Debug Info Version
            cu_id: 0,
            subr_type_id: 0,
            file_ids: HashMap::new(),
            loc_ids: HashMap::new(),
            last_span_loc: None,
            defs: Vec::new(),
        };
        let primary = files.primary_filename().unwrap_or("main.mantle").to_owned();
        let primary_file_id = d.intern_file(&primary);
        let empty_types = d.alloc_id();
        d.defs.push(format!("!{empty_types} = !{{}}"));
        let subr = d.alloc_id();
        d.defs.push(format!(
            "!{subr} = !DISubroutineType(types: !{empty_types})"
        ));
        d.subr_type_id = subr;
        d.defs.insert(
            0,
            format!(
                "!0 = distinct !DICompileUnit(language: DW_LANG_C99, file: !{primary_file_id}, producer: \"mantle\", isOptimized: false, runtimeVersion: 0, emissionKind: FullDebug)"
            ),
        );
        d.defs
            .insert(1, "!1 = !{i32 7, !\"Dwarf Version\", i32 4}".to_owned());
        d.defs.insert(
            2,
            "!2 = !{i32 2, !\"Debug Info Version\", i32 3}".to_owned(),
        );
        d
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn intern_file(&mut self, full_path: &str) -> u32 {
        if let Some(&id) = self.file_ids.get(full_path) {
            return id;
        }
        let p = Path::new(full_path);
        let filename = p.file_name().and_then(|s| s.to_str()).unwrap_or(full_path);
        let directory = p
            .parent()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(".");
        let id = self.alloc_id();
        self.defs.push(format!(
            "!{id} = !DIFile(filename: \"{}\", directory: \"{}\")",
            escape_di_string(filename),
            escape_di_string(directory),
        ));
        self.file_ids.insert(full_path.to_owned(), id);
        id
    }

    fn subprogram(&mut self, name: &str, span: Span) -> u32 {
        let (path, line, _col) = self
            .files
            .resolve_line_col(span)
            .map(|(f, l, c)| (f.to_owned(), l, c))
            .unwrap_or_else(|| ("main.mantle".to_owned(), 1, 1));
        let file_id = self.intern_file(&path);
        let sp_id = self.alloc_id();
        let subr = self.subr_type_id;
        let cu = self.cu_id;
        self.defs.push(format!(
            "!{sp_id} = distinct !DISubprogram(name: \"{}\", scope: !{file_id}, file: !{file_id}, line: {line}, type: !{subr}, scopeLine: {line}, spFlags: DISPFlagDefinition, unit: !{cu})",
            escape_di_string(name),
        ));
        sp_id
    }

    fn location(&mut self, sp_id: u32, span: Span) -> u32 {
        if let Some((last_sp, last_span, last_id)) = self.last_span_loc
            && last_sp == sp_id
            && last_span == span
        {
            return last_id;
        }
        let (line, col) = self
            .files
            .resolve_line_col(span)
            .map(|(_, l, c)| (l, c))
            .unwrap_or((1, 1));
        if let Some(&id) = self.loc_ids.get(&(sp_id, line, col)) {
            self.last_span_loc = Some((sp_id, span, id));
            return id;
        }
        let id = self.alloc_id();
        self.defs.push(format!(
            "!{id} = !DILocation(line: {line}, column: {col}, scope: !{sp_id})"
        ));
        self.loc_ids.insert((sp_id, line, col), id);
        self.last_span_loc = Some((sp_id, span, id));
        id
    }

    fn emit_footer(&self, out: &mut String) {
        writeln!(out).unwrap();
        writeln!(out, "!llvm.dbg.cu = !{{!0}}").unwrap();
        writeln!(out, "!llvm.module.flags = !{{!1, !2}}").unwrap();
        for def in &self.defs {
            writeln!(out, "{def}").unwrap();
        }
    }
}

fn escape_di_string(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn annotate_ir_with_dbg(buf: &mut String, scratch: &mut String, start_len: usize, loc_id: u32) {
    scratch.clear();
    scratch.push_str(&buf[start_len..]);
    buf.truncate(start_len);
    for line in scratch.split_inclusive('\n') {
        let trimmed = line.trim_end_matches('\n');
        let is_inst = trimmed.starts_with("  ")
            && !trimmed.trim_start().starts_with(';')
            && !trimmed.trim_start().starts_with(']')
            && !trimmed.ends_with('[')
            && !trimmed.contains("!dbg !");
        if is_inst {
            buf.push_str(trimmed);
            write!(buf, ", !dbg !{loc_id}").unwrap();
            if line.ends_with('\n') {
                buf.push('\n');
            }
        } else {
            buf.push_str(line);
        }
    }
}

/// Zero-allocation LLVM IR value reference (avoids `format!("%t{n}")` heap churn).
#[derive(Clone)]
enum IrVal {
    Tmp(u32),
    Arg(u32),
    LocalSlot(u32),
    Int(u64),
    Bool(bool),
    Owned(String),
}

impl fmt::Display for IrVal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IrVal::Tmp(n) => write!(f, "%t{n}"),
            IrVal::Arg(n) => write!(f, "%arg.{n}"),
            IrVal::LocalSlot(n) => write!(f, "%l{n}"),
            IrVal::Int(v) => write!(f, "{v}"),
            IrVal::Bool(true) => f.write_str("true"),
            IrVal::Bool(false) => f.write_str("false"),
            IrVal::Owned(s) => f.write_str(s),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CodegenOptions {
    pub opt_for_size: bool,
    pub elide_empty_reset_sections: bool,
    pub pvh_boot: bool,
    pub privilege: PrivilegeMode,
    pub smp: bool,
    pub host_mode: bool,
}

fn is_aarch64_triple(triple: &str) -> bool {
    triple.starts_with("aarch64") || triple.starts_with("arm64")
}

/// Computes which MIR functions will be emitted for the given compilation mode.
pub fn compute_emit_func_mask(
    program: &MirProgram,
    test_mode: bool,
    test_filter: Option<&str>,
    host_mode: bool,
) -> Vec<bool> {
    let whole_program = !host_mode && program.entry_fn.is_some() && !test_mode;
    let n_fns = program.functions.len();
    if whole_program || test_mode {
        let fn_name_to_idx: HashMap<&str, usize> = program
            .functions
            .iter()
            .enumerate()
            .map(|(idx, f)| (f.name.as_str(), idx))
            .collect();
        let address_taken_set: HashSet<&str> = program
            .address_taken_fns
            .iter()
            .map(|s| s.as_str())
            .collect();
        let mut reachable = vec![false; n_fns];
        let mut queue: VecDeque<usize> = VecDeque::new();
        for (idx, f) in program.functions.iter().enumerate() {
            let is_live_root = if test_mode {
                (f.meta.is_test && test_filter.is_none_or(|flt| f.name.contains(flt)))
                    || f.meta.is_irq
                    || f.meta.is_no_mangle
                    || address_taken_set.contains(f.name.as_str())
            } else {
                f.meta.is_entry
                    || f.meta.is_task
                    || f.meta.is_irq
                    || f.meta.is_no_mangle
                    || f.meta.section.is_some()
                    || address_taken_set.contains(f.name.as_str())
            };
            if is_live_root {
                reachable[idx] = true;
                queue.push_back(idx);
            }
        }
        while let Some(fi) = queue.pop_front() {
            let f = &program.functions[fi];
            for b in &f.blocks {
                for s in &b.stmts {
                    match s {
                        MirStmt::CallVoid { callee, .. }
                        | MirStmt::CallSret { callee, .. }
                        | MirStmt::Assign(_, Rvalue::Call { callee, .. }) => {
                            if let Some(&ti) = fn_name_to_idx.get(callee.as_str())
                                && !reachable[ti]
                            {
                                reachable[ti] = true;
                                queue.push_back(ti);
                            }
                        }
                        MirStmt::Asm(asm) => {
                            for tok in asm
                                .raw_template
                                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                                .filter(|t| !t.is_empty())
                            {
                                if let Some(&ti) = fn_name_to_idx.get(tok)
                                    && !reachable[ti]
                                {
                                    reachable[ti] = true;
                                    queue.push_back(ti);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        reachable
    } else {
        vec![true; n_fns]
    }
}

fn check_host_operand(
    op: &Operand,
    program: &MirProgram,
    func_name: &str,
    span: Span,
    diags: &mut Diagnostics,
) {
    if let Operand::ExternSymbolAddr(sym_idx) = op {
        let sym = program
            .extern_symbols
            .get(*sym_idx)
            .map(String::as_str)
            .unwrap_or("<unknown>");
        diags.error(
            "E0801",
            span,
            format!(
                "bare-metal linker symbol '{sym}' in '{func_name}' is not available in '--host' mode"
            ),
        );
    }
}

fn check_host_place(
    place: &MirPlace,
    program: &MirProgram,
    func_name: &str,
    span: Span,
    diags: &mut Diagnostics,
) {
    if let MirPlaceBase::Ptr(op) = &place.base {
        check_host_operand(op, program, func_name, span, diags);
    }
    for proj in &place.projs {
        match proj {
            MirProj::ArrayIndex { index, .. } | MirProj::PtrIndex { index, .. } => {
                check_host_operand(index, program, func_name, span, diags);
            }
            _ => {}
        }
    }
}

/// Rejects bare-metal-only constructs (MMIO register accesses, inline `asm`, `@naked`, `@irq`,
/// privileged `cpu_wait`/`tlb_invalidate`, bare-metal linker symbols) when compiling with `--host`.
pub fn validate_host_mir(
    program: &MirProgram,
    test_mode: bool,
    test_filter: Option<&str>,
    diags: &mut Diagnostics,
) {
    let emit_mask = compute_emit_func_mask(program, test_mode, test_filter, true);

    for (f_idx, func) in program.functions.iter().enumerate() {
        if func.meta.is_naked {
            diags.error(
                "E0801",
                func.span,
                format!(
                    "'@naked' function '{}' is not supported in '--host' mode (bare-metal assembly entry point)",
                    func.name
                ),
            );
            continue;
        }
        if func.meta.is_irq {
            diags.error(
                "E0801",
                func.span,
                format!(
                    "'@irq' interrupt handler '{}' is not supported in '--host' mode (hardware vector tables cannot execute on a hosted OS)",
                    func.name
                ),
            );
            continue;
        }
        if !emit_mask[f_idx] {
            continue;
        }
        for bb in &func.blocks {
            for (s_idx, stmt) in bb.stmts.iter().enumerate() {
                let span = bb.stmt_spans.get(s_idx).copied().unwrap_or(func.span);
                match stmt {
                    MirStmt::Asm(_) => {
                        diags.error(
                            "E0801",
                            span,
                            format!(
                                "inline 'asm(...)' in '{}' is not supported in '--host' mode (bare-metal assembly is target-specific)",
                                func.name
                            ),
                        );
                    }
                    MirStmt::MmioWrite { .. }
                    | MirStmt::MmioBitfieldWriteRw { .. }
                    | MirStmt::MmioBitfieldWriteW1c { .. } => {
                        diags.error(
                            "E0801",
                            span,
                            format!(
                                "MMIO register write in '{}' is not supported in '--host' mode (hardware MMIO addresses cannot be accessed on a hosted OS)",
                                func.name
                            ),
                        );
                    }
                    MirStmt::Assign(_, rv) => match rv {
                        Rvalue::MmioRead { .. } | Rvalue::MmioBitfieldRead { .. } => {
                            diags.error(
                                "E0801",
                                span,
                                format!(
                                    "MMIO register read in '{}' is not supported in '--host' mode (hardware MMIO addresses cannot be accessed on a hosted OS)",
                                    func.name
                                ),
                            );
                        }
                        Rvalue::Use(op)
                        | Rvalue::Unary { operand: op, .. }
                        | Rvalue::BitIntrinsic { operand: op, .. }
                        | Rvalue::Cast { operand: op, .. }
                        | Rvalue::SliceLen(op)
                        | Rvalue::SlicePtr(op)
                        | Rvalue::ShiftOutOfBounds { rhs: op, .. } => {
                            check_host_operand(op, program, &func.name, span, diags);
                        }
                        Rvalue::Binary { lhs, rhs, .. }
                        | Rvalue::SignedDivOverflow { lhs, rhs, .. } => {
                            check_host_operand(lhs, program, &func.name, span, diags);
                            check_host_operand(rhs, program, &func.name, span, diags);
                        }
                        Rvalue::RotIntrinsic { value, shift, .. } => {
                            check_host_operand(value, program, &func.name, span, diags);
                            check_host_operand(shift, program, &func.name, span, diags);
                        }
                        Rvalue::MakeSlice { ptr, len } => {
                            check_host_operand(ptr, program, &func.name, span, diags);
                            check_host_operand(len, program, &func.name, span, diags);
                        }
                        Rvalue::PtrAdd { ptr, index, .. } => {
                            check_host_operand(ptr, program, &func.name, span, diags);
                            check_host_operand(index, program, &func.name, span, diags);
                        }
                        Rvalue::SliceIndex { slice, index, .. } => {
                            check_host_operand(slice, program, &func.name, span, diags);
                            check_host_operand(index, program, &func.name, span, diags);
                        }
                        Rvalue::PlaceRead(p)
                        | Rvalue::AddrOf(p)
                        | Rvalue::AtomicLoad { place: p, .. } => {
                            check_host_place(p, program, &func.name, span, diags);
                        }
                        Rvalue::AtomicRmw { place, value, .. } => {
                            check_host_place(place, program, &func.name, span, diags);
                            check_host_operand(value, program, &func.name, span, diags);
                        }
                        Rvalue::AtomicCas {
                            place,
                            expected,
                            new,
                            ..
                        } => {
                            check_host_place(place, program, &func.name, span, diags);
                            check_host_operand(expected, program, &func.name, span, diags);
                            check_host_operand(new, program, &func.name, span, diags);
                        }
                        Rvalue::Call { args, .. } => {
                            for a in args {
                                check_host_operand(a, program, &func.name, span, diags);
                            }
                        }
                        Rvalue::IndirectCall { callee, args, .. } => {
                            check_host_operand(callee, program, &func.name, span, diags);
                            for a in args {
                                check_host_operand(a, program, &func.name, span, diags);
                            }
                        }
                    },
                    MirStmt::Barrier(BarrierIntrinsicOp::CpuWait) => {
                        diags.error(
                            "E0801",
                            span,
                            format!(
                                "'cpu_wait()' (wfi/hlt) in '{}' is a privileged bare-metal instruction and is not supported in '--host' mode",
                                func.name
                            ),
                        );
                    }
                    MirStmt::Barrier(BarrierIntrinsicOp::TlbInvalidate)
                    | MirStmt::TlbInvalidateAddr(_) => {
                        diags.error(
                            "E0801",
                            span,
                            format!(
                                "'tlb_invalidate' in '{}' is a privileged bare-metal instruction and is not supported in '--host' mode",
                                func.name
                            ),
                        );
                    }
                    MirStmt::CheckedArith { lhs, rhs, .. } => {
                        check_host_operand(lhs, program, &func.name, span, diags);
                        check_host_operand(rhs, program, &func.name, span, diags);
                    }
                    MirStmt::PlaceAssign { place, value } => {
                        check_host_place(place, program, &func.name, span, diags);
                        check_host_operand(value, program, &func.name, span, diags);
                    }
                    MirStmt::AtomicStore { place, value, .. } => {
                        check_host_place(place, program, &func.name, span, diags);
                        check_host_operand(value, program, &func.name, span, diags);
                    }
                    MirStmt::CallVoid { args, .. } => {
                        for a in args {
                            check_host_operand(a, program, &func.name, span, diags);
                        }
                    }
                    MirStmt::CallSret { dst, args, .. } => {
                        check_host_place(dst, program, &func.name, span, diags);
                        for a in args {
                            check_host_operand(a, program, &func.name, span, diags);
                        }
                    }
                    MirStmt::IndirectCallVoid { callee, args } => {
                        check_host_operand(callee, program, &func.name, span, diags);
                        for a in args {
                            check_host_operand(a, program, &func.name, span, diags);
                        }
                    }
                    MirStmt::CacheOp { addr, len, .. } => {
                        check_host_operand(addr, program, &func.name, span, diags);
                        check_host_operand(len, program, &func.name, span, diags);
                    }
                    MirStmt::Trap
                    | MirStmt::AssertFail { .. }
                    | MirStmt::CriticalEnter { .. }
                    | MirStmt::CriticalExit { .. }
                    | MirStmt::Barrier(_) => {}
                }
            }
            let term_span = bb.stmt_spans.last().copied().unwrap_or(func.span);
            match &bb.term {
                Terminator::Branch { cond, .. } => {
                    check_host_operand(cond, program, &func.name, term_span, diags);
                }
                Terminator::Switch { value, .. } => {
                    check_host_operand(value, program, &func.name, term_span, diags);
                }
                Terminator::Return(Some(op)) => {
                    check_host_operand(op, program, &func.name, term_span, diags);
                }
                Terminator::Goto(_) | Terminator::Return(None) | Terminator::Unreachable => {}
            }
        }
    }
}

pub fn emit_llvm_ir(
    program: &MirProgram,
    target_triple: &str,
    ptr_bits: u8,
    has_flash: bool,
    debug_files: Option<&FileMap>,
) -> String {
    emit_llvm_ir_inner(
        program,
        target_triple,
        ptr_bits,
        has_flash,
        CodegenOptions::default(),
        debug_files,
        None,
    )
}

pub fn emit_llvm_ir_with_opt(
    program: &MirProgram,
    target_triple: &str,
    ptr_bits: u8,
    has_flash: bool,
    opt_for_size: bool,
    debug_files: Option<&FileMap>,
) -> String {
    emit_llvm_ir_inner(
        program,
        target_triple,
        ptr_bits,
        has_flash,
        CodegenOptions {
            opt_for_size,
            elide_empty_reset_sections: false,
            pvh_boot: false,
            privilege: PrivilegeMode::Default,
            smp: false,
            host_mode: false,
        },
        debug_files,
        None,
    )
}

pub fn emit_llvm_ir_with_options(
    program: &MirProgram,
    target_triple: &str,
    ptr_bits: u8,
    has_flash: bool,
    cg_opts: CodegenOptions,
    debug_files: Option<&FileMap>,
) -> String {
    emit_llvm_ir_inner(
        program,
        target_triple,
        ptr_bits,
        has_flash,
        cg_opts,
        debug_files,
        None,
    )
}

pub fn emit_test_llvm_ir(
    program: &MirProgram,
    target_triple: &str,
    ptr_bits: u8,
    has_flash: bool,
    debug_files: Option<&FileMap>,
    test_files: &FileMap,
) -> String {
    emit_test_llvm_ir_filtered(
        program,
        target_triple,
        ptr_bits,
        has_flash,
        debug_files,
        test_files,
        None,
    )
}

pub fn emit_test_llvm_ir_filtered(
    program: &MirProgram,
    target_triple: &str,
    ptr_bits: u8,
    has_flash: bool,
    debug_files: Option<&FileMap>,
    test_files: &FileMap,
    filter: Option<&str>,
) -> String {
    emit_llvm_ir_inner(
        program,
        target_triple,
        ptr_bits,
        has_flash,
        CodegenOptions::default(),
        debug_files,
        Some((test_files, filter)),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn emit_test_llvm_ir_with_options(
    program: &MirProgram,
    target_triple: &str,
    ptr_bits: u8,
    has_flash: bool,
    cg_opts: CodegenOptions,
    debug_files: Option<&FileMap>,
    test_files: &FileMap,
    filter: Option<&str>,
) -> String {
    emit_llvm_ir_inner(
        program,
        target_triple,
        ptr_bits,
        has_flash,
        cg_opts,
        debug_files,
        Some((test_files, filter)),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn emit_test_llvm_ir_with_opt(
    program: &MirProgram,
    target_triple: &str,
    ptr_bits: u8,
    has_flash: bool,
    opt_for_size: bool,
    debug_files: Option<&FileMap>,
    test_files: &FileMap,
    filter: Option<&str>,
) -> String {
    emit_llvm_ir_inner(
        program,
        target_triple,
        ptr_bits,
        has_flash,
        CodegenOptions {
            opt_for_size,
            elide_empty_reset_sections: false,
            pvh_boot: false,
            privilege: PrivilegeMode::Default,
            smp: false,
            host_mode: false,
        },
        debug_files,
        Some((test_files, filter)),
    )
}

fn emit_llvm_ir_inner(
    program: &MirProgram,
    target_triple: &str,
    ptr_bits: u8,
    has_flash: bool,
    cg_opts: CodegenOptions,
    debug_files: Option<&FileMap>,
    test_cfg: Option<(&FileMap, Option<&str>)>,
) -> String {
    let opt_for_size = cg_opts.opt_for_size;
    let test_files = test_cfg.map(|(f, _)| f);
    let test_filter = test_cfg.and_then(|(_, flt)| flt);
    let mut out = String::with_capacity(program.functions.len() * 512 + 4096);
    let ptr_int = if ptr_bits == 32 { "i32" } else { "i64" };
    let is_riscv = target_triple.starts_with("riscv");
    let is_thumb = target_triple.starts_with("thumb");
    let test_mode = test_files.is_some();
    let host_mode = cg_opts.host_mode;
    let whole_program = !host_mode && program.entry_fn.is_some() && !test_mode;
    let closed_world = !host_mode && (whole_program || test_mode) && program.extern_fns.is_empty();
    let auto_reset = !host_mode && (test_mode || program.uses_auto_reset());
    let mut dbg = debug_files.map(DebugMetadata::new);

    // Whole-program call-graph reachability pruning (after full `sema` + safety checks):
    // when `@entry` is present OR in `test_mode`, BFS from live roots across calls and inline-asm
    // symbol refs so unreachable HAL/helper functions (and compile-time-only `const fn` constructors)
    // are never emitted to `.ll` or compiled by `clang`.
    let emit_func_mask = compute_emit_func_mask(program, test_mode, test_filter, host_mode);

    // Collect symbol names mentioned in inline `asm` of emitted functions (so they keep `dso_local`),
    // and track whether any emitted function uses `critical { ... }`.
    let mut asm_referenced_syms: HashSet<String> = HashSet::new();
    let mut asm_mentions_data_or_bss = false;
    let mut any_emitted_critical = false;
    for (f_idx, f) in program.functions.iter().enumerate() {
        if !emit_func_mask[f_idx] {
            continue;
        }
        for b in &f.blocks {
            for s in &b.stmts {
                match s {
                    MirStmt::Asm(asm) => {
                        if asm.raw_template.contains(".data")
                            || asm.raw_template.contains(".bss")
                            || asm.raw_template.contains("__data_")
                            || asm.raw_template.contains("__bss_")
                        {
                            asm_mentions_data_or_bss = true;
                        }
                        for tok in asm
                            .raw_template
                            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                            .filter(|t| !t.is_empty())
                        {
                            asm_referenced_syms.insert(tok.to_owned());
                        }
                    }
                    MirStmt::CriticalEnter { .. } => {
                        any_emitted_critical = true;
                    }
                    _ => {}
                }
            }
        }
    }
    writeln!(
        out,
        "; Generated by Mantle compiler (pure-Rust MIR -> LLVM IR)"
    )
    .unwrap();
    if !host_mode {
        if is_riscv && ptr_bits == 64 {
            writeln!(
                out,
                "target datalayout = \"e-m:e-p:64:64-i64:64-i128:128-n32:64-S128\""
            )
            .unwrap();
        } else if is_riscv && ptr_bits == 32 {
            writeln!(out, "target datalayout = \"e-m:e-p:32:32-i64:64-n32-S128\"").unwrap();
        } else if is_aarch64_triple(target_triple) {
            writeln!(
                out,
                "target datalayout = \"e-m:e-i8:8:32-i16:16:32-i64:64-i128:128-n32:64-S128-Fn32\""
            )
            .unwrap();
        } else if is_thumb {
            writeln!(
                out,
                "target datalayout = \"e-m:e-p:32:32-Fi8-i64:64-v128:64:128-a:0:32-n32-S64\""
            )
            .unwrap();
        } else if target_triple.starts_with("x86_64") {
            writeln!(
                out,
                "target datalayout = \"e-m:e-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128\""
            )
            .unwrap();
        }
    }
    writeln!(out, "target triple = \"{target_triple}\"").unwrap();
    writeln!(out).unwrap();
    writeln!(out, "%Slice = type {{ ptr, {ptr_int} }}").unwrap();
    let tgt_endian = target_endian(target_triple);
    for st in &program.structs {
        if st.transparent {
            continue;
        }
        let mut fields_str: Vec<Cow<'static, str>> = st
            .fields
            .iter()
            .map(|t| llvm_ty(t, program, ptr_bits))
            .collect();
        if !st.packed && st.tail_pad > 0 {
            fields_str.push(Cow::Owned(format!("[{} x i8]", st.tail_pad)));
        }
        if st.packed {
            writeln!(
                out,
                "%struct.{} = type <{{ {} }}>",
                st.name,
                fields_str.join(", ")
            )
            .unwrap();
        } else {
            writeln!(
                out,
                "%struct.{} = type {{ {} }}",
                st.name,
                fields_str.join(", ")
            )
            .unwrap();
        }
    }
    for en in &program.enums {
        if en.is_tagged {
            let tag_lt = llvm_ty(&en.backing_ty, program, ptr_bits);
            let (chunk_ty, count) = tagged_payload_chunk(en.payload_size, en.payload_align);
            let chunk_lt = llvm_ty(&chunk_ty, program, ptr_bits);
            writeln!(
                out,
                "%enum.{} = type {{ {tag_lt}, [{count} x {chunk_lt}] }}",
                en.name
            )
            .unwrap();
        }
    }
    writeln!(out).unwrap();

    // Emit read-only string constants
    for (idx, bytes) in program.rodata.iter().enumerate() {
        let escaped = escape_llvm_bytes(bytes);
        writeln!(
            out,
            "@.str.{idx} = private unnamed_addr constant [{} x i8] c\"{escaped}\", align 1",
            bytes.len()
        )
        .unwrap();
    }
    if !program.rodata.is_empty() {
        writeln!(out).unwrap();
    }

    // Emit static globals (.rodata / .data / .bss) and extern linker symbols
    for st in &program.statics {
        let lt = llvm_ty(&st.ty, program, ptr_bits);
        if st.is_extern {
            writeln!(out, "@{} = external global {lt}", st.name).unwrap();
            continue;
        }
        let init_str = match &st.init {
            Some(init) => emit_mir_const(init, &st.ty, program, ptr_bits, tgt_endian, false),
            None => "zeroinitializer".to_owned(),
        };
        let nat_align = ty_align(&st.ty, program, ptr_bits);
        let forced_align = st.align.unwrap_or(1);
        let eff_align = if let Ty::Atomic(ak) = st.ty {
            (atomic_align(ak, ptr_bits) as u64).max(forced_align)
        } else {
            nat_align.max(forced_align)
        };
        let align = if st.align.is_some() || matches!(st.ty, Ty::Atomic(_)) || eff_align > 1 {
            format!(", align {eff_align}")
        } else {
            String::new()
        };
        if st.is_internal && !st.mutable {
            writeln!(
                out,
                "@{} = private unnamed_addr constant {lt} {init_str}{align}",
                st.name
            )
            .unwrap();
            continue;
        }
        let is_writable = st.mutable || ty_contains_atomic(&st.ty, program);
        let kind = if is_writable { "global" } else { "constant" };
        let sec = if host_mode {
            String::new()
        } else {
            match &st.section {
                Some(s) => format!(", section \"{s}\""),
                None => String::new(),
            }
        };
        let is_internal_static =
            closed_world && st.section.is_none() && !asm_referenced_syms.contains(&st.name);
        let linkage = if is_internal_static {
            "internal"
        } else {
            "dso_local"
        };
        writeln!(
            out,
            "@{} = {linkage} {kind} {lt} {init_str}{sec}{align}",
            st.name
        )
        .unwrap();
    }
    // Emit zero-sized external linker symbols (`extern symbol __bss_start;`)
    for name in &program.extern_symbols {
        if !program.statics.iter().any(|s| s.name == *name) {
            writeln!(out, "@{name} = external global [0 x i8]").unwrap();
        }
    }
    if !program.statics.is_empty() || !program.extern_symbols.is_empty() {
        writeln!(out).unwrap();
    }

    let mut uses_trap = false;
    let mut overflow_intrinsics: BTreeSet<(String, String)> = BTreeSet::new(); // (name, llvm_ty)
    let mut sat_intrinsics: BTreeSet<(String, String)> = BTreeSet::new();
    let mut extra_intrinsics: BTreeSet<String> = BTreeSet::new();
    let mut test_assert_msgs: HashMap<(u32, u32), (usize, usize)> = HashMap::new();
    let mut test_assert_defs: Vec<(usize, Vec<u8>)> = Vec::new();

    for (f_idx, f) in program.functions.iter().enumerate() {
        if !emit_func_mask[f_idx] {
            continue;
        }
        for b in &f.blocks {
            for s in &b.stmts {
                match s {
                    MirStmt::Trap => uses_trap = true,
                    MirStmt::AssertFail { span } => {
                        if let Some(files) = test_files {
                            let key = (span.start, span.end);
                            test_assert_msgs.entry(key).or_insert_with(|| {
                                let id = test_assert_defs.len();
                                let msg =
                                    if let Some((fname, line, _)) = files.resolve_line_col(*span) {
                                        format!("[mantle-test] ASSERT {fname}:{line}\n")
                                    } else {
                                        "[mantle-test] ASSERT <unknown>:0\n".to_owned()
                                    };
                                let bytes = msg.into_bytes();
                                let len = bytes.len();
                                test_assert_defs.push((id, bytes));
                                (id, len)
                            });
                        } else {
                            uses_trap = true;
                        }
                    }
                    MirStmt::CheckedArith { op, ty, .. } => {
                        let lt = llvm_ty(ty, program, ptr_bits);
                        let name = overflow_intrinsic_name(*op, ty.is_signed(), &lt);
                        overflow_intrinsics.insert((name, lt.into_owned()));
                    }
                    MirStmt::PlaceAssign { place, .. } => {
                        if let Some(lt) = place_bswap_llvm_ty(place, program, ptr_bits, tgt_endian)
                        {
                            extra_intrinsics
                                .insert(format!("declare {lt} @llvm.bswap.{lt}({lt}) #6"));
                        }
                    }
                    MirStmt::Assign(_, Rvalue::PlaceRead(place)) => {
                        if let Some(lt) = place_bswap_llvm_ty(place, program, ptr_bits, tgt_endian)
                        {
                            extra_intrinsics
                                .insert(format!("declare {lt} @llvm.bswap.{lt}({lt}) #6"));
                        }
                    }
                    MirStmt::Assign(_, Rvalue::BitIntrinsic { op, ty, .. }) => {
                        let lt = llvm_ty(ty, program, ptr_bits);
                        let decl = match op {
                            BitIntrinsicOp::Clz => {
                                format!("declare {lt} @llvm.ctlz.{lt}({lt}, i1) #6")
                            }
                            BitIntrinsicOp::Ctz => {
                                format!("declare {lt} @llvm.cttz.{lt}({lt}, i1) #6")
                            }
                            BitIntrinsicOp::Popcnt => {
                                format!("declare {lt} @llvm.ctpop.{lt}({lt}) #6")
                            }
                            BitIntrinsicOp::Bswap => {
                                format!("declare {lt} @llvm.bswap.{lt}({lt}) #6")
                            }
                            BitIntrinsicOp::Bitrev => {
                                format!("declare {lt} @llvm.bitreverse.{lt}({lt}) #6")
                            }
                        };
                        extra_intrinsics.insert(decl);
                    }
                    MirStmt::Assign(_, Rvalue::RotIntrinsic { op, ty, .. }) => {
                        let lt = llvm_ty(ty, program, ptr_bits);
                        let name = match op {
                            RotIntrinsicOp::Rotl => "fshl",
                            RotIntrinsicOp::Rotr => "fshr",
                        };
                        extra_intrinsics.insert(format!(
                            "declare {lt} @llvm.{name}.{lt}({lt}, {lt}, {lt}) #6"
                        ));
                    }
                    MirStmt::Assign(_, Rvalue::Binary { op, lhs, .. }) => {
                        let op_ty = lhs.ty();
                        let lt = llvm_ty(&op_ty, program, ptr_bits);
                        match op {
                            BinaryOp::SatAdd => {
                                let pfx = if op_ty.is_signed() { "sadd" } else { "uadd" };
                                sat_intrinsics
                                    .insert((format!("llvm.{pfx}.sat.{lt}"), lt.into_owned()));
                            }
                            BinaryOp::SatSub => {
                                let pfx = if op_ty.is_signed() { "ssub" } else { "usub" };
                                sat_intrinsics
                                    .insert((format!("llvm.{pfx}.sat.{lt}"), lt.into_owned()));
                            }
                            BinaryOp::SatMul => {
                                let name = overflow_intrinsic_name(
                                    MirOverflowOp::Mul,
                                    op_ty.is_signed(),
                                    &lt,
                                );
                                overflow_intrinsics.insert((name, lt.into_owned()));
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    if uses_trap {
        writeln!(out, "declare void @llvm.trap() #5").unwrap();
    }
    for (name, lt) in &overflow_intrinsics {
        writeln!(out, "declare {{ {lt}, i1 }} @{name}({lt}, {lt}) #6").unwrap();
    }
    for (name, lt) in &sat_intrinsics {
        writeln!(out, "declare {lt} @{name}({lt}, {lt}) #6").unwrap();
    }
    for decl in &extra_intrinsics {
        writeln!(out, "{decl}").unwrap();
    }
    if uses_trap
        || !overflow_intrinsics.is_empty()
        || !sat_intrinsics.is_empty()
        || !extra_intrinsics.is_empty()
    {
        writeln!(out).unwrap();
    }

    for ef in &program.extern_fns {
        let ret = llvm_ty(&ef.ret_ty, program, ptr_bits);
        let params: Vec<Cow<'static, str>> = ef
            .params
            .iter()
            .map(|t| llvm_ty(t, program, ptr_bits))
            .collect();
        let linkage_hint = if host_mode { "" } else { "dso_local " };
        writeln!(
            out,
            "declare {linkage_hint}{ret} @{}({}) #0",
            ef.name,
            params.join(", ")
        )
        .unwrap();
    }
    if !program.extern_fns.is_empty() {
        writeln!(out).unwrap();
    }

    for (id, bytes) in &test_assert_defs {
        let escaped = escape_llvm_bytes(bytes);
        writeln!(
            out,
            "@.test.assert.{id} = private unnamed_addr constant [{} x i8] c\"{escaped}\", align 1",
            bytes.len()
        )
        .unwrap();
    }
    if !test_assert_defs.is_empty() {
        writeln!(out).unwrap();
    }

    // Closed-world static value-range analysis: attach `!range !{iN 0, iN (max+1)}` to loads
    // from non-escaped statics/atomics whose initializer & every write are provably bounded.
    let mut extra_md_defs: Vec<String> = Vec::new();
    let mut range_md_cache: HashMap<(String, u128), u32> = HashMap::new();
    let mut static_range_md: HashMap<usize, u32> = HashMap::new();
    let has_eligible_static = closed_world
        && program.statics.iter().any(|st| {
            !st.is_extern
                && st.section.is_none()
                && !asm_referenced_syms.contains(&st.name)
                && scalar_unsigned_bits(&st.ty, ptr_bits).is_some()
        });
    if has_eligible_static {
        let static_upper =
            compute_static_ranges(program, &emit_func_mask, &asm_referenced_syms, ptr_bits);
        for (sid, (lt, upper)) in static_upper {
            let md_id = *range_md_cache
                .entry((lt.clone(), upper))
                .or_insert_with(|| {
                    if let Some(d) = dbg.as_mut() {
                        let id = d.alloc_id();
                        d.defs.push(format!("!{id} = !{{{lt} 0, {lt} {upper}}}"));
                        id
                    } else {
                        let id = extra_md_defs.len() as u32;
                        extra_md_defs.push(format!("!{id} = !{{{lt} 0, {lt} {upper}}}"));
                        id
                    }
                });
            static_range_md.insert(sid, md_id);
        }
    }

    // Compute which functions may transitively modify RISC-V `mstatus`/`sstatus` (only if `critical` is used).
    let fn_may_modify_status_csr = if is_riscv && any_emitted_critical {
        compute_fn_may_modify_status_csr(program)
    } else {
        HashSet::new()
    };

    let mut uses_noreturn_fn = false;
    for (f_idx, func) in program.functions.iter().enumerate() {
        if !emit_func_mask[f_idx] {
            continue;
        }
        if !func.meta.is_naked && !func.meta.is_irq && func.ret_ty == Ty::Never {
            uses_noreturn_fn = true;
        }
        let is_internal = whole_program
            && !func.meta.is_entry
            && !func.meta.is_task
            && !func.meta.is_naked
            && !func.meta.is_irq
            && !func.meta.is_test
            && !func.meta.is_no_mangle
            && func.meta.section.is_none()
            && !program.address_taken_fns.iter().any(|n| n == &func.name)
            && !asm_referenced_syms.contains(&func.name);
        let safe_csrw_saved = if is_riscv && any_emitted_critical && !func.meta.is_naked {
            compute_safe_csrw_locals(program, func, &fn_may_modify_status_csr)
        } else {
            HashSet::new()
        };
        emit_function(
            &mut out,
            program,
            func,
            target_triple,
            ptr_bits,
            is_riscv,
            cg_opts.privilege,
            cg_opts.smp,
            test_mode,
            host_mode,
            is_internal,
            &test_assert_msgs,
            &static_range_md,
            &safe_csrw_saved,
            dbg.as_mut(),
        );
        writeln!(out).unwrap();
    }

    let has_aarch64_irq = !host_mode
        && !test_mode
        && is_aarch64_triple(target_triple)
        && program.functions.iter().any(|f| f.meta.is_irq);

    let has_x86_64_irq = !host_mode
        && target_triple.starts_with("x86_64")
        && !test_mode
        && program.functions.iter().any(|f| f.meta.is_irq);
    if !host_mode
        && target_triple.starts_with("x86_64")
        && cg_opts.pvh_boot
        && (test_mode || auto_reset)
    {
        emit_x86_64_pvh_boot(&mut out);
        writeln!(out).unwrap();
    }

    if test_mode {
        if host_mode {
            writeln!(out, "declare void @__mantle_test_fail(ptr, {ptr_int}) #2").unwrap();
            writeln!(out).unwrap();
        } else {
            let test_reset_plan = ResetSectionPlan {
                emit_data_copy: has_flash,
                unroll_data_copy: false,
                emit_bss_zero: true,
                unroll_bss_zero: !opt_for_size,
            };
            emit_test_harness(
                &mut out,
                program,
                target_triple,
                ptr_bits,
                cg_opts.privilege,
                test_filter,
            );
            writeln!(out).unwrap();
            emit_auto_reset(
                &mut out,
                "__mantle_test_runner",
                target_triple,
                ptr_bits,
                program.has_fpu,
                false,
                false,
                cg_opts.pvh_boot,
                cg_opts.privilege,
                false,
                test_reset_plan,
            );
            writeln!(out).unwrap();
        }
    } else if auto_reset && let Some(entry_name) = &program.entry_fn {
        let preserve_boot_args = program
            .functions
            .iter()
            .find(|f| f.meta.is_entry)
            .is_some_and(|f| !f.params.is_empty());
        let reset_plan = compute_reset_section_plan(
            program,
            ptr_bits,
            has_flash,
            whole_program,
            cg_opts,
            asm_mentions_data_or_bss,
        );
        emit_auto_reset(
            &mut out,
            entry_name,
            target_triple,
            ptr_bits,
            program.has_fpu,
            has_aarch64_irq,
            has_x86_64_irq,
            cg_opts.pvh_boot,
            cg_opts.privilege,
            preserve_boot_args,
            reset_plan,
        );
        writeln!(out).unwrap();
    }

    if has_aarch64_irq {
        emit_aarch64_vectors(&mut out, program);
        writeln!(out).unwrap();
    }
    if has_x86_64_irq {
        emit_x86_64_idt(&mut out, program);
        writeln!(out).unwrap();
    }

    let has_custom_vectors = program
        .statics
        .iter()
        .any(|s| s.section.as_deref() == Some(".vectors"));
    if !host_mode && is_thumb && !has_custom_vectors && (test_mode || program.entry_fn.is_some()) {
        let reset_sym = if auto_reset {
            "__mantle_reset"
        } else {
            program.entry_fn.as_deref().unwrap_or("_start")
        };
        emit_cortex_m_vectors(&mut out, program, reset_sym, test_mode);
        writeln!(out).unwrap();
    }

    let size_attrs = if opt_for_size { "minsize optsize " } else { "" };
    writeln!(
        out,
        "attributes #0 = {{ {size_attrs}nounwind nobuiltin \"no-builtins\" }}"
    )
    .unwrap();
    writeln!(
        out,
        "attributes #1 = {{ naked noreturn nounwind nobuiltin \"no-builtins\" }}"
    )
    .unwrap();
    writeln!(out, "attributes #2 = {{ noreturn nounwind }}").unwrap();
    writeln!(out, "attributes #3 = {{ nounwind }}").unwrap();
    if is_riscv {
        let intr_mode = if cg_opts.privilege.is_riscv_supervisor() {
            "supervisor"
        } else {
            "machine"
        };
        writeln!(
            out,
            "attributes #4 = {{ {size_attrs}nounwind nobuiltin \"no-builtins\" \"interrupt\"=\"{intr_mode}\" }}"
        )
        .unwrap();
    } else {
        writeln!(
            out,
            "attributes #4 = {{ {size_attrs}nounwind nobuiltin \"no-builtins\" }}"
        )
        .unwrap();
    }
    if uses_trap {
        writeln!(out, "attributes #5 = {{ cold noreturn nounwind }}").unwrap();
    }
    if !overflow_intrinsics.is_empty() || !sat_intrinsics.is_empty() || !extra_intrinsics.is_empty()
    {
        writeln!(out, "attributes #6 = {{ nocallback nofree nosync nounwind speculatable willreturn memory(none) }}").unwrap();
    }
    if uses_noreturn_fn {
        writeln!(
            out,
            "attributes #7 = {{ {size_attrs}noreturn nounwind nobuiltin \"no-builtins\" }}"
        )
        .unwrap();
    }

    if let Some(d) = &dbg {
        d.emit_footer(&mut out);
    } else if !extra_md_defs.is_empty() {
        writeln!(out).unwrap();
        for def in &extra_md_defs {
            writeln!(out, "{def}").unwrap();
        }
    }

    out
}

#[allow(clippy::too_many_arguments)]
fn emit_function(
    out: &mut String,
    program: &MirProgram,
    func: &MirFunction,
    target_triple: &str,
    ptr_bits: u8,
    is_riscv: bool,
    privilege: PrivilegeMode,
    smp: bool,
    test_mode: bool,
    host_mode: bool,
    is_internal: bool,
    test_assert_msgs: &HashMap<(u32, u32), (usize, usize)>,
    static_range_md: &HashMap<usize, u32>,
    safe_csrw_saved: &HashSet<LocalId>,
    mut dbg: Option<&mut DebugMetadata<'_>>,
) {
    let ret = if func.sret_param.is_some() {
        Cow::Borrowed("void")
    } else {
        llvm_ty(&func.ret_ty, program, ptr_bits)
    };
    let mut params_str = String::new();
    if let Some(sret_lid) = func.sret_param {
        let sret_ty = llvm_ty(&func.ret_ty, program, ptr_bits);
        let sret_align = ty_align(&func.ret_ty, program, ptr_bits);
        write!(
            params_str,
            "ptr noalias sret({sret_ty}) align {sret_align} %arg.{}",
            sret_lid.0
        )
        .unwrap();
    }
    for (i, (lid, ty)) in func.params.iter().enumerate() {
        if i > 0 || func.sret_param.is_some() {
            params_str.push_str(", ");
        }
        write!(
            params_str,
            "{} %arg.{}",
            llvm_ty(ty, program, ptr_bits),
            lid.0
        )
        .unwrap();
    }

    let section = if host_mode {
        String::new()
    } else if let Some(sec) = &func.meta.section {
        format!(" section \"{sec}\"")
    } else if !test_mode && func.meta.is_entry && func.meta.is_naked {
        " section \".text.entry\"".to_string()
    } else if func.meta.is_irq {
        " section \".text.irq\"".to_string()
    } else {
        String::new()
    };

    let align = if func.meta.is_irq && is_riscv {
        " align 4"
    } else {
        ""
    };

    let attr_group = if func.meta.is_naked {
        "#1"
    } else if func.meta.is_irq {
        "#4"
    } else if func.ret_ty == Ty::Never {
        "#7"
    } else {
        "#0"
    };

    let sp_id = if !func.meta.is_naked {
        dbg.as_deref_mut()
            .map(|d| d.subprogram(&func.name, func.span))
    } else {
        None
    };
    let dbg_header = match sp_id {
        Some(id) => format!(" !dbg !{id}"),
        None => String::new(),
    };

    let linkage = if is_internal { "internal" } else { "dso_local" };
    writeln!(
        out,
        "define {linkage} {ret} @{}({params_str}) {attr_group}{section}{align}{dbg_header} {{",
        func.name
    )
    .unwrap();

    let ssa_locals = if func.meta.is_naked {
        Vec::new()
    } else {
        compute_ssa_locals(func, program)
    };
    let mut ssa_vals = vec![None; func.locals.len()];
    if !func.meta.is_naked {
        if let Some(sret_lid) = func.sret_param
            && ssa_locals[sret_lid.0 as usize]
        {
            ssa_vals[sret_lid.0 as usize] = Some(IrVal::Arg(sret_lid.0));
        }
        for &(lid, _) in &func.params {
            if ssa_locals[lid.0 as usize] {
                ssa_vals[lid.0 as usize] = Some(IrVal::Arg(lid.0));
            }
        }
    }
    let dbg_scratch = if sp_id.is_some() {
        String::with_capacity(256)
    } else {
        String::new()
    };
    let mut emitter = FnEmitter {
        out,
        program,
        func,
        target_triple,
        ptr_bits,
        privilege,
        smp,
        tmp_counter: 0,
        test_mode,
        host_mode,
        test_assert_msgs,
        static_range_md,
        safe_csrw_saved,
        ssa_locals,
        ssa_vals,
        sp_id,
        dbg,
        dbg_scratch,
    };
    emitter.emit();

    writeln!(out, "}}").unwrap();
}

struct FnEmitter<'a, 'd> {
    out: &'a mut String,
    program: &'a MirProgram,
    func: &'a MirFunction,
    target_triple: &'a str,
    ptr_bits: u8,
    privilege: PrivilegeMode,
    smp: bool,
    tmp_counter: u32,
    test_mode: bool,
    host_mode: bool,
    test_assert_msgs: &'a HashMap<(u32, u32), (usize, usize)>,
    static_range_md: &'a HashMap<usize, u32>,
    safe_csrw_saved: &'a HashSet<LocalId>,
    ssa_locals: Vec<bool>,
    ssa_vals: Vec<Option<IrVal>>,
    sp_id: Option<u32>,
    dbg: Option<&'a mut DebugMetadata<'d>>,
    dbg_scratch: String,
}

impl<'a, 'd> FnEmitter<'a, 'd> {
    fn ptr_int(&self) -> &'static str {
        if self.ptr_bits == 32 { "i32" } else { "i64" }
    }
    fn next_tmp(&mut self) -> IrVal {
        let n = self.tmp_counter;
        self.tmp_counter += 1;
        IrVal::Tmp(n)
    }

    fn emit(&mut self) {
        if self.func.meta.is_naked {
            // @naked functions MUST NOT emit allocas or frame setup; emit inline asm only.
            writeln!(self.out, "bb0:").unwrap();
            for bb in &self.func.blocks {
                for stmt in &bb.stmts {
                    if let MirStmt::Asm(asm) = stmt {
                        let esc = escape_llvm_asm(&asm.llvm_template);
                        let clob = asm
                            .clobbers
                            .iter()
                            .map(|c| format!("~{{{c}}}"))
                            .collect::<Vec<_>>()
                            .join(",");
                        let attr = if asm.noreturn { "#2" } else { "#3" };
                        writeln!(
                            self.out,
                            "  call void asm sideeffect \"{esc}\", \"{clob}\"() {attr}"
                        )
                        .unwrap();
                    }
                }
            }
            writeln!(self.out, "  unreachable").unwrap();
            return;
        }

        for (bb_idx, bb) in self.func.blocks.iter().enumerate() {
            writeln!(self.out, "bb{}:", bb.id.0).unwrap();

            // Allocate stack slots for non-SSA locals in the entry block.
            if bb_idx == 0 {
                for local in &self.func.locals {
                    if !is_zst(&local.ty) && !self.ssa_locals[local.id.0 as usize] {
                        let a =
                            ty_align(&local.ty, self.program, self.ptr_bits).max(local.min_align);
                        if a > 1 {
                            writeln!(
                                self.out,
                                "  %l{} = alloca {}, align {a}",
                                local.id.0,
                                llvm_ty(&local.ty, self.program, self.ptr_bits)
                            )
                            .unwrap();
                        } else {
                            writeln!(
                                self.out,
                                "  %l{} = alloca {}",
                                local.id.0,
                                llvm_ty(&local.ty, self.program, self.ptr_bits)
                            )
                            .unwrap();
                        }
                    }
                }
                if let Some(sret_lid) = self.func.sret_param
                    && !self.ssa_locals[sret_lid.0 as usize]
                {
                    writeln!(
                        self.out,
                        "  store ptr %arg.{}, ptr %l{}",
                        sret_lid.0, sret_lid.0
                    )
                    .unwrap();
                }
                for (lid, ty) in &self.func.params {
                    if !is_zst(ty) && !self.ssa_locals[lid.0 as usize] {
                        let lt = llvm_ty(ty, self.program, self.ptr_bits);
                        writeln!(self.out, "  store {lt} %arg.{}, ptr %l{}", lid.0, lid.0).unwrap();
                    }
                }
            }

            for (stmt_idx, stmt) in bb.stmts.iter().enumerate() {
                let start_len = self.out.len();
                self.emit_stmt(stmt);
                if let (Some(sp), Some(d)) = (self.sp_id, self.dbg.as_deref_mut()) {
                    let span = bb
                        .stmt_spans
                        .get(stmt_idx)
                        .copied()
                        .unwrap_or(self.func.span);
                    let loc = d.location(sp, span);
                    annotate_ir_with_dbg(self.out, &mut self.dbg_scratch, start_len, loc);
                }
            }
            let term_start = self.out.len();
            self.emit_term(&bb.term);
            if !matches!(bb.term, Terminator::Switch { .. })
                && let (Some(sp), Some(d)) = (self.sp_id, self.dbg.as_deref_mut())
            {
                let span = bb.stmt_spans.last().copied().unwrap_or(self.func.span);
                let loc = d.location(sp, span);
                annotate_ir_with_dbg(self.out, &mut self.dbg_scratch, term_start, loc);
            }
        }
    }

    fn emit_operand(&mut self, op: &Operand) -> IrVal {
        match op {
            Operand::Local(lid, ty) => {
                if let Some(ssa) = &self.ssa_vals[lid.0 as usize] {
                    return ssa.clone();
                }
                let tmp = self.next_tmp();
                writeln!(
                    self.out,
                    "  {tmp} = load {}, ptr %l{}",
                    llvm_ty(ty, self.program, self.ptr_bits),
                    lid.0
                )
                .unwrap();
                tmp
            }
            Operand::IntConst(v, ty) => {
                let eff_ty = match ty {
                    Ty::Enum(idx) => &self.program.enums[*idx].backing_ty,
                    other => other,
                };
                // Mask to bit-width so negative / large literals format cleanly.
                let bits = match eff_ty {
                    Ty::MmioHandle(_) => self.ptr_bits as u32,
                    _ => eff_ty.int_bits_for(self.ptr_bits).unwrap_or(64),
                };
                let masked = if bits == 64 {
                    *v as u64
                } else {
                    (*v as u64) & ((1u64 << bits) - 1)
                };
                IrVal::Int(masked)
            }
            Operand::FloatConst(v, ty) => IrVal::Owned(format_llvm_float(*v, ty)),
            Operand::BoolConst(b) => IrVal::Bool(*b),
            Operand::ExternSymbolAddr(id) => {
                let name = &self.program.extern_symbols[*id];
                let int_ty = if self.ptr_bits == 32 { "i32" } else { "i64" };
                IrVal::Owned(format!("ptrtoint (ptr @{name} to {int_ty})"))
            }
            Operand::FnAddr(name, _) => IrVal::Owned(format!("@{name}")),
            Operand::StrConst { id, len } => {
                let t0 = self.next_tmp();
                let t1 = self.next_tmp();
                writeln!(
                    self.out,
                    "  {t0} = insertvalue %Slice undef, ptr @.str.{id}, 0"
                )
                .unwrap();
                writeln!(
                    self.out,
                    "  {t1} = insertvalue %Slice {t0}, {} {len}, 1",
                    self.ptr_int()
                )
                .unwrap();
                t1
            }
        }
    }

    fn emit_place_ptr(&mut self, place: &MirPlace) -> IrVal {
        let mut cur = match &place.base {
            MirPlaceBase::Local(lid) => IrVal::LocalSlot(lid.0),
            MirPlaceBase::Static(sid) => {
                IrVal::Owned(format!("@{}", self.program.statics[*sid].name))
            }
            MirPlaceBase::Ptr(op) => self.emit_operand(op),
        };
        for proj in &place.projs {
            match proj {
                MirProj::Field {
                    struct_idx,
                    field_idx,
                    ..
                } => {
                    let st = &self.program.structs[*struct_idx];
                    if !st.transparent {
                        let st_name = &st.name;
                        let next = self.next_tmp();
                        writeln!(
                            self.out,
                            "  {next} = getelementptr inbounds %struct.{st_name}, ptr {cur}, i32 0, i32 {field_idx}"
                        )
                        .unwrap();
                        cur = next;
                    }
                }
                MirProj::ArrayIndex {
                    elem_ty,
                    len,
                    index,
                } => {
                    let idx = self.emit_operand(index);
                    let elt = llvm_ty(elem_ty, self.program, self.ptr_bits);
                    let next = self.next_tmp();
                    writeln!(
                        self.out,
                        "  {next} = getelementptr inbounds [{len} x {elt}], ptr {cur}, {} 0, {} {idx}",
                        self.ptr_int(),
                        self.ptr_int()
                    )
                    .unwrap();
                    cur = next;
                }
                MirProj::PtrIndex { elem_ty, index } => {
                    let p = self.next_tmp();
                    let idx = self.emit_operand(index);
                    let elt = llvm_ty(elem_ty, self.program, self.ptr_bits);
                    let next = self.next_tmp();
                    writeln!(self.out, "  {p} = load ptr, ptr {cur}").unwrap();
                    writeln!(
                        self.out,
                        "  {next} = getelementptr inbounds {elt}, ptr {p}, {} {idx}",
                        self.ptr_int()
                    )
                    .unwrap();
                    cur = next;
                }
                MirProj::TaggedTag { enum_idx } => {
                    let ename = &self.program.enums[*enum_idx].name;
                    let next = self.next_tmp();
                    writeln!(
                        self.out,
                        "  {next} = getelementptr inbounds %enum.{ename}, ptr {cur}, i32 0, i32 0"
                    )
                    .unwrap();
                    cur = next;
                }
                MirProj::TaggedPayload { enum_idx } => {
                    let ename = &self.program.enums[*enum_idx].name;
                    let next = self.next_tmp();
                    writeln!(
                        self.out,
                        "  {next} = getelementptr inbounds %enum.{ename}, ptr {cur}, i32 0, i32 1"
                    )
                    .unwrap();
                    cur = next;
                }
            }
        }
        cur
    }

    fn emit_stmt(&mut self, stmt: &MirStmt) {
        match stmt {
            MirStmt::Assign(dst, rv) => {
                let dst_ty = self.func.locals[dst.0 as usize].ty.clone();
                let val = self.emit_rvalue(rv);
                if !is_zst(&dst_ty) {
                    if self.ssa_locals[dst.0 as usize] {
                        self.ssa_vals[dst.0 as usize] = Some(val);
                    } else {
                        writeln!(
                            self.out,
                            "  store {} {val}, ptr %l{}",
                            llvm_ty(&dst_ty, self.program, self.ptr_bits),
                            dst.0
                        )
                        .unwrap();
                    }
                }
            }
            MirStmt::CheckedArith {
                dst,
                overflow,
                op,
                lhs,
                rhs,
                ty,
            } => {
                let lv = self.emit_operand(lhs);
                let rv_s = self.emit_operand(rhs);
                let lt = llvm_ty(ty, self.program, self.ptr_bits);
                let name = overflow_intrinsic_name(*op, ty.is_signed(), &lt);
                let pair = self.next_tmp();
                let res = self.next_tmp();
                let ov = self.next_tmp();
                writeln!(
                    self.out,
                    "  {pair} = call {{ {lt}, i1 }} @{name}({lt} {lv}, {lt} {rv_s})"
                )
                .unwrap();
                writeln!(self.out, "  {res} = extractvalue {{ {lt}, i1 }} {pair}, 0").unwrap();
                writeln!(self.out, "  {ov} = extractvalue {{ {lt}, i1 }} {pair}, 1").unwrap();
                if self.ssa_locals[dst.0 as usize] {
                    self.ssa_vals[dst.0 as usize] = Some(res);
                } else {
                    writeln!(self.out, "  store {lt} {res}, ptr %l{}", dst.0).unwrap();
                }
                if self.ssa_locals[overflow.0 as usize] {
                    self.ssa_vals[overflow.0 as usize] = Some(ov);
                } else {
                    writeln!(self.out, "  store i1 {ov}, ptr %l{}", overflow.0).unwrap();
                }
            }
            MirStmt::PlaceAssign { place, value } => {
                if !is_zst(&place.ty) {
                    let mut val = self.emit_operand(value);
                    if place.ty == Ty::Atomic(AtomicKind::Bool) && value.ty() == Ty::Bool {
                        let ext = self.next_tmp();
                        writeln!(self.out, "  {ext} = zext i1 {val} to i8").unwrap();
                        val = ext;
                    }
                    let tgt_endian = target_endian(self.target_triple);
                    if let Some(bswap_ty) =
                        place_bswap_llvm_ty(place, self.program, self.ptr_bits, tgt_endian)
                    {
                        let swapped = self.next_tmp();
                        writeln!(
                            self.out,
                            "  {swapped} = call {bswap_ty} @llvm.bswap.{bswap_ty}({bswap_ty} {val})"
                        )
                        .unwrap();
                        val = swapped;
                    }
                    let ptr = self.emit_place_ptr(place);
                    let vol = if place.volatile { " volatile" } else { "" };
                    let align = if place_is_packed(place, self.program) {
                        ", align 1"
                    } else {
                        ""
                    };
                    writeln!(
                        self.out,
                        "  store{vol} {} {val}, ptr {ptr}{align}",
                        llvm_ty(&place.ty, self.program, self.ptr_bits)
                    )
                    .unwrap();
                }
            }
            MirStmt::MmioWrite { addr, width, value } => {
                let a = self.emit_operand(addr);
                let v = self.emit_operand(value);
                let ptr = self.next_tmp();
                writeln!(self.out, "  {ptr} = inttoptr {} {a} to ptr", self.ptr_int()).unwrap();
                writeln!(
                    self.out,
                    "  store volatile {} {v}, ptr {ptr}, align {}",
                    width.llvm_ty(),
                    width.bytes()
                )
                .unwrap();
            }
            MirStmt::MmioBitfieldWriteRw {
                addr,
                width,
                lo,
                hi,
                is_single_bit,
                value,
            } => {
                let a = self.emit_operand(addr);
                let raw_v = self.emit_operand(value);
                let wty = width.llvm_ty();
                let align = width.bytes();
                let val_w = if *is_single_bit {
                    let z = self.next_tmp();
                    writeln!(self.out, "  {z} = zext i1 {raw_v} to {wty}").unwrap();
                    z
                } else {
                    raw_v
                };
                let field_mask = bitmask(*lo, *hi);
                let clear_mask = width_mask(*width) & !(field_mask << *lo);

                let ptr = self.next_tmp();
                let cur = self.next_tmp();
                let cleared = self.next_tmp();
                let masked = self.next_tmp();
                let shifted = self.next_tmp();
                let updated = self.next_tmp();

                writeln!(self.out, "  {ptr} = inttoptr {} {a} to ptr", self.ptr_int()).unwrap();
                writeln!(
                    self.out,
                    "  {cur} = load volatile {wty}, ptr {ptr}, align {align}"
                )
                .unwrap();
                writeln!(self.out, "  {cleared} = and {wty} {cur}, {clear_mask}").unwrap();
                writeln!(self.out, "  {masked} = and {wty} {val_w}, {field_mask}").unwrap();
                writeln!(self.out, "  {shifted} = shl {wty} {masked}, {lo}").unwrap();
                writeln!(self.out, "  {updated} = or {wty} {cleared}, {shifted}").unwrap();
                writeln!(
                    self.out,
                    "  store volatile {wty} {updated}, ptr {ptr}, align {align}"
                )
                .unwrap();
            }
            MirStmt::MmioBitfieldWriteW1c {
                addr,
                width,
                lo,
                hi,
                is_single_bit,
                value,
            } => {
                // Write-1-to-clear: NEVER read-modify-write; write shifted mask directly.
                let a = self.emit_operand(addr);
                let raw_v = self.emit_operand(value);
                let wty = width.llvm_ty();
                let align = width.bytes();
                let val_w = if *is_single_bit {
                    let z = self.next_tmp();
                    writeln!(self.out, "  {z} = zext i1 {raw_v} to {wty}").unwrap();
                    z
                } else {
                    raw_v
                };
                let field_mask = bitmask(*lo, *hi);
                let ptr = self.next_tmp();
                let masked = self.next_tmp();
                let shifted = self.next_tmp();
                writeln!(self.out, "  {ptr} = inttoptr {} {a} to ptr", self.ptr_int()).unwrap();
                writeln!(self.out, "  {masked} = and {wty} {val_w}, {field_mask}").unwrap();
                writeln!(self.out, "  {shifted} = shl {wty} {masked}, {lo}").unwrap();
                writeln!(
                    self.out,
                    "  store volatile {wty} {shifted}, ptr {ptr}, align {align}"
                )
                .unwrap();
            }
            MirStmt::Trap => {
                writeln!(self.out, "  call void @llvm.trap()").unwrap();
            }
            MirStmt::AssertFail { span } => {
                if self.test_mode
                    && let Some(&(id, len)) = self.test_assert_msgs.get(&(span.start, span.end))
                {
                    let p_int = self.ptr_int();
                    writeln!(
                        self.out,
                        "  call void @__mantle_test_fail(ptr @.test.assert.{id}, {p_int} {len})"
                    )
                    .unwrap();
                } else {
                    writeln!(self.out, "  call void @llvm.trap()").unwrap();
                }
            }
            MirStmt::CriticalEnter { saved } => {
                let p_int = self.ptr_int();
                if self.host_mode {
                    // Hosted OS user-space has no hardware IRQ masking; emit a full memory barrier.
                    writeln!(self.out, "  fence seq_cst").unwrap();
                    if self.ssa_locals[saved.0 as usize] {
                        self.ssa_vals[saved.0 as usize] = Some(IrVal::Int(0));
                    } else {
                        writeln!(self.out, "  store {p_int} 0, ptr %l{}", saved.0).unwrap();
                    }
                } else {
                    let res = self.next_tmp();
                    if self.target_triple.starts_with("riscv") {
                        let (csr, ie_bit) = if self.privilege.is_riscv_supervisor() {
                            ("sstatus", 2u32)
                        } else {
                            ("mstatus", 8u32)
                        };
                        writeln!(
                            self.out,
                            "  {res} = call {p_int} asm sideeffect \"csrrci $0, {csr}, {ie_bit}\", \"=&r,~{{memory}}\"() #3"
                        )
                        .unwrap();
                    } else if is_aarch64_triple(self.target_triple) {
                        writeln!(
                            self.out,
                            "  {res} = call {p_int} asm sideeffect \"mrs $0, daif; msr daifset, #2\", \"=&r,~{{memory}}\"() #3"
                        )
                        .unwrap();
                    } else if self.target_triple.starts_with("x86_64") {
                        writeln!(
                            self.out,
                            "  {res} = call {p_int} asm sideeffect \"pushfq; pop $0; cli\", \"=&r,~{{memory}}\"() #3"
                        )
                        .unwrap();
                    } else {
                        // ARM Cortex-M (thumbv6m / thumbv7em / thumbv8m / arm)
                        writeln!(
                            self.out,
                            "  {res} = call {p_int} asm sideeffect \"mrs $0, primask; cpsid i\", \"=&r,~{{memory}}\"() #3"
                        )
                        .unwrap();
                    }
                    if self.ssa_locals[saved.0 as usize] {
                        self.ssa_vals[saved.0 as usize] = Some(res);
                    } else {
                        writeln!(self.out, "  store {p_int} {res}, ptr %l{}", saved.0).unwrap();
                    }
                }
            }
            MirStmt::CriticalExit { saved } => {
                if self.host_mode {
                    let _ = saved;
                    writeln!(self.out, "  fence seq_cst").unwrap();
                } else {
                    let p_int = self.ptr_int();
                    let s = if let Some(val) = &self.ssa_vals[saved.0 as usize] {
                        val.clone()
                    } else {
                        let tmp = self.next_tmp();
                        writeln!(self.out, "  {tmp} = load {p_int}, ptr %l{}", saved.0).unwrap();
                        tmp
                    };
                    if self.target_triple.starts_with("riscv") {
                        let (csr, ie_bit) = if self.privilege.is_riscv_supervisor() {
                            ("sstatus", 2u32)
                        } else {
                            ("mstatus", 8u32)
                        };
                        if self.safe_csrw_saved.contains(saved) {
                            // Provably no FPU, inline asm, or extern fn inside this critical region:
                            // restoring full `mstatus`/`sstatus` via `csrw` is bit-for-bit identical and saves `andi`.
                            writeln!(
                                self.out,
                                "  call void asm sideeffect \"csrw {csr}, $0\", \"r,~{{memory}}\"({p_int} {s}) #3"
                            )
                            .unwrap();
                        } else {
                            let ie = self.next_tmp();
                            writeln!(self.out, "  {ie} = and {p_int} {s}, {ie_bit}").unwrap();
                            writeln!(
                                self.out,
                                "  call void asm sideeffect \"csrs {csr}, $0\", \"r,~{{memory}}\"({p_int} {ie}) #3"
                            )
                            .unwrap();
                        }
                    } else if is_aarch64_triple(self.target_triple) {
                        writeln!(
                            self.out,
                            "  call void asm sideeffect \"msr daif, $0\", \"r,~{{memory}}\"({p_int} {s}) #3"
                        )
                        .unwrap();
                    } else if self.target_triple.starts_with("x86_64") {
                        writeln!(
                            self.out,
                            "  call void asm sideeffect \"push $0; popfq\", \"r,~{{memory}},~{{cc}}\"({p_int} {s}) #3"
                        )
                        .unwrap();
                    } else {
                        writeln!(
                            self.out,
                            "  call void asm sideeffect \"msr primask, $0\", \"r,~{{memory}}\"({p_int} {s}) #3"
                        )
                        .unwrap();
                    }
                }
            }
            MirStmt::Barrier(op) => match op {
                BarrierIntrinsicOp::Fence => {
                    writeln!(self.out, "  fence seq_cst").unwrap();
                }
                BarrierIntrinsicOp::Dmb => {
                    if self.host_mode {
                        writeln!(self.out, "  fence seq_cst").unwrap();
                    } else {
                        let inst = if self.target_triple.starts_with("riscv") {
                            "fence rw, rw"
                        } else if self.target_triple.starts_with("x86_64") {
                            "mfence"
                        } else {
                            "dmb sy"
                        };
                        writeln!(
                            self.out,
                            "  call void asm sideeffect \"{inst}\", \"~{{memory}}\"() #3"
                        )
                        .unwrap();
                    }
                }
                BarrierIntrinsicOp::Dsb => {
                    if self.host_mode {
                        writeln!(self.out, "  fence seq_cst").unwrap();
                    } else {
                        let inst = if self.target_triple.starts_with("riscv") {
                            "fence iorw, iorw"
                        } else if self.target_triple.starts_with("x86_64") {
                            "mfence"
                        } else {
                            "dsb sy"
                        };
                        writeln!(
                            self.out,
                            "  call void asm sideeffect \"{inst}\", \"~{{memory}}\"() #3"
                        )
                        .unwrap();
                    }
                }
                BarrierIntrinsicOp::Isb => {
                    if self.host_mode {
                        writeln!(self.out, "  fence seq_cst").unwrap();
                    } else {
                        let inst = if self.target_triple.starts_with("riscv") {
                            "fence.i"
                        } else if self.target_triple.starts_with("x86_64") {
                            "lfence"
                        } else {
                            "isb"
                        };
                        writeln!(
                            self.out,
                            "  call void asm sideeffect \"{inst}\", \"~{{memory}}\"() #3"
                        )
                        .unwrap();
                    }
                }
                BarrierIntrinsicOp::CpuRelax => {
                    let inst = if self.target_triple.starts_with("x86_64") {
                        "pause"
                    } else if self.target_triple.starts_with("riscv") {
                        // Standard RISC-V PAUSE HINT encoding (legal NOP without zihintpause)
                        ".insn i 0x0f, 0, x0, x0, 0x010"
                    } else if is_aarch64_triple(self.target_triple)
                        || self.target_triple.starts_with("thumb")
                        || self.target_triple.starts_with("arm")
                    {
                        "yield"
                    } else {
                        ""
                    };
                    writeln!(
                        self.out,
                        "  call void asm sideeffect \"{inst}\", \"~{{memory}}\"() #3"
                    )
                    .unwrap();
                }
                BarrierIntrinsicOp::CpuWait => {
                    let inst = if self.target_triple.starts_with("x86_64") {
                        "hlt"
                    } else {
                        "wfi"
                    };
                    writeln!(
                        self.out,
                        "  call void asm sideeffect \"{inst}\", \"~{{memory}}\"() #3"
                    )
                    .unwrap();
                }
                BarrierIntrinsicOp::TlbInvalidate => {
                    if self.target_triple.starts_with("riscv") {
                        writeln!(
                            self.out,
                            "  call void asm sideeffect \"sfence.vma\", \"~{{memory}}\"() #3"
                        )
                        .unwrap();
                    } else if self.target_triple.starts_with("aarch64") {
                        let inst = match (self.privilege.is_aarch64_el2(), self.smp) {
                            (true, true) => "tlbi alle2is\\0Adsb ish\\0Aisb",
                            (true, false) => "tlbi alle2\\0Adsb sy\\0Aisb",
                            (false, true) => "tlbi vmalle1is\\0Adsb ish\\0Aisb",
                            (false, false) => "tlbi vmalle1\\0Adsb sy\\0Aisb",
                        };
                        writeln!(
                            self.out,
                            "  call void asm sideeffect \"{inst}\", \"~{{memory}}\"() #3"
                        )
                        .unwrap();
                    } else if self.target_triple.starts_with("x86_64") {
                        let tmp = self.next_tmp();
                        writeln!(
                            self.out,
                            "  {tmp} = call i64 asm sideeffect \"movq %cr3, $0\\0Amovq $0, %cr3\", \"=&r,~{{memory}}\"() #3"
                        )
                        .unwrap();
                    } else {
                        writeln!(
                            self.out,
                            "  call void asm sideeffect \"dsb sy\\0Aisb\", \"~{{memory}}\"() #3"
                        )
                        .unwrap();
                    }
                }
            },
            MirStmt::TlbInvalidateAddr(vaddr) => {
                let v_val = self.emit_operand(vaddr);
                let p_int = if self.ptr_bits == 32 { "i32" } else { "i64" };
                if self.target_triple.starts_with("riscv") {
                    writeln!(
                        self.out,
                        "  call void asm sideeffect \"sfence.vma $0, zero\", \"r,~{{memory}}\"({p_int} {v_val}) #3"
                    )
                    .unwrap();
                } else if self.target_triple.starts_with("aarch64") {
                    let page = self.next_tmp();
                    writeln!(self.out, "  {page} = lshr i64 {v_val}, 12").unwrap();
                    let inst = match (self.privilege.is_aarch64_el2(), self.smp) {
                        (true, true) => "tlbi vae2is, $0\\0Adsb ish\\0Aisb",
                        (true, false) => "tlbi vae2, $0\\0Adsb sy\\0Aisb",
                        (false, true) => "tlbi vaae1is, $0\\0Adsb ish\\0Aisb",
                        (false, false) => "tlbi vaae1, $0\\0Adsb sy\\0Aisb",
                    };
                    writeln!(
                        self.out,
                        "  call void asm sideeffect \"{inst}\", \"r,~{{memory}}\"(i64 {page}) #3"
                    )
                    .unwrap();
                } else if self.target_triple.starts_with("x86_64") {
                    writeln!(
                        self.out,
                        "  call void asm sideeffect \"invlpg ($0)\", \"r,~{{memory}}\"(i64 {v_val}) #3"
                    )
                    .unwrap();
                } else {
                    writeln!(
                        self.out,
                        "  call void asm sideeffect \"dsb sy\\0Aisb\", \"r,~{{memory}}\"({p_int} {v_val}) #3"
                    )
                    .unwrap();
                }
            }
            MirStmt::CacheOp { op, addr, len } => {
                let a_val = self.emit_operand(addr);
                let l_val = self.emit_operand(len);
                let p_int = if self.ptr_bits == 32 { "i32" } else { "i64" };
                if self.host_mode {
                    // Hosted OS user-space memory is cache-coherent; lower cache maintenance
                    // to a full memory barrier instead of privileged/arch-specific cache ops.
                    let _ = (op, a_val, l_val, p_int);
                    writeln!(self.out, "  fence seq_cst").unwrap();
                } else if is_aarch64_triple(self.target_triple) {
                    let (inst, need_isb) = match op {
                        CacheIntrinsicOp::DcacheClean => ("dc cvac", false),
                        CacheIntrinsicOp::DcacheInvalidate => ("dc ivac", false),
                        CacheIntrinsicOp::DcacheCleanInvalidate => ("dc civac", false),
                        CacheIntrinsicOp::IcacheInvalidate => ("ic ivau", true),
                    };
                    let tail = if need_isb { "dsb sy\\0Aisb" } else { "dsb sy" };
                    writeln!(
                        self.out,
                        "  call void asm sideeffect \"add $1, $0, $1\\0Aand $0, $0, #-64\\0A1: cmp $0, $1\\0Ab.hs 2f\\0A{inst}, $0\\0Aadd $0, $0, #64\\0Ab 1b\\0A2: {tail}\", \"=&r,=&r,0,1,~{{memory}},~{{cc}}\"({p_int} {a_val}, {p_int} {l_val}) #3"
                    )
                    .unwrap();
                } else if self.target_triple.starts_with("x86_64") {
                    match op {
                        CacheIntrinsicOp::IcacheInvalidate => {
                            writeln!(
                                self.out,
                                "  call void asm sideeffect \"\", \"~{{memory}}\"() #3"
                            )
                            .unwrap();
                        }
                        CacheIntrinsicOp::DcacheClean
                        | CacheIntrinsicOp::DcacheInvalidate
                        | CacheIntrinsicOp::DcacheCleanInvalidate => {
                            writeln!(
                                self.out,
                                "  call void asm sideeffect \"add $0, $1\\0Aand $$-64, $0\\0A1: cmp $1, $0\\0Ajae 2f\\0Aclflush ($0)\\0Aadd $$64, $0\\0Ajmp 1b\\0A2: mfence\", \"=&r,=&r,0,1,~{{memory}},~{{cc}}\"({p_int} {a_val}, {p_int} {l_val}) #3"
                            )
                            .unwrap();
                        }
                    }
                } else if self.target_triple.starts_with("riscv") {
                    let inst = match op {
                        CacheIntrinsicOp::IcacheInvalidate => "fence.i",
                        _ => "fence rw, rw",
                    };
                    writeln!(
                        self.out,
                        "  call void asm sideeffect \"{inst}\", \"r,r,~{{memory}}\"({p_int} {a_val}, {p_int} {l_val}) #3"
                    )
                    .unwrap();
                } else {
                    let inst = match op {
                        CacheIntrinsicOp::IcacheInvalidate => "dsb sy\\0Aisb",
                        _ => "dsb sy",
                    };
                    writeln!(
                        self.out,
                        "  call void asm sideeffect \"{inst}\", \"r,r,~{{memory}}\"({p_int} {a_val}, {p_int} {l_val}) #3"
                    )
                    .unwrap();
                }
            }
            MirStmt::AtomicStore {
                place,
                kind,
                value,
                order,
            } => {
                let ptr = self.emit_place_ptr(place);
                let raw = self.emit_operand(value);
                let mem_ty = atomic_llvm_ty(*kind, self.ptr_bits);
                let align = atomic_align(*kind, self.ptr_bits);
                let v = if *kind == AtomicKind::Bool {
                    let z = self.next_tmp();
                    writeln!(self.out, "  {z} = zext i1 {raw} to i8").unwrap();
                    z
                } else {
                    raw
                };
                let ord = order.llvm_str();
                writeln!(
                    self.out,
                    "  store atomic {mem_ty} {v}, ptr {ptr} {ord}, align {align}"
                )
                .unwrap();
            }
            MirStmt::Asm(asm) => {
                let esc = escape_llvm_asm(&asm.llvm_template);
                let mut constraints: Vec<String> = Vec::new();
                let mut arg_strs: Vec<String> = Vec::new();

                for out in &asm.outputs {
                    match (&out.reg, out.early_clobber) {
                        (Some(r), true) => constraints.push(format!("=&{{{r}}}")),
                        (Some(r), false) => constraints.push(format!("={{{r}}}")),
                        (None, true) => constraints.push("=&r".into()),
                        (None, false) => constraints.push("=r".into()),
                    }
                }
                for inp in &asm.inputs {
                    match inp {
                        MirAsmInput::Reg(op, reg) => {
                            if let Some(r) = reg {
                                constraints.push(format!("{{{r}}}"));
                            } else {
                                constraints.push("r".into());
                            }
                            let v = self.emit_operand(op);
                            let lt = llvm_ty(&op.ty(), self.program, self.ptr_bits);
                            arg_strs.push(format!("{lt} {v}"));
                        }
                        MirAsmInput::Imm(val, ty) => {
                            constraints.push("i".into());
                            let lt = llvm_ty(ty, self.program, self.ptr_bits);
                            let bits = ty.int_bits_for(self.ptr_bits).unwrap_or(64);
                            let masked = if bits == 64 {
                                *val as u64
                            } else {
                                (*val as u64) & ((1u64 << bits) - 1)
                            };
                            arg_strs.push(format!("{lt} {masked}"));
                        }
                    }
                }
                for (out_idx, out) in asm.outputs.iter().enumerate() {
                    if let Some(tied_op) = &out.tied_input {
                        if let Some(r) = &out.reg {
                            constraints.push(format!("{{{r}}}"));
                        } else {
                            constraints.push(out_idx.to_string());
                        }
                        let v = self.emit_operand(tied_op);
                        let lt = llvm_ty(&tied_op.ty(), self.program, self.ptr_bits);
                        arg_strs.push(format!("{lt} {v}"));
                    }
                }
                for clob in &asm.clobbers {
                    constraints.push(format!("~{{{clob}}}"));
                }

                let cstr = constraints.join(",");
                let args_joined = arg_strs.join(", ");
                let sideeffect = if asm.pure_asm { "" } else { " sideeffect" };
                let attr = if asm.noreturn { "#2" } else { "#3" };

                match asm.outputs.len() {
                    0 => {
                        writeln!(
                            self.out,
                            "  call void asm{sideeffect} \"{esc}\", \"{cstr}\"({args_joined}) {attr}"
                        )
                        .unwrap();
                    }
                    1 => {
                        let out_ty = llvm_ty(&asm.outputs[0].place.ty, self.program, self.ptr_bits);
                        let res = self.next_tmp();
                        writeln!(
                            self.out,
                            "  {res} = call {out_ty} asm{sideeffect} \"{esc}\", \"{cstr}\"({args_joined}) {attr}"
                        )
                        .unwrap();
                        let dst_ptr = self.emit_place_ptr(&asm.outputs[0].place);
                        writeln!(self.out, "  store {out_ty} {res}, ptr {dst_ptr}").unwrap();
                    }
                    _ => {
                        let out_tys: Vec<Cow<'static, str>> = asm
                            .outputs
                            .iter()
                            .map(|o| llvm_ty(&o.place.ty, self.program, self.ptr_bits))
                            .collect();
                        let ret_struct = format!("{{ {} }}", out_tys.join(", "));
                        let res = self.next_tmp();
                        writeln!(
                            self.out,
                            "  {res} = call {ret_struct} asm{sideeffect} \"{esc}\", \"{cstr}\"({args_joined}) {attr}"
                        )
                        .unwrap();
                        for (idx, out) in asm.outputs.iter().enumerate() {
                            let elem = self.next_tmp();
                            writeln!(
                                self.out,
                                "  {elem} = extractvalue {ret_struct} {res}, {idx}"
                            )
                            .unwrap();
                            let dst_ptr = self.emit_place_ptr(&out.place);
                            writeln!(self.out, "  store {} {elem}, ptr {dst_ptr}", out_tys[idx])
                                .unwrap();
                        }
                    }
                }
            }
            MirStmt::CallVoid { callee, args } => {
                let arg_str = self.emit_call_args(args);
                writeln!(self.out, "  call void @{callee}({arg_str})").unwrap();
            }
            MirStmt::CallSret {
                callee,
                dst,
                args,
                ret_ty,
            } => {
                let dst_ptr = self.emit_place_ptr(dst);
                let sret_ty = llvm_ty(ret_ty, self.program, self.ptr_bits);
                let sret_align = ty_align(ret_ty, self.program, self.ptr_bits);
                let arg_str = self.emit_call_args(args);
                if arg_str.is_empty() {
                    writeln!(
                        self.out,
                        "  call void @{callee}(ptr sret({sret_ty}) align {sret_align} {dst_ptr})"
                    )
                    .unwrap();
                } else {
                    writeln!(
                        self.out,
                        "  call void @{callee}(ptr sret({sret_ty}) align {sret_align} {dst_ptr}, {arg_str})"
                    )
                    .unwrap();
                }
            }
            MirStmt::IndirectCallVoid { callee, args } => {
                let fn_ptr = self.emit_operand(callee);
                let arg_str = self.emit_call_args(args);
                writeln!(self.out, "  call void {fn_ptr}({arg_str})").unwrap();
            }
        }
    }

    fn emit_call_args(&mut self, args: &[Operand]) -> String {
        let mut s = String::new();
        for (i, arg) in args.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            let v = self.emit_operand(arg);
            write!(s, "{} {v}", llvm_ty(&arg.ty(), self.program, self.ptr_bits)).unwrap();
        }
        s
    }

    fn emit_rvalue(&mut self, rv: &Rvalue) -> IrVal {
        match rv {
            Rvalue::Use(op) => self.emit_operand(op),
            Rvalue::Unary { op, operand, ty } => {
                let v = self.emit_operand(operand);
                let lt = llvm_ty(ty, self.program, self.ptr_bits);
                let res = self.next_tmp();
                match op {
                    UnaryOp::Not => {
                        writeln!(self.out, "  {res} = xor i1 {v}, true").unwrap();
                    }
                    UnaryOp::Neg => {
                        if ty.is_float() {
                            writeln!(self.out, "  {res} = fneg {lt} {v}").unwrap();
                        } else {
                            writeln!(self.out, "  {res} = sub {lt} 0, {v}").unwrap();
                        }
                    }
                    UnaryOp::BitNot => {
                        writeln!(self.out, "  {res} = xor {lt} {v}, -1").unwrap();
                    }
                    UnaryOp::Deref | UnaryOp::AddrOf | UnaryOp::AddrOfMut => {
                        unreachable!("pointer unary ops lowered in MIR")
                    }
                }
                res
            }
            Rvalue::SignedDivOverflow { lhs, rhs, ty } => {
                let lv = self.emit_operand(lhs);
                let rv_s = self.emit_operand(rhs);
                let lt = llvm_ty(ty, self.program, self.ptr_bits);
                let bits = ty.int_bits_for(self.ptr_bits).unwrap_or(64);
                let int_min = -(1i128 << (bits - 1));
                let is_min = self.next_tmp();
                let is_neg1 = self.next_tmp();
                let res = self.next_tmp();
                writeln!(self.out, "  {is_min} = icmp eq {lt} {lv}, {int_min}").unwrap();
                writeln!(self.out, "  {is_neg1} = icmp eq {lt} {rv_s}, -1").unwrap();
                writeln!(self.out, "  {res} = and i1 {is_min}, {is_neg1}").unwrap();
                res
            }
            Rvalue::ShiftOutOfBounds { rhs, ty } => {
                let rv_s = self.emit_operand(rhs);
                let lt = llvm_ty(ty, self.program, self.ptr_bits);
                let bits = ty.int_bits_for(self.ptr_bits).unwrap_or(64);
                let res = self.next_tmp();
                writeln!(self.out, "  {res} = icmp uge {lt} {rv_s}, {bits}").unwrap();
                res
            }
            Rvalue::BitIntrinsic { op, operand, ty } => {
                let v = self.emit_operand(operand);
                let lt = llvm_ty(ty, self.program, self.ptr_bits);
                let res = self.next_tmp();
                match op {
                    BitIntrinsicOp::Clz => {
                        writeln!(
                            self.out,
                            "  {res} = call {lt} @llvm.ctlz.{lt}({lt} {v}, i1 false)"
                        )
                        .unwrap();
                    }
                    BitIntrinsicOp::Ctz => {
                        writeln!(
                            self.out,
                            "  {res} = call {lt} @llvm.cttz.{lt}({lt} {v}, i1 false)"
                        )
                        .unwrap();
                    }
                    BitIntrinsicOp::Popcnt => {
                        writeln!(self.out, "  {res} = call {lt} @llvm.ctpop.{lt}({lt} {v})")
                            .unwrap();
                    }
                    BitIntrinsicOp::Bswap => {
                        writeln!(self.out, "  {res} = call {lt} @llvm.bswap.{lt}({lt} {v})")
                            .unwrap();
                    }
                    BitIntrinsicOp::Bitrev => {
                        writeln!(
                            self.out,
                            "  {res} = call {lt} @llvm.bitreverse.{lt}({lt} {v})"
                        )
                        .unwrap();
                    }
                }
                res
            }
            Rvalue::RotIntrinsic {
                op,
                value,
                shift,
                ty,
            } => {
                let v = self.emit_operand(value);
                let s = self.emit_operand(shift);
                let lt = llvm_ty(ty, self.program, self.ptr_bits);
                let name = match op {
                    RotIntrinsicOp::Rotl => "fshl",
                    RotIntrinsicOp::Rotr => "fshr",
                };
                let res = self.next_tmp();
                writeln!(
                    self.out,
                    "  {res} = call {lt} @llvm.{name}.{lt}({lt} {v}, {lt} {v}, {lt} {s})"
                )
                .unwrap();
                res
            }
            Rvalue::Binary { op, lhs, rhs, ty } => {
                let lv = self.emit_operand(lhs);
                let rv_s = self.emit_operand(rhs);
                let op_ty = lhs.ty();
                let lt = llvm_ty(&op_ty, self.program, self.ptr_bits);
                let signed = op_ty.is_signed();
                let res = self.next_tmp();
                if op_ty.is_float() {
                    match op {
                        BinaryOp::Add => {
                            writeln!(self.out, "  {res} = fadd {lt} {lv}, {rv_s}").unwrap()
                        }
                        BinaryOp::Sub => {
                            writeln!(self.out, "  {res} = fsub {lt} {lv}, {rv_s}").unwrap()
                        }
                        BinaryOp::Mul => {
                            writeln!(self.out, "  {res} = fmul {lt} {lv}, {rv_s}").unwrap()
                        }
                        BinaryOp::Div => {
                            writeln!(self.out, "  {res} = fdiv {lt} {lv}, {rv_s}").unwrap()
                        }
                        BinaryOp::Eq => {
                            writeln!(self.out, "  {res} = fcmp oeq {lt} {lv}, {rv_s}").unwrap()
                        }
                        BinaryOp::Ne => {
                            writeln!(self.out, "  {res} = fcmp une {lt} {lv}, {rv_s}").unwrap()
                        }
                        BinaryOp::Lt => {
                            writeln!(self.out, "  {res} = fcmp olt {lt} {lv}, {rv_s}").unwrap()
                        }
                        BinaryOp::Le => {
                            writeln!(self.out, "  {res} = fcmp ole {lt} {lv}, {rv_s}").unwrap()
                        }
                        BinaryOp::Gt => {
                            writeln!(self.out, "  {res} = fcmp ogt {lt} {lv}, {rv_s}").unwrap()
                        }
                        BinaryOp::Ge => {
                            writeln!(self.out, "  {res} = fcmp oge {lt} {lv}, {rv_s}").unwrap()
                        }
                        _ => unreachable!("unsupported float op {op:?}"),
                    }
                    return res;
                }
                match op {
                    BinaryOp::Add | BinaryOp::WrapAdd => {
                        writeln!(self.out, "  {res} = add {lt} {lv}, {rv_s}").unwrap()
                    }
                    BinaryOp::Sub | BinaryOp::WrapSub => {
                        writeln!(self.out, "  {res} = sub {lt} {lv}, {rv_s}").unwrap()
                    }
                    BinaryOp::Mul | BinaryOp::WrapMul => {
                        writeln!(self.out, "  {res} = mul {lt} {lv}, {rv_s}").unwrap()
                    }
                    BinaryOp::SatAdd => {
                        let pfx = if signed { "sadd" } else { "uadd" };
                        writeln!(
                            self.out,
                            "  {res} = call {lt} @llvm.{pfx}.sat.{lt}({lt} {lv}, {lt} {rv_s})"
                        )
                        .unwrap();
                    }
                    BinaryOp::SatSub => {
                        let pfx = if signed { "ssub" } else { "usub" };
                        writeln!(
                            self.out,
                            "  {res} = call {lt} @llvm.{pfx}.sat.{lt}({lt} {lv}, {lt} {rv_s})"
                        )
                        .unwrap();
                    }
                    BinaryOp::SatMul => {
                        let name = overflow_intrinsic_name(MirOverflowOp::Mul, signed, &lt);
                        let pair = self.next_tmp();
                        let prod = self.next_tmp();
                        let ov = self.next_tmp();
                        writeln!(
                            self.out,
                            "  {pair} = call {{ {lt}, i1 }} @{name}({lt} {lv}, {lt} {rv_s})"
                        )
                        .unwrap();
                        writeln!(self.out, "  {prod} = extractvalue {{ {lt}, i1 }} {pair}, 0")
                            .unwrap();
                        writeln!(self.out, "  {ov} = extractvalue {{ {lt}, i1 }} {pair}, 1")
                            .unwrap();
                        if signed {
                            let bits = op_ty.int_bits_for(self.ptr_bits).unwrap_or(64);
                            let int_min = -(1i128 << (bits - 1));
                            let int_max = (1i128 << (bits - 1)) - 1;
                            let xored = self.next_tmp();
                            let is_neg = self.next_tmp();
                            let sat_val = self.next_tmp();
                            writeln!(self.out, "  {xored} = xor {lt} {lv}, {rv_s}").unwrap();
                            writeln!(self.out, "  {is_neg} = icmp slt {lt} {xored}, 0").unwrap();
                            writeln!(
                                self.out,
                                "  {sat_val} = select i1 {is_neg}, {lt} {int_min}, {lt} {int_max}"
                            )
                            .unwrap();
                            writeln!(
                                self.out,
                                "  {res} = select i1 {ov}, {lt} {sat_val}, {lt} {prod}"
                            )
                            .unwrap();
                        } else {
                            writeln!(self.out, "  {res} = select i1 {ov}, {lt} -1, {lt} {prod}")
                                .unwrap();
                        }
                    }
                    BinaryOp::Div => {
                        let inst = if signed { "sdiv" } else { "udiv" };
                        writeln!(self.out, "  {res} = {inst} {lt} {lv}, {rv_s}").unwrap();
                    }
                    BinaryOp::Rem => {
                        let inst = if signed { "srem" } else { "urem" };
                        writeln!(self.out, "  {res} = {inst} {lt} {lv}, {rv_s}").unwrap();
                    }
                    BinaryOp::BitAnd => {
                        writeln!(self.out, "  {res} = and {lt} {lv}, {rv_s}").unwrap();
                    }
                    BinaryOp::BitOr => {
                        writeln!(self.out, "  {res} = or {lt} {lv}, {rv_s}").unwrap();
                    }
                    BinaryOp::BitXor => {
                        writeln!(self.out, "  {res} = xor {lt} {lv}, {rv_s}").unwrap();
                    }
                    BinaryOp::Shl => writeln!(self.out, "  {res} = shl {lt} {lv}, {rv_s}").unwrap(),
                    BinaryOp::Shr => {
                        let inst = if signed { "ashr" } else { "lshr" };
                        writeln!(self.out, "  {res} = {inst} {lt} {lv}, {rv_s}").unwrap();
                    }
                    BinaryOp::Eq => {
                        writeln!(self.out, "  {res} = icmp eq {lt} {lv}, {rv_s}").unwrap();
                    }
                    BinaryOp::Ne => {
                        writeln!(self.out, "  {res} = icmp ne {lt} {lv}, {rv_s}").unwrap();
                    }
                    BinaryOp::Lt => {
                        let pred = if signed { "slt" } else { "ult" };
                        writeln!(self.out, "  {res} = icmp {pred} {lt} {lv}, {rv_s}").unwrap();
                    }
                    BinaryOp::Le => {
                        let pred = if signed { "sle" } else { "ule" };
                        writeln!(self.out, "  {res} = icmp {pred} {lt} {lv}, {rv_s}").unwrap();
                    }
                    BinaryOp::Gt => {
                        let pred = if signed { "sgt" } else { "ugt" };
                        writeln!(self.out, "  {res} = icmp {pred} {lt} {lv}, {rv_s}").unwrap();
                    }
                    BinaryOp::Ge => {
                        let pred = if signed { "sge" } else { "uge" };
                        writeln!(self.out, "  {res} = icmp {pred} {lt} {lv}, {rv_s}").unwrap();
                    }
                    BinaryOp::And | BinaryOp::Or => {
                        let _ = ty;
                        unreachable!("&& / || lowered in MIR CFG")
                    }
                }
                res
            }
            Rvalue::Cast { operand, from, to } => {
                let v = self.emit_operand(operand);
                let eff_from = match from {
                    Ty::Enum(idx) => &self.program.enums[*idx].backing_ty,
                    other => other,
                };
                let eff_to = match to {
                    Ty::Enum(idx) => &self.program.enums[*idx].backing_ty,
                    other => other,
                };
                let src_lt = llvm_ty(eff_from, self.program, self.ptr_bits);
                let dst_lt = llvm_ty(eff_to, self.program, self.ptr_bits);
                if src_lt == dst_lt {
                    return v;
                }
                let res = self.next_tmp();
                if matches!(eff_from, Ty::Ptr { .. } | Ty::FnPtr { .. })
                    && matches!(eff_to, Ty::Ptr { .. } | Ty::FnPtr { .. })
                {
                    return v;
                }
                if matches!(eff_from, Ty::Ptr { .. } | Ty::FnPtr { .. }) {
                    writeln!(self.out, "  {res} = ptrtoint ptr {v} to {dst_lt}").unwrap();
                    return res;
                }
                if matches!(eff_to, Ty::Ptr { .. } | Ty::FnPtr { .. }) {
                    writeln!(self.out, "  {res} = inttoptr {src_lt} {v} to ptr").unwrap();
                    return res;
                }
                if eff_from.is_float() && eff_to.is_float() {
                    let op = if *eff_to == Ty::F64 {
                        "fpext"
                    } else {
                        "fptrunc"
                    };
                    writeln!(self.out, "  {res} = {op} {src_lt} {v} to {dst_lt}").unwrap();
                    return res;
                }
                if eff_from.is_float() && eff_to.is_int() {
                    let op = if eff_to.is_signed() {
                        "fptosi"
                    } else {
                        "fptoui"
                    };
                    writeln!(self.out, "  {res} = {op} {src_lt} {v} to {dst_lt}").unwrap();
                    return res;
                }
                if eff_from.is_int() && eff_to.is_float() {
                    let op = if eff_from.is_signed() {
                        "sitofp"
                    } else {
                        "uitofp"
                    };
                    writeln!(self.out, "  {res} = {op} {src_lt} {v} to {dst_lt}").unwrap();
                    return res;
                }
                if *eff_to == Ty::Bool {
                    writeln!(self.out, "  {res} = icmp ne {src_lt} {v}, 0").unwrap();
                    return res;
                }
                if *eff_from == Ty::Bool {
                    writeln!(self.out, "  {res} = zext i1 {v} to {dst_lt}").unwrap();
                    return res;
                }
                let from_bits = eff_from.int_bits_for(self.ptr_bits).unwrap_or(64);
                let to_bits = eff_to.int_bits_for(self.ptr_bits).unwrap_or(64);
                let op = if to_bits < from_bits {
                    "trunc"
                } else if eff_from.is_signed() {
                    "sext"
                } else {
                    "zext"
                };
                writeln!(self.out, "  {res} = {op} {src_lt} {v} to {dst_lt}").unwrap();
                res
            }
            Rvalue::MmioRead { addr, width } => {
                let a = self.emit_operand(addr);
                let ptr = self.next_tmp();
                let val = self.next_tmp();
                writeln!(self.out, "  {ptr} = inttoptr {} {a} to ptr", self.ptr_int()).unwrap();
                writeln!(
                    self.out,
                    "  {val} = load volatile {}, ptr {ptr}, align {}",
                    width.llvm_ty(),
                    width.bytes()
                )
                .unwrap();
                val
            }
            Rvalue::MmioBitfieldRead {
                addr,
                width,
                lo,
                hi,
                is_single_bit,
            } => {
                let a = self.emit_operand(addr);
                let wty = width.llvm_ty();
                let ptr = self.next_tmp();
                let raw = self.next_tmp();
                writeln!(self.out, "  {ptr} = inttoptr {} {a} to ptr", self.ptr_int()).unwrap();
                writeln!(
                    self.out,
                    "  {raw} = load volatile {wty}, ptr {ptr}, align {}",
                    width.bytes()
                )
                .unwrap();
                let shifted = if *lo > 0 {
                    let s = self.next_tmp();
                    writeln!(self.out, "  {s} = lshr {wty} {raw}, {lo}").unwrap();
                    s
                } else {
                    raw
                };
                let mask = bitmask(*lo, *hi);
                let masked = self.next_tmp();
                writeln!(self.out, "  {masked} = and {wty} {shifted}, {mask}").unwrap();
                if *is_single_bit {
                    let b = self.next_tmp();
                    writeln!(self.out, "  {b} = icmp ne {wty} {masked}, 0").unwrap();
                    b
                } else {
                    masked
                }
            }
            Rvalue::SliceLen(op) => {
                let s = self.emit_operand(op);
                let res = self.next_tmp();
                writeln!(self.out, "  {res} = extractvalue %Slice {s}, 1").unwrap();
                res
            }
            Rvalue::SlicePtr(op) => {
                let s = self.emit_operand(op);
                let res = self.next_tmp();
                writeln!(self.out, "  {res} = extractvalue %Slice {s}, 0").unwrap();
                res
            }
            Rvalue::MakeSlice { ptr, len } => {
                let p = self.emit_operand(ptr);
                let l = self.emit_operand(len);
                let t0 = self.next_tmp();
                let t1 = self.next_tmp();
                writeln!(self.out, "  {t0} = insertvalue %Slice undef, ptr {p}, 0").unwrap();
                writeln!(
                    self.out,
                    "  {t1} = insertvalue %Slice {t0}, {} {l}, 1",
                    self.ptr_int()
                )
                .unwrap();
                t1
            }
            Rvalue::PtrAdd {
                ptr,
                index,
                elem_ty,
            } => {
                let p = self.emit_operand(ptr);
                let idx = self.emit_operand(index);
                let elt = llvm_ty(elem_ty, self.program, self.ptr_bits);
                let res = self.next_tmp();
                writeln!(
                    self.out,
                    "  {res} = getelementptr inbounds {elt}, ptr {p}, {} {idx}",
                    self.ptr_int()
                )
                .unwrap();
                res
            }
            Rvalue::SliceIndex {
                slice,
                index,
                elem_ty,
                volatile,
            } => {
                let s = self.emit_operand(slice);
                let idx = self.emit_operand(index);
                let base_ptr = self.next_tmp();
                let elem_ptr = self.next_tmp();
                let val = self.next_tmp();
                let elt = llvm_ty(elem_ty, self.program, self.ptr_bits);
                let vol = if *volatile { " volatile" } else { "" };
                writeln!(self.out, "  {base_ptr} = extractvalue %Slice {s}, 0").unwrap();
                writeln!(
                    self.out,
                    "  {elem_ptr} = getelementptr inbounds {elt}, ptr {base_ptr}, {} {idx}",
                    self.ptr_int()
                )
                .unwrap();
                writeln!(self.out, "  {val} = load{vol} {elt}, ptr {elem_ptr}").unwrap();
                val
            }
            Rvalue::PlaceRead(place) => {
                let ptr = self.emit_place_ptr(place);
                let lt = llvm_ty(&place.ty, self.program, self.ptr_bits);
                let val = self.next_tmp();
                let vol = if place.volatile { " volatile" } else { "" };
                let align = if place_is_packed(place, self.program) {
                    ", align 1"
                } else {
                    ""
                };
                let range_md = if !place.volatile
                    && place.projs.is_empty()
                    && let MirPlaceBase::Static(sid) = place.base
                    && let Some(&md_id) = self.static_range_md.get(&sid)
                {
                    format!(", !range !{md_id}")
                } else {
                    String::new()
                };
                writeln!(
                    self.out,
                    "  {val} = load{vol} {lt}, ptr {ptr}{align}{range_md}"
                )
                .unwrap();
                let tgt_endian = target_endian(self.target_triple);
                if let Some(bswap_ty) =
                    place_bswap_llvm_ty(place, self.program, self.ptr_bits, tgt_endian)
                {
                    let swapped = self.next_tmp();
                    writeln!(
                        self.out,
                        "  {swapped} = call {bswap_ty} @llvm.bswap.{bswap_ty}({bswap_ty} {val})"
                    )
                    .unwrap();
                    swapped
                } else {
                    val
                }
            }
            Rvalue::AddrOf(place) => self.emit_place_ptr(place),
            Rvalue::AtomicLoad { place, kind, order } => {
                let ptr = self.emit_place_ptr(place);
                let mem_ty = atomic_llvm_ty(*kind, self.ptr_bits);
                let align = atomic_align(*kind, self.ptr_bits);
                let raw = self.next_tmp();
                let range_md = if !place.volatile
                    && place.projs.is_empty()
                    && let MirPlaceBase::Static(sid) = place.base
                    && let Some(&md_id) = self.static_range_md.get(&sid)
                {
                    format!(", !range !{md_id}")
                } else {
                    String::new()
                };
                let ord = order.llvm_str();
                writeln!(
                    self.out,
                    "  {raw} = load atomic {mem_ty}, ptr {ptr} {ord}, align {align}{range_md}"
                )
                .unwrap();
                if *kind == AtomicKind::Bool {
                    let b = self.next_tmp();
                    writeln!(self.out, "  {b} = icmp ne i8 {raw}, 0").unwrap();
                    b
                } else {
                    raw
                }
            }
            Rvalue::AtomicRmw {
                place,
                kind,
                op,
                value,
                order,
            } => {
                let ptr = self.emit_place_ptr(place);
                let raw = self.emit_operand(value);
                let mem_ty = atomic_llvm_ty(*kind, self.ptr_bits);
                let align = atomic_align(*kind, self.ptr_bits);
                let v = if *kind == AtomicKind::Bool {
                    let z = self.next_tmp();
                    writeln!(self.out, "  {z} = zext i1 {raw} to i8").unwrap();
                    z
                } else {
                    raw
                };
                let rmw_op = match op {
                    AtomicMethod::Swap => "xchg",
                    AtomicMethod::Add => "add",
                    AtomicMethod::Sub => "sub",
                    AtomicMethod::Or => "or",
                    AtomicMethod::And => "and",
                    _ => unreachable!(),
                };
                let prev = self.next_tmp();
                let ord = order.llvm_str();
                writeln!(
                    self.out,
                    "  {prev} = atomicrmw {rmw_op} ptr {ptr}, {mem_ty} {v} {ord}, align {align}"
                )
                .unwrap();
                if *kind == AtomicKind::Bool {
                    let b = self.next_tmp();
                    writeln!(self.out, "  {b} = icmp ne i8 {prev}, 0").unwrap();
                    b
                } else {
                    prev
                }
            }
            Rvalue::AtomicCas {
                place,
                kind,
                expected,
                new,
                order,
                fail_order,
            } => {
                let ptr = self.emit_place_ptr(place);
                let raw_exp = self.emit_operand(expected);
                let raw_new = self.emit_operand(new);
                let mem_ty = atomic_llvm_ty(*kind, self.ptr_bits);
                let align = atomic_align(*kind, self.ptr_bits);
                let (e_v, n_v) = if *kind == AtomicKind::Bool {
                    let ze = self.next_tmp();
                    let zn = self.next_tmp();
                    writeln!(self.out, "  {ze} = zext i1 {raw_exp} to i8").unwrap();
                    writeln!(self.out, "  {zn} = zext i1 {raw_new} to i8").unwrap();
                    (ze, zn)
                } else {
                    (raw_exp, raw_new)
                };
                let pair = self.next_tmp();
                let ok = self.next_tmp();
                let succ_ord = order.llvm_str();
                let fail_ord = fail_order.llvm_str();
                writeln!(
                    self.out,
                    "  {pair} = cmpxchg ptr {ptr}, {mem_ty} {e_v}, {mem_ty} {n_v} {succ_ord} {fail_ord}, align {align}"
                )
                .unwrap();
                writeln!(
                    self.out,
                    "  {ok} = extractvalue {{ {mem_ty}, i1 }} {pair}, 1"
                )
                .unwrap();
                ok
            }
            Rvalue::Call {
                callee,
                args,
                ret_ty,
            } => {
                let arg_str = self.emit_call_args(args);
                let res = self.next_tmp();
                writeln!(
                    self.out,
                    "  {res} = call {} @{callee}({arg_str})",
                    llvm_ty(ret_ty, self.program, self.ptr_bits)
                )
                .unwrap();
                res
            }
            Rvalue::IndirectCall {
                callee,
                args,
                ret_ty,
            } => {
                let fn_ptr = self.emit_operand(callee);
                let arg_str = self.emit_call_args(args);
                let res = self.next_tmp();
                writeln!(
                    self.out,
                    "  {res} = call {} {fn_ptr}({arg_str})",
                    llvm_ty(ret_ty, self.program, self.ptr_bits)
                )
                .unwrap();
                res
            }
        }
    }

    fn emit_term(&mut self, term: &Terminator) {
        match term {
            Terminator::Goto(bb) => {
                writeln!(self.out, "  br label %bb{}", bb.0).unwrap();
            }
            Terminator::Branch {
                cond,
                then_bb,
                else_bb,
            } => {
                let c = self.emit_operand(cond);
                writeln!(
                    self.out,
                    "  br i1 {c}, label %bb{}, label %bb{}",
                    then_bb.0, else_bb.0
                )
                .unwrap();
            }
            Terminator::Switch {
                value,
                targets,
                otherwise,
            } => {
                let v = self.emit_operand(value);
                let val_ty = value.ty();
                let eff_ty = match &val_ty {
                    Ty::Enum(idx) => &self.program.enums[*idx].backing_ty,
                    other => other,
                };
                let lt = llvm_ty(eff_ty, self.program, self.ptr_bits);
                let bits = match eff_ty {
                    Ty::MmioHandle(_) => self.ptr_bits as u32,
                    _ => eff_ty.int_bits_for(self.ptr_bits).unwrap_or(64),
                };
                writeln!(self.out, "  switch {lt} {v}, label %bb{} [", otherwise.0).unwrap();
                for (cval, bb) in targets {
                    let masked = if *eff_ty == Ty::Bool {
                        *cval & 1
                    } else if bits == 64 {
                        *cval as u64 as u128
                    } else {
                        *cval & ((1u128 << bits) - 1)
                    };
                    writeln!(self.out, "    {lt} {masked}, label %bb{}", bb.0).unwrap();
                }
                writeln!(self.out, "  ]").unwrap();
            }
            Terminator::Return(opt) => match opt {
                Some(op) if !is_zst(&op.ty()) => {
                    let v = self.emit_operand(op);
                    writeln!(
                        self.out,
                        "  ret {} {v}",
                        llvm_ty(&op.ty(), self.program, self.ptr_bits)
                    )
                    .unwrap();
                }
                _ => {
                    writeln!(self.out, "  ret void").unwrap();
                }
            },
            Terminator::Unreachable => {
                writeln!(self.out, "  unreachable").unwrap();
            }
        }
    }
}

fn target_endian(target_triple: &str) -> Endianness {
    let arch = target_triple.split('-').next().unwrap_or("");
    if arch.ends_with("eb")
        || arch.ends_with("be")
        || arch.starts_with("powerpc")
        || arch.starts_with("sparc")
    {
        Endianness::Big
    } else {
        Endianness::Little
    }
}

fn place_is_packed(place: &MirPlace, program: &MirProgram) -> bool {
    place.projs.iter().any(|p| {
        matches!(
            p,
            MirProj::Field { struct_idx, .. } if program.structs[*struct_idx].packed
        )
    })
}

fn place_bswap_llvm_ty(
    place: &MirPlace,
    program: &MirProgram,
    ptr_bits: u8,
    tgt_endian: Endianness,
) -> Option<&'static str> {
    let endian = place.projs.iter().rev().find_map(|p| match p {
        MirProj::Field { struct_idx, .. } => Some(program.structs[*struct_idx].endian),
        _ => None,
    })??;
    if endian == tgt_endian {
        return None;
    }
    let eff_ty = match &place.ty {
        Ty::Enum(idx) if !program.enums[*idx].is_tagged => &program.enums[*idx].backing_ty,
        other => other,
    };
    match eff_ty.int_bits_for(ptr_bits) {
        Some(16) => Some("i16"),
        Some(32) => Some("i32"),
        Some(64) => Some("i64"),
        _ => None,
    }
}

fn emit_mir_const(
    c: &MirConst,
    ty: &Ty,
    program: &MirProgram,
    ptr_bits: u8,
    tgt_endian: Endianness,
    swap_endian: bool,
) -> String {
    let ptr_int = if ptr_bits == 32 { "i32" } else { "i64" };
    match c {
        MirConst::Zero => "zeroinitializer".into(),
        MirConst::FnPtr(name) => format!("@{name}"),
        MirConst::Int(v, cty) => {
            if matches!(cty, Ty::Ptr { .. }) || matches!(ty, Ty::Ptr { .. }) {
                if *v == 0 {
                    "null".into()
                } else {
                    format!("inttoptr ({ptr_int} {} to ptr)", *v as u64)
                }
            } else {
                let eff_ty = match cty {
                    Ty::Enum(idx) => &program.enums[*idx].backing_ty,
                    other => other,
                };
                let bits = eff_ty.int_bits_for(ptr_bits).unwrap_or(64);
                let masked = if bits == 64 {
                    *v as u64
                } else {
                    (*v as u64) & ((1u64 << bits) - 1)
                };
                let final_val = if swap_endian {
                    match bits {
                        16 => (masked as u16).swap_bytes() as u64,
                        32 => (masked as u32).swap_bytes() as u64,
                        64 => masked.swap_bytes(),
                        _ => masked,
                    }
                } else {
                    masked
                };
                format!("{final_val}")
            }
        }
        MirConst::Float(v, cty) => format_llvm_float(*v, cty),
        MirConst::Bool(b) => {
            if matches!(ty, Ty::Atomic(AtomicKind::Bool)) {
                if *b { "1" } else { "0" }.into()
            } else {
                if *b { "true" } else { "false" }.into()
            }
        }
        MirConst::Str { id, len } => {
            format!("{{ ptr @.str.{id}, {ptr_int} {len} }}")
        }
        MirConst::Struct { struct_idx, fields } => {
            let st = &program.structs[*struct_idx];
            if st.transparent {
                return emit_mir_const(
                    &fields[0],
                    &st.fields[0],
                    program,
                    ptr_bits,
                    tgt_endian,
                    false,
                );
            }
            let struct_swap = st.endian.is_some_and(|e| e != tgt_endian);
            let mut items: Vec<String> = fields
                .iter()
                .zip(st.fields.iter())
                .map(|(fc, ft)| {
                    format!(
                        "{} {}",
                        llvm_ty(ft, program, ptr_bits),
                        emit_mir_const(fc, ft, program, ptr_bits, tgt_endian, struct_swap)
                    )
                })
                .collect();
            if !st.packed && st.tail_pad > 0 {
                items.push(format!("[{} x i8] zeroinitializer", st.tail_pad));
            }
            if st.packed {
                format!("<{{ {} }}>", items.join(", "))
            } else {
                format!("{{ {} }}", items.join(", "))
            }
        }
        MirConst::Array { elem_ty, elems } => {
            let elt = llvm_ty(elem_ty, program, ptr_bits);
            let items: Vec<String> = elems
                .iter()
                .map(|e| {
                    format!(
                        "{elt} {}",
                        emit_mir_const(e, elem_ty, program, ptr_bits, tgt_endian, swap_endian)
                    )
                })
                .collect();
            format!("[{}]", items.join(", "))
        }
        MirConst::ArrayRepeat {
            elem_ty,
            value,
            len,
        } => {
            let elt = llvm_ty(elem_ty, program, ptr_bits);
            let one = format!(
                "{elt} {}",
                emit_mir_const(value, elem_ty, program, ptr_bits, tgt_endian, swap_endian)
            );
            let items: Vec<&str> = std::iter::repeat_n(one.as_str(), *len as usize).collect();
            format!("[{}]", items.join(", "))
        }
    }
}

fn overflow_intrinsic_name(op: MirOverflowOp, signed: bool, lt: &str) -> String {
    let s = if signed { "s" } else { "u" };
    let o = match op {
        MirOverflowOp::Add => "add",
        MirOverflowOp::Sub => "sub",
        MirOverflowOp::Mul => "mul",
    };
    format!("llvm.{s}{o}.with.overflow.{lt}")
}

fn atomic_llvm_ty(kind: AtomicKind, ptr_bits: u8) -> &'static str {
    match kind {
        AtomicKind::Bool | AtomicKind::U8 => "i8",
        AtomicKind::U16 => "i16",
        AtomicKind::U32 => "i32",
        AtomicKind::U64 => "i64",
        AtomicKind::Usize => {
            if ptr_bits == 32 {
                "i32"
            } else {
                "i64"
            }
        }
    }
}

fn atomic_align(kind: AtomicKind, ptr_bits: u8) -> u32 {
    match kind {
        AtomicKind::Bool | AtomicKind::U8 => 1,
        AtomicKind::U16 => 2,
        AtomicKind::U32 => 4,
        AtomicKind::U64 => 8,
        AtomicKind::Usize => {
            if ptr_bits == 32 {
                4
            } else {
                8
            }
        }
    }
}

fn ty_contains_atomic(ty: &Ty, program: &MirProgram) -> bool {
    match ty {
        Ty::Atomic(_) => true,
        Ty::Array { elem, .. } | Ty::MaybeUninit(elem) => ty_contains_atomic(elem, program),
        Ty::Struct(idx) => program.structs[*idx]
            .fields
            .iter()
            .any(|f| ty_contains_atomic(f, program)),
        _ => false,
    }
}

fn ty_align(ty: &Ty, program: &MirProgram, ptr_bits: u8) -> u64 {
    let ptr_bytes = (ptr_bits / 8) as u64;
    match ty {
        Ty::Unit | Ty::Never | Ty::Error | Ty::Bool | Ty::U8 | Ty::I8 => 1,
        Ty::U16 | Ty::I16 => 2,
        Ty::U32 | Ty::I32 | Ty::F32 => 4,
        Ty::U64 | Ty::I64 | Ty::F64 => 8,
        Ty::Usize
        | Ty::Isize
        | Ty::Ptr { .. }
        | Ty::FnPtr { .. }
        | Ty::MmioHandle(_)
        | Ty::Slice { .. } => ptr_bytes,
        Ty::Atomic(ak) => atomic_align(*ak, ptr_bits) as u64,
        Ty::Enum(idx) => {
            let en = &program.enums[*idx];
            if en.is_tagged {
                ty_align(&en.backing_ty, program, ptr_bits).max(en.payload_align)
            } else {
                ty_align(&en.backing_ty, program, ptr_bits)
            }
        }
        Ty::Array { elem, .. } | Ty::MaybeUninit(elem) => ty_align(elem, program, ptr_bits),
        Ty::Struct(idx) => {
            let st = &program.structs[*idx];
            if st.packed {
                return 1;
            }
            let mut a = st.align.unwrap_or(1).max(1);
            for ft in &st.fields {
                a = a.max(ty_align(ft, program, ptr_bits));
            }
            a
        }
        _ => 1,
    }
}

fn is_zst(ty: &Ty) -> bool {
    match ty {
        Ty::Unit | Ty::Never => true,
        Ty::MaybeUninit(inner) => is_zst(inner),
        _ => false,
    }
}

fn llvm_ty(ty: &Ty, program: &MirProgram, ptr_bits: u8) -> Cow<'static, str> {
    match ty {
        Ty::U8 | Ty::I8 => Cow::Borrowed("i8"),
        Ty::U16 | Ty::I16 => Cow::Borrowed("i16"),
        Ty::U32 | Ty::I32 => Cow::Borrowed("i32"),
        Ty::U64 | Ty::I64 | Ty::IntLit => Cow::Borrowed("i64"),
        Ty::F32 => Cow::Borrowed("float"),
        Ty::F64 | Ty::FloatLit => Cow::Borrowed("double"),
        Ty::Usize | Ty::Isize => {
            if ptr_bits == 32 {
                Cow::Borrowed("i32")
            } else {
                Cow::Borrowed("i64")
            }
        }
        Ty::Bool => Cow::Borrowed("i1"),
        Ty::Atomic(ak) => Cow::Borrowed(atomic_llvm_ty(*ak, ptr_bits)),
        Ty::Unit | Ty::Never => Cow::Borrowed("void"),
        Ty::Slice { .. } => Cow::Borrowed("%Slice"),
        Ty::Array { elem, len } => {
            Cow::Owned(format!("[{len} x {}]", llvm_ty(elem, program, ptr_bits)))
        }
        Ty::MaybeUninit(inner) => llvm_ty(inner, program, ptr_bits),
        Ty::Ptr { .. } | Ty::FnPtr { .. } => Cow::Borrowed("ptr"),
        Ty::Struct(idx) => {
            let st = &program.structs[*idx];
            if st.transparent {
                llvm_ty(&st.fields[0], program, ptr_bits)
            } else {
                Cow::Owned(format!("%struct.{}", st.name))
            }
        }
        Ty::Enum(idx) => {
            let en = &program.enums[*idx];
            if en.is_tagged {
                Cow::Owned(format!("%enum.{}", en.name))
            } else {
                llvm_ty(&en.backing_ty, program, ptr_bits)
            }
        }
        Ty::MmioHandle(_) => {
            if ptr_bits == 32 {
                Cow::Borrowed("i32")
            } else {
                Cow::Borrowed("i64")
            }
        }
        Ty::MmioBlock(_)
        | Ty::MmioRegRef { .. }
        | Ty::MmioArrayRef { .. }
        | Ty::MmioElemRef { .. }
        | Ty::Module(_)
        | Ty::Error => Cow::Borrowed("void"),
    }
}

fn bitmask(lo: u8, hi: u8) -> u64 {
    let width = (hi - lo) as u32 + 1;
    if width >= 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    }
}

fn width_mask(w: RegWidth) -> u64 {
    match w {
        RegWidth::U8 => u8::MAX as u64,
        RegWidth::U16 => u16::MAX as u64,
        RegWidth::U32 => u32::MAX as u64,
        RegWidth::U64 => u64::MAX,
    }
}

fn escape_llvm_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        if (0x20..=0x7e).contains(&b) && b != b'"' && b != b'\\' {
            out.push(b as char);
        } else {
            write!(out, "\\{:02X}", b).unwrap();
        }
    }
    out
}

fn emit_test_harness(
    out: &mut String,
    program: &MirProgram,
    target_triple: &str,
    ptr_bits: u8,
    privilege: PrivilegeMode,
    filter: Option<&str>,
) {
    let p_int = if ptr_bits == 32 { "i32" } else { "i64" };
    let tests: Vec<(&str, bool)> = program
        .functions
        .iter()
        .filter(|f| f.meta.is_test && filter.is_none_or(|flt| f.name.contains(flt)))
        .map(|f| (f.name.as_str(), f.meta.test_should_trap))
        .collect();

    // Emit test runner string constants
    let mut str_defs: Vec<(String, Vec<u8>)> = Vec::new();
    for (i, (name, _)) in tests.iter().enumerate() {
        str_defs.push((
            format!("@.test.run.{i}"),
            format!("[mantle-test] RUN {name}\n").into_bytes(),
        ));
        str_defs.push((
            format!("@.test.pass.{i}"),
            format!("[mantle-test] PASS {name}\n").into_bytes(),
        ));
        str_defs.push((
            format!("@.test.fail.{i}"),
            format!("[mantle-test] FAIL {name}\n").into_bytes(),
        ));
    }
    let trap_msg = b"[mantle-test] TRAP\n";
    let no_trap_msg = b"[mantle-test] NO_TRAP\n";
    let done_msg = b"[mantle-test] DONE\n";
    str_defs.push(("@.test.trap_msg".to_owned(), trap_msg.to_vec()));
    str_defs.push(("@.test.no_trap_msg".to_owned(), no_trap_msg.to_vec()));
    str_defs.push(("@.test.done_msg".to_owned(), done_msg.to_vec()));

    for (sym, bytes) in &str_defs {
        let esc = escape_llvm_bytes(bytes);
        writeln!(
            out,
            "{sym} = private unnamed_addr constant [{} x i8] c\"{esc}\", align 1",
            bytes.len()
        )
        .unwrap();
    }

    writeln!(
        out,
        "@__mantle_test_jmpbuf = dso_local global [2 x {p_int}] zeroinitializer, align 8"
    )
    .unwrap();

    // Board UART puts helper (QEMU virt 16550A @ 0x1000_0000 on RISC-V, PL011 @ 0x0900_0000 on AArch64, CMSDK @ 0x4000_4000 on Cortex-M4)
    writeln!(
        out,
        "define dso_local void @__mantle_test_puts(ptr %s, {p_int} %len) #0 {{"
    )
    .unwrap();
    writeln!(out, "entry:").unwrap();
    writeln!(out, "  br label %loop").unwrap();
    writeln!(out, "loop:").unwrap();
    writeln!(out, "  %i = phi {p_int} [ 0, %entry ], [ %next, %emit ]").unwrap();
    writeln!(out, "  %done = icmp uge {p_int} %i, %len").unwrap();
    writeln!(out, "  br i1 %done, label %exit, label %wait_tx").unwrap();
    writeln!(out, "wait_tx:").unwrap();
    if target_triple.starts_with("riscv") {
        writeln!(out, "  %lsr_p = inttoptr i64 268435461 to ptr").unwrap(); // 0x1000_0005
        writeln!(out, "  %lsr = load volatile i8, ptr %lsr_p, align 1").unwrap();
        writeln!(out, "  %bit = and i8 %lsr, 32").unwrap();
        writeln!(out, "  %rdy = icmp ne i8 %bit, 0").unwrap();
        writeln!(out, "  br i1 %rdy, label %emit, label %wait_tx").unwrap();
        writeln!(out, "emit:").unwrap();
        writeln!(out, "  %bp = getelementptr inbounds i8, ptr %s, i64 %i").unwrap();
        writeln!(out, "  %ch = load i8, ptr %bp, align 1").unwrap();
        writeln!(out, "  %thr_p = inttoptr i64 268435456 to ptr").unwrap(); // 0x1000_0000
        writeln!(out, "  store volatile i8 %ch, ptr %thr_p, align 1").unwrap();
    } else if target_triple.starts_with("aarch64") {
        writeln!(out, "  %fr_p = inttoptr i64 150994968 to ptr").unwrap(); // 0x0900_0018
        writeln!(out, "  %fr = load volatile i32, ptr %fr_p, align 4").unwrap();
        writeln!(out, "  %bit = and i32 %fr, 32").unwrap();
        writeln!(out, "  %rdy = icmp eq i32 %bit, 0").unwrap();
        writeln!(out, "  br i1 %rdy, label %emit, label %wait_tx").unwrap();
        writeln!(out, "emit:").unwrap();
        writeln!(out, "  %bp = getelementptr inbounds i8, ptr %s, i64 %i").unwrap();
        writeln!(out, "  %ch = load i8, ptr %bp, align 1").unwrap();
        writeln!(out, "  %ch32 = zext i8 %ch to i32").unwrap();
        writeln!(out, "  %dr_p = inttoptr i64 150994944 to ptr").unwrap(); // 0x0900_0000
        writeln!(out, "  store volatile i32 %ch32, ptr %dr_p, align 4").unwrap();
    } else if target_triple.starts_with("x86_64") {
        // COM1 16550 serial port (0x3F8 data, 0x3FD LSR bit 5 THRE)
        writeln!(
            out,
            "  %lsr = call i8 asm sideeffect \"movw $$0x3fd, %dx\\0Ainb %dx, %al\", \"={{al}},~{{rdx}}\"() #3"
        )
        .unwrap();
        writeln!(out, "  %bit = and i8 %lsr, 32").unwrap();
        writeln!(out, "  %rdy = icmp ne i8 %bit, 0").unwrap();
        writeln!(out, "  br i1 %rdy, label %emit, label %wait_tx").unwrap();
        writeln!(out, "emit:").unwrap();
        writeln!(out, "  %bp = getelementptr inbounds i8, ptr %s, i64 %i").unwrap();
        writeln!(out, "  %ch = load i8, ptr %bp, align 1").unwrap();
        writeln!(
            out,
            "  call void asm sideeffect \"movw $$0x3f8, %dx\\0Aoutb %al, %dx\", \"{{al}},~{{rdx}}\"(i8 %ch) #3"
        )
        .unwrap();
    } else {
        writeln!(out, "  %st_p = inttoptr i32 1073758212 to ptr").unwrap(); // 0x4000_4004
        writeln!(out, "  %st = load volatile i32, ptr %st_p, align 4").unwrap();
        writeln!(out, "  %bit = and i32 %st, 1").unwrap();
        writeln!(out, "  %rdy = icmp eq i32 %bit, 0").unwrap();
        writeln!(out, "  br i1 %rdy, label %emit, label %wait_tx").unwrap();
        writeln!(out, "emit:").unwrap();
        writeln!(out, "  %bp = getelementptr inbounds i8, ptr %s, i32 %i").unwrap();
        writeln!(out, "  %ch = load i8, ptr %bp, align 1").unwrap();
        writeln!(out, "  %ch32 = zext i8 %ch to i32").unwrap();
        writeln!(out, "  %dr_p = inttoptr i32 1073758208 to ptr").unwrap(); // 0x4000_4000
        writeln!(out, "  store volatile i32 %ch32, ptr %dr_p, align 4").unwrap();
    }
    writeln!(out, "  %next = add {p_int} %i, 1").unwrap();
    writeln!(out, "  br label %loop").unwrap();
    writeln!(out, "exit:").unwrap();
    writeln!(out, "  ret void").unwrap();
    writeln!(out, "}}").unwrap();

    if target_triple.starts_with("riscv") {
        // ABI-sound setjmp/longjmp wrapper + mret trap trampoline for RISC-V emitted via module asm
        // so LLVM treats `@__mantle_test_invoke` as a normal returning C-ABI function.
        let (epc_csr, ret_inst) = if privilege.is_riscv_supervisor() {
            ("sepc", "sret")
        } else {
            ("mepc", "mret")
        };
        let invoke_asm = escape_llvm_asm(&format!(
            ".section .text.__mantle_test_invoke,\"ax\",@progbits\n\
             .globl __mantle_test_invoke\n\
             .type __mantle_test_invoke,@function\n\
             .align 2\n\
             __mantle_test_invoke:\n\
             addi sp, sp, -112\n\
             sd ra, 104(sp)\n\
             sd s0, 96(sp)\n\
             sd s1, 88(sp)\n\
             sd s2, 80(sp)\n\
             sd s3, 72(sp)\n\
             sd s4, 64(sp)\n\
             sd s5, 56(sp)\n\
             sd s6, 48(sp)\n\
             sd s7, 40(sp)\n\
             sd s8, 32(sp)\n\
             sd s9, 24(sp)\n\
             sd s10, 16(sp)\n\
             sd s11, 8(sp)\n\
             la t0, __mantle_test_jmpbuf\n\
             sd sp, 0(t0)\n\
             la t1, 1f\n\
             sd t1, 8(t0)\n\
             jalr ra, a0, 0\n\
             li a0, 0\n\
             j 2f\n\
             1:\n\
             li a0, 1\n\
             2:\n\
             ld ra, 104(sp)\n\
             ld s0, 96(sp)\n\
             ld s1, 88(sp)\n\
             ld s2, 80(sp)\n\
             ld s3, 72(sp)\n\
             ld s4, 64(sp)\n\
             ld s5, 56(sp)\n\
             ld s6, 48(sp)\n\
             ld s7, 40(sp)\n\
             ld s8, 32(sp)\n\
             ld s9, 24(sp)\n\
             ld s10, 16(sp)\n\
             ld s11, 8(sp)\n\
             addi sp, sp, 112\n\
             ret\n\
             .size __mantle_test_invoke, .-__mantle_test_invoke\n\
             .section .text.__mantle_test_trap,\"ax\",@progbits\n\
             .globl __mantle_test_trap\n\
             .type __mantle_test_trap,@function\n\
             .align 2\n\
             __mantle_test_trap:\n\
             la t0, __mantle_test_jmpbuf\n\
             ld sp, 0(t0)\n\
             la t0, __mantle_test_trap_resume\n\
             csrw {epc_csr}, t0\n\
             {ret_inst}\n\
             .size __mantle_test_trap, .-__mantle_test_trap"
        ));
        writeln!(out, "module asm \"{invoke_asm}\"").unwrap();
        writeln!(out, "declare dso_local i32 @__mantle_test_invoke(ptr) #0").unwrap();

        let abort_asm = escape_llvm_asm(
            "la t0, __mantle_test_jmpbuf\n\
             ld sp, 0(t0)\n\
             ld t1, 8(t0)\n\
             jr t1",
        );
        writeln!(out, "define dso_local void @__mantle_test_abort() #1 {{").unwrap();
        writeln!(out, "entry:").unwrap();
        writeln!(out, "  call void asm sideeffect \"{abort_asm}\", \"\"() #2").unwrap();
        writeln!(out, "  unreachable").unwrap();
        writeln!(out, "}}").unwrap();

        writeln!(
            out,
            "define dso_local void @__mantle_test_trap_resume() #0 {{"
        )
        .unwrap();
        writeln!(out, "entry:").unwrap();
        writeln!(
            out,
            "  call void @__mantle_test_puts(ptr @.test.trap_msg, {p_int} {})",
            trap_msg.len()
        )
        .unwrap();
        writeln!(out, "  call void @__mantle_test_abort()").unwrap();
        writeln!(out, "  unreachable").unwrap();
        writeln!(out, "}}").unwrap();

        writeln!(
            out,
            "define dso_local void @__mantle_test_fail(ptr %msg, {p_int} %len) #0 {{"
        )
        .unwrap();
        writeln!(out, "entry:").unwrap();
        writeln!(
            out,
            "  call void @__mantle_test_puts(ptr %msg, {p_int} %len)"
        )
        .unwrap();
        writeln!(out, "  call void @__mantle_test_abort()").unwrap();
        writeln!(out, "  unreachable").unwrap();
        writeln!(out, "}}").unwrap();
    } else if target_triple.starts_with("aarch64") {
        // ABI-sound setjmp/longjmp wrapper + VBAR_EL1 synchronous trap vector for AArch64.
        let elr_reg = if privilege.is_aarch64_el2() {
            "elr_el2"
        } else {
            "elr_el1"
        };
        let invoke_asm = escape_llvm_asm(&format!(
            ".section .text.__mantle_test_invoke,\"ax\",@progbits\n\
             .globl __mantle_test_invoke\n\
             .type __mantle_test_invoke,@function\n\
             .balign 4\n\
             __mantle_test_invoke:\n\
             sub sp, sp, #96\n\
             stp x19, x20, [sp, #0]\n\
             stp x21, x22, [sp, #16]\n\
             stp x23, x24, [sp, #32]\n\
             stp x25, x26, [sp, #48]\n\
             stp x27, x28, [sp, #64]\n\
             stp x29, x30, [sp, #80]\n\
             adrp x1, __mantle_test_jmpbuf\n\
             add x1, x1, :lo12:__mantle_test_jmpbuf\n\
             mov x2, sp\n\
             str x2, [x1, #0]\n\
             adr x2, 1f\n\
             str x2, [x1, #8]\n\
             blr x0\n\
             mov w0, #0\n\
             b 2f\n\
             1:\n\
             mov w0, #1\n\
             2:\n\
             ldp x19, x20, [sp, #0]\n\
             ldp x21, x22, [sp, #16]\n\
             ldp x23, x24, [sp, #32]\n\
             ldp x25, x26, [sp, #48]\n\
             ldp x27, x28, [sp, #64]\n\
             ldp x29, x30, [sp, #80]\n\
             add sp, sp, #96\n\
             ret\n\
             .size __mantle_test_invoke, .-__mantle_test_invoke\n\
             .section .text.__mantle_test_trap,\"ax\",@progbits\n\
             .globl __mantle_test_trap\n\
             .type __mantle_test_trap,@function\n\
             .balign 4\n\
             __mantle_test_trap:\n\
             adrp x0, __mantle_test_jmpbuf\n\
             add x0, x0, :lo12:__mantle_test_jmpbuf\n\
             ldr x1, [x0, #0]\n\
             mov sp, x1\n\
             adrp x0, __mantle_test_trap_resume\n\
             add x0, x0, :lo12:__mantle_test_trap_resume\n\
             msr {elr_reg}, x0\n\
             eret\n\
             .size __mantle_test_trap, .-__mantle_test_trap\n\
             .section .text.__mantle_test_vectors,\"ax\",@progbits\n\
             .globl __mantle_test_vectors\n\
             .balign 2048\n\
             __mantle_test_vectors:\n\
             .balign 0x80\n\
             b __mantle_test_trap\n\
             .balign 0x80\n\
             b __mantle_test_trap\n\
             .balign 0x80\n\
             b __mantle_test_trap\n\
             .balign 0x80\n\
             b __mantle_test_trap\n\
             .balign 0x80\n\
             b __mantle_test_trap\n\
             .balign 0x80\n\
             b __mantle_test_trap\n\
             .balign 0x80\n\
             b __mantle_test_trap\n\
             .balign 0x80\n\
             b __mantle_test_trap"
        ));
        writeln!(out, "module asm \"{invoke_asm}\"").unwrap();
        writeln!(out, "declare dso_local i32 @__mantle_test_invoke(ptr) #0").unwrap();

        let abort_asm = escape_llvm_asm(
            "adrp x0, __mantle_test_jmpbuf\n\
             add x0, x0, :lo12:__mantle_test_jmpbuf\n\
             ldr x1, [x0, #0]\n\
             mov sp, x1\n\
             ldr x2, [x0, #8]\n\
             br x2",
        );
        writeln!(out, "define dso_local void @__mantle_test_abort() #1 {{").unwrap();
        writeln!(out, "entry:").unwrap();
        writeln!(out, "  call void asm sideeffect \"{abort_asm}\", \"\"() #2").unwrap();
        writeln!(out, "  unreachable").unwrap();
        writeln!(out, "}}").unwrap();

        writeln!(
            out,
            "define dso_local void @__mantle_test_trap_resume() #0 {{"
        )
        .unwrap();
        writeln!(out, "entry:").unwrap();
        writeln!(
            out,
            "  call void @__mantle_test_puts(ptr @.test.trap_msg, {p_int} {})",
            trap_msg.len()
        )
        .unwrap();
        writeln!(out, "  call void @__mantle_test_abort()").unwrap();
        writeln!(out, "  unreachable").unwrap();
        writeln!(out, "}}").unwrap();

        writeln!(
            out,
            "define dso_local void @__mantle_test_fail(ptr %msg, {p_int} %len) #0 {{"
        )
        .unwrap();
        writeln!(out, "entry:").unwrap();
        writeln!(
            out,
            "  call void @__mantle_test_puts(ptr %msg, {p_int} %len)"
        )
        .unwrap();
        writeln!(out, "  call void @__mantle_test_abort()").unwrap();
        writeln!(out, "  unreachable").unwrap();
        writeln!(out, "}}").unwrap();
    } else if target_triple.starts_with("x86_64") {
        // SysV x86_64 callee-saved setjmp/longjmp wrapper + #UD (vector 6) IDT trap recovery
        let invoke_asm = escape_llvm_asm(
            ".section .text.__mantle_test_invoke,\"ax\",@progbits\n\
             .globl __mantle_test_invoke\n\
             .type __mantle_test_invoke,@function\n\
             .balign 16\n\
             __mantle_test_invoke:\n\
             pushq %rbx\n\
             pushq %rbp\n\
             pushq %r12\n\
             pushq %r13\n\
             pushq %r14\n\
             pushq %r15\n\
             subq $8, %rsp\n\
             leaq __mantle_test_jmpbuf(%rip), %rax\n\
             movq %rsp, 0(%rax)\n\
             leaq 1f(%rip), %rcx\n\
             movq %rcx, 8(%rax)\n\
             call *%rdi\n\
             xorl %eax, %eax\n\
             jmp 2f\n\
             1:\n\
             movl $1, %eax\n\
             2:\n\
             addq $8, %rsp\n\
             popq %r15\n\
             popq %r14\n\
             popq %r13\n\
             popq %r12\n\
             popq %rbp\n\
             popq %rbx\n\
             ret\n\
             .size __mantle_test_invoke, .-__mantle_test_invoke\n\
             .section .text.__mantle_test_trap,\"ax\",@progbits\n\
             .globl __mantle_test_trap\n\
             .type __mantle_test_trap,@function\n\
             __mantle_test_trap:\n\
             leaq __mantle_test_trap_resume(%rip), %rax\n\
             movq %rax, 0(%rsp)\n\
             leaq __mantle_test_jmpbuf(%rip), %rcx\n\
             movq 0(%rcx), %rdx\n\
             movq %rdx, 24(%rsp)\n\
             iretq\n\
             .size __mantle_test_trap, .-__mantle_test_trap\n\
             .section .bss.__mantle_test_idt,\"aw\",@nobits\n\
             .balign 16\n\
             __mantle_test_idt:\n\
             .skip 4096\n\
             __mantle_test_idtr:\n\
             .skip 10\n\
             .section .text.__mantle_test_load_idt,\"ax\",@progbits\n\
             .globl __mantle_test_load_idt\n\
             __mantle_test_load_idt:\n\
             leaq __mantle_test_idt(%rip), %rdi\n\
             leaq __mantle_test_trap(%rip), %rax\n\
             movl $32, %ecx\n\
             3:\n\
             movw %ax, 0(%rdi)\n\
             movw $0x08, 2(%rdi)\n\
             movb $0, 4(%rdi)\n\
             movb $0x8e, 5(%rdi)\n\
             movq %rax, %rdx\n\
             shrq $16, %rdx\n\
             movw %dx, 6(%rdi)\n\
             shrq $16, %rdx\n\
             movl %edx, 8(%rdi)\n\
             movl $0, 12(%rdi)\n\
             addq $16, %rdi\n\
             decl %ecx\n\
             jnz 3b\n\
             leaq __mantle_test_idt(%rip), %rax\n\
             leaq __mantle_test_idtr(%rip), %rcx\n\
             movw $4095, 0(%rcx)\n\
             movq %rax, 2(%rcx)\n\
             lidt (%rcx)\n\
             ret",
        );
        writeln!(out, "module asm \"{invoke_asm}\"").unwrap();
        writeln!(out, "declare dso_local i32 @__mantle_test_invoke(ptr) #0").unwrap();
        writeln!(out, "declare dso_local void @__mantle_test_load_idt() #0").unwrap();

        let abort_asm = escape_llvm_asm(
            "leaq __mantle_test_jmpbuf(%rip), %rax\n\
             movq 0(%rax), %rsp\n\
             jmp *8(%rax)",
        );
        writeln!(out, "define dso_local void @__mantle_test_abort() #1 {{").unwrap();
        writeln!(out, "entry:").unwrap();
        writeln!(out, "  call void asm sideeffect \"{abort_asm}\", \"\"() #2").unwrap();
        writeln!(out, "  unreachable").unwrap();
        writeln!(out, "}}").unwrap();

        writeln!(
            out,
            "define dso_local void @__mantle_test_trap_resume() #0 {{"
        )
        .unwrap();
        writeln!(out, "entry:").unwrap();
        writeln!(
            out,
            "  call void @__mantle_test_puts(ptr @.test.trap_msg, {p_int} {})",
            trap_msg.len()
        )
        .unwrap();
        writeln!(out, "  call void @__mantle_test_abort()").unwrap();
        writeln!(out, "  unreachable").unwrap();
        writeln!(out, "}}").unwrap();

        writeln!(
            out,
            "define dso_local void @__mantle_test_fail(ptr %msg, {p_int} %len) #0 {{"
        )
        .unwrap();
        writeln!(out, "entry:").unwrap();
        writeln!(
            out,
            "  call void @__mantle_test_puts(ptr %msg, {p_int} %len)"
        )
        .unwrap();
        writeln!(out, "  call void @__mantle_test_abort()").unwrap();
        writeln!(out, "  unreachable").unwrap();
        writeln!(out, "}}").unwrap();
    } else {
        // ARM Cortex-M4 (Thumb-2): AAPCS setjmp/longjmp wrapper + exception-return trap recovery.
        let invoke_asm = escape_llvm_asm(
            ".syntax unified\n\
             .thumb\n\
             .section .text.__mantle_test_invoke,\"ax\",%progbits\n\
             .globl __mantle_test_invoke\n\
             .type __mantle_test_invoke,%function\n\
             .thumb_func\n\
             .balign 4\n\
             __mantle_test_invoke:\n\
             push {r3-r11, lr}\n\
             movw r1, #:lower16:__mantle_test_jmpbuf\n\
             movt r1, #:upper16:__mantle_test_jmpbuf\n\
             str sp, [r1, #0]\n\
             adr r2, 1f\n\
             orrs r2, r2, #1\n\
             str r2, [r1, #4]\n\
             blx r0\n\
             movs r0, #0\n\
             b 2f\n\
             .balign 4\n\
             1:\n\
             movs r0, #1\n\
             2:\n\
             pop {r3-r11, pc}\n\
             .size __mantle_test_invoke, .-__mantle_test_invoke\n\
             .section .text.__mantle_test_trap,\"ax\",%progbits\n\
             .globl __mantle_test_trap\n\
             .type __mantle_test_trap,%function\n\
             .thumb_func\n\
             .balign 4\n\
             __mantle_test_trap:\n\
             movw r0, #:lower16:__mantle_test_trap_resume\n\
             movt r0, #:upper16:__mantle_test_trap_resume\n\
             bic r0, r0, #1\n\
             str r0, [sp, #24]\n\
             bx lr\n\
             .size __mantle_test_trap, .-__mantle_test_trap",
        );
        writeln!(out, "module asm \"{invoke_asm}\"").unwrap();
        writeln!(out, "declare dso_local i32 @__mantle_test_invoke(ptr) #0").unwrap();
        writeln!(out, "declare dso_local void @__mantle_test_trap() #0").unwrap();

        let abort_asm = escape_llvm_asm(
            "movw r0, #:lower16:__mantle_test_jmpbuf\n\
             movt r0, #:upper16:__mantle_test_jmpbuf\n\
             ldr sp, [r0, #0]\n\
             ldr r1, [r0, #4]\n\
             bx r1",
        );
        writeln!(out, "define dso_local void @__mantle_test_abort() #1 {{").unwrap();
        writeln!(out, "entry:").unwrap();
        writeln!(out, "  call void asm sideeffect \"{abort_asm}\", \"\"() #2").unwrap();
        writeln!(out, "  unreachable").unwrap();
        writeln!(out, "}}").unwrap();

        let restore_sp_asm = escape_llvm_asm(
            "movw r0, #:lower16:__mantle_test_jmpbuf\n\
             movt r0, #:upper16:__mantle_test_jmpbuf\n\
             ldr sp, [r0, #0]\n\
             b __mantle_test_trap_print",
        );
        writeln!(
            out,
            "define dso_local void @__mantle_test_trap_resume() #1 {{"
        )
        .unwrap();
        writeln!(out, "entry:").unwrap();
        writeln!(
            out,
            "  call void asm sideeffect \"{restore_sp_asm}\", \"\"() #2"
        )
        .unwrap();
        writeln!(out, "  unreachable").unwrap();
        writeln!(out, "}}").unwrap();

        writeln!(
            out,
            "define dso_local void @__mantle_test_trap_print() #0 {{"
        )
        .unwrap();
        writeln!(out, "entry:").unwrap();
        writeln!(
            out,
            "  call void @__mantle_test_puts(ptr @.test.trap_msg, {p_int} {})",
            trap_msg.len()
        )
        .unwrap();
        writeln!(out, "  call void @__mantle_test_abort()").unwrap();
        writeln!(out, "  unreachable").unwrap();
        writeln!(out, "}}").unwrap();

        writeln!(
            out,
            "define dso_local void @__mantle_test_fail(ptr %msg, {p_int} %len) #0 {{"
        )
        .unwrap();
        writeln!(out, "entry:").unwrap();
        writeln!(
            out,
            "  call void @__mantle_test_puts(ptr %msg, {p_int} %len)"
        )
        .unwrap();
        writeln!(out, "  call void @__mantle_test_abort()").unwrap();
        writeln!(out, "  unreachable").unwrap();
        writeln!(out, "}}").unwrap();
    }

    // Emit `@__mantle_test_runner() -> !`
    writeln!(out, "define dso_local void @__mantle_test_runner() #0 {{").unwrap();
    writeln!(out, "entry:").unwrap();
    if target_triple.starts_with("riscv") {
        let tvec = if privilege.is_riscv_supervisor() {
            "stvec"
        } else {
            "mtvec"
        };
        writeln!(
            out,
            "  call void asm sideeffect \"la t0, __mantle_test_trap\\0Acsrw {tvec}, t0\", \"~{{t0}}\"() #3"
        )
        .unwrap();
    } else if target_triple.starts_with("aarch64") {
        let vbar = if privilege.is_aarch64_el2() {
            "vbar_el2"
        } else {
            "vbar_el1"
        };
        writeln!(
            out,
            "  call void asm sideeffect \"adrp x0, __mantle_test_vectors\\0Aadd x0, x0, :lo12:__mantle_test_vectors\\0Amsr {vbar}, x0\\0Aisb\", \"~{{x0}}\"() #3"
        )
        .unwrap();
    } else if target_triple.starts_with("x86_64") {
        writeln!(out, "  call void @__mantle_test_load_idt()").unwrap();
    }
    writeln!(out, "  %failed_slot = alloca i32").unwrap();
    writeln!(out, "  store i32 0, ptr %failed_slot").unwrap();

    for (i, (name, should_trap)) in tests.iter().enumerate() {
        let run_len = format!("[mantle-test] RUN {name}\n").len();
        let pass_len = format!("[mantle-test] PASS {name}\n").len();
        let fail_len = format!("[mantle-test] FAIL {name}\n").len();
        writeln!(
            out,
            "  call void @__mantle_test_puts(ptr @.test.run.{i}, {p_int} {run_len})"
        )
        .unwrap();
        writeln!(
            out,
            "  %rc.{i} = call i32 @__mantle_test_invoke(ptr @{name})"
        )
        .unwrap();
        let cmp = if *should_trap { "ne" } else { "eq" };
        writeln!(out, "  %ok.{i} = icmp {cmp} i32 %rc.{i}, 0").unwrap();
        writeln!(out, "  br i1 %ok.{i}, label %pass.{i}, label %fail.{i}").unwrap();
        writeln!(out, "pass.{i}:").unwrap();
        writeln!(
            out,
            "  call void @__mantle_test_puts(ptr @.test.pass.{i}, {p_int} {pass_len})"
        )
        .unwrap();
        writeln!(out, "  br label %next.{i}").unwrap();
        writeln!(out, "fail.{i}:").unwrap();
        if *should_trap {
            writeln!(
                out,
                "  call void @__mantle_test_puts(ptr @.test.no_trap_msg, {p_int} {})",
                no_trap_msg.len()
            )
            .unwrap();
        }
        writeln!(
            out,
            "  call void @__mantle_test_puts(ptr @.test.fail.{i}, {p_int} {fail_len})"
        )
        .unwrap();
        writeln!(out, "  %fc.{i} = load i32, ptr %failed_slot").unwrap();
        writeln!(out, "  %fc1.{i} = add i32 %fc.{i}, 1").unwrap();
        writeln!(out, "  store i32 %fc1.{i}, ptr %failed_slot").unwrap();
        writeln!(out, "  br label %next.{i}").unwrap();
        writeln!(out, "next.{i}:").unwrap();
    }

    writeln!(
        out,
        "  call void @__mantle_test_puts(ptr @.test.done_msg, {p_int} {})",
        done_msg.len()
    )
    .unwrap();
    if target_triple.starts_with("riscv") {
        writeln!(out, "  %total_fail = load i32, ptr %failed_slot").unwrap();
        writeln!(out, "  %all_ok = icmp eq i32 %total_fail, 0").unwrap();
        writeln!(out, "  %code = select i1 %all_ok, i32 21845, i32 13107").unwrap(); // 0x5555 or 0x3333
        writeln!(out, "  %fin = inttoptr i64 1048576 to ptr").unwrap(); // 0x0010_0000
        writeln!(out, "  store volatile i32 %code, ptr %fin, align 4").unwrap();
    } else if target_triple.starts_with("aarch64") {
        // PSCI_SYSTEM_OFF (0x8400_0008) cleanly exits QEMU `virt`.
        writeln!(
            out,
            "  call void asm sideeffect \"movz x0, #0x0008\\0Amovk x0, #0x8400, lsl #16\\0Ahvc #0\", \"~{{x0}}\"() #3"
        )
        .unwrap();
    } else if target_triple.starts_with("x86_64") {
        // QEMU isa-debug-exit at I/O port 0xF4 (exit code = (val << 1) | 1).
        writeln!(out, "  %total_fail = load i32, ptr %failed_slot").unwrap();
        writeln!(out, "  %all_ok = icmp eq i32 %total_fail, 0").unwrap();
        writeln!(out, "  %exit_b = select i1 %all_ok, i8 0, i8 1").unwrap();
        writeln!(
            out,
            "  call void asm sideeffect \"movw $$0xf4, %dx\\0Aoutb %al, %dx\", \"{{al}},~{{rdx}}\"(i8 %exit_b) #3"
        )
        .unwrap();
    } else {
        // ARM Cortex-M semihosting SYS_EXIT (0x18) with ADP_Stopped_ApplicationExit (0x20026).
        writeln!(
            out,
            "  call void asm sideeffect \"movs r0, #0x18\\0Amovw r1, #0x0026\\0Amovt r1, #0x0002\\0Abkpt #0xAB\", \"~{{r0}},~{{r1}}\"() #3"
        )
        .unwrap();
    }
    writeln!(out, "  br label %halt").unwrap();
    writeln!(out, "halt:").unwrap();
    let halt_insn = if target_triple.starts_with("x86_64") {
        "hlt"
    } else {
        "wfi"
    };
    writeln!(out, "  call void asm sideeffect \"{halt_insn}\", \"\"() #3").unwrap();
    writeln!(out, "  br label %halt").unwrap();
    writeln!(out, "}}").unwrap();
}

fn format_llvm_float(v: f64, ty: &Ty) -> String {
    let bits = if *ty == Ty::F32 {
        ((v as f32) as f64).to_bits()
    } else {
        v.to_bits()
    };
    format!("0x{bits:016X}")
}

#[derive(Debug, Clone, Copy)]
struct ResetSectionPlan {
    emit_data_copy: bool,
    unroll_data_copy: bool,
    emit_bss_zero: bool,
    unroll_bss_zero: bool,
}

fn const_is_all_zero(c: &MirConst) -> bool {
    match c {
        MirConst::Zero => true,
        MirConst::Int(v, _) => *v == 0,
        MirConst::Float(v, _) => v.to_bits() == 0,
        MirConst::Bool(b) => !*b,
        MirConst::Str { .. } | MirConst::FnPtr(_) => false,
        MirConst::Struct { fields, .. } => fields.iter().all(const_is_all_zero),
        MirConst::Array { elems, .. } => elems.iter().all(const_is_all_zero),
        MirConst::ArrayRepeat { value, len, .. } => *len == 0 || const_is_all_zero(value),
    }
}

fn ty_size(ty: &Ty, program: &MirProgram, ptr_bits: u8) -> u64 {
    let ptr_bytes = (ptr_bits / 8) as u64;
    match ty {
        Ty::Unit | Ty::Never | Ty::Error => 0,
        Ty::Bool | Ty::U8 | Ty::I8 => 1,
        Ty::U16 | Ty::I16 => 2,
        Ty::U32 | Ty::I32 | Ty::F32 => 4,
        Ty::U64 | Ty::I64 | Ty::F64 | Ty::IntLit | Ty::FloatLit => 8,
        Ty::Usize | Ty::Isize | Ty::Ptr { .. } | Ty::FnPtr { .. } | Ty::MmioHandle(_) => ptr_bytes,
        Ty::Slice { .. } => ptr_bytes * 2,
        Ty::Atomic(ak) => atomic_align(*ak, ptr_bits) as u64,
        Ty::Array { elem, len } => ty_size(elem, program, ptr_bits).saturating_mul(*len),
        Ty::MaybeUninit(inner) => ty_size(inner, program, ptr_bits),
        Ty::Enum(idx) => {
            let en = &program.enums[*idx];
            if en.is_tagged {
                let tag_sz = ty_size(&en.backing_ty, program, ptr_bits);
                let align = ty_align(ty, program, ptr_bits).max(1);
                let pay_off = tag_sz.div_ceil(en.payload_align.max(1)) * en.payload_align.max(1);
                let total = pay_off.saturating_add(en.payload_size);
                total.div_ceil(align) * align
            } else {
                ty_size(&en.backing_ty, program, ptr_bits)
            }
        }
        Ty::Struct(idx) => {
            let st = &program.structs[*idx];
            let mut off = 0u64;
            for ft in &st.fields {
                if !st.packed {
                    let fa = ty_align(ft, program, ptr_bits).max(1);
                    off = off.div_ceil(fa) * fa;
                }
                off = off.saturating_add(ty_size(ft, program, ptr_bits));
            }
            if !st.packed {
                off = off.saturating_add(st.tail_pad);
            }
            off
        }
        _ => 0,
    }
}

fn compute_reset_section_plan(
    program: &MirProgram,
    ptr_bits: u8,
    has_flash: bool,
    whole_program: bool,
    cg_opts: CodegenOptions,
    asm_mentions_data_or_bss: bool,
) -> ResetSectionPlan {
    let can_bound_sections = whole_program
        && program.extern_fns.is_empty()
        && !asm_mentions_data_or_bss
        && !program.statics.iter().any(|s| s.is_extern)
        && !program
            .extern_symbols
            .iter()
            .any(|s| s.starts_with("__data_") || s.starts_with("__bss_"));

    let mut est_data_bytes = 0u64;
    let mut est_bss_bytes = 0u64;
    for st in &program.statics {
        if st.is_extern {
            continue;
        }
        let sz = ty_size(&st.ty, program, ptr_bits).max(1);
        let is_writable = st.mutable || ty_contains_atomic(&st.ty, program);
        let is_zero = st.init.as_ref().is_none_or(const_is_all_zero);
        match st.section.as_deref() {
            Some(".data") => est_data_bytes = est_data_bytes.saturating_add(sz),
            Some(".bss") => est_bss_bytes = est_bss_bytes.saturating_add(sz),
            None if is_writable => {
                if is_zero {
                    est_bss_bytes = est_bss_bytes.saturating_add(sz);
                } else {
                    est_data_bytes = est_data_bytes.saturating_add(sz);
                }
            }
            _ => {}
        }
    }

    let allow_elide = cg_opts.elide_empty_reset_sections && can_bound_sections;
    let emit_data_copy = has_flash && (!allow_elide || est_data_bytes > 0);
    let emit_bss_zero = !allow_elide || est_bss_bytes > 0;
    let unroll_data_copy =
        emit_data_copy && !cg_opts.opt_for_size && (!can_bound_sections || est_data_bytes >= 128);
    let unroll_bss_zero =
        emit_bss_zero && !cg_opts.opt_for_size && (!can_bound_sections || est_bss_bytes >= 128);

    ResetSectionPlan {
        emit_data_copy,
        unroll_data_copy,
        emit_bss_zero,
        unroll_bss_zero,
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_auto_reset(
    out: &mut String,
    entry_name: &str,
    target_triple: &str,
    ptr_bits: u8,
    has_fpu: bool,
    has_aarch64_irq: bool,
    has_x86_64_irq: bool,
    pvh_boot: bool,
    privilege: PrivilegeMode,
    preserve_boot_args: bool,
    plan: ResetSectionPlan,
) {
    let asm_body = if target_triple.starts_with("riscv") {
        // Use `t0..t6` when preserving incoming boot arguments (`a0..a7`); otherwise use
        // RVC-compressible `a0..a5` for smaller 16-bit compressed `.text.entry` code.
        let (r0, r1, r2, r3, r4, r5, r6) = if preserve_boot_args {
            ("t0", "t1", "t2", "t3", "t4", "t5", "t6")
        } else {
            ("a0", "a1", "a2", "a3", "a4", "a5", "t0")
        };
        let mut s = String::from("la sp, __stack_top\n");
        if has_fpu {
            // Enable RISC-V F/D extension in mstatus.FS / sstatus.FS (bits 14:13 = 01 Initial -> 0x2000)
            let status_csr = if privilege.is_riscv_supervisor() {
                "sstatus"
            } else {
                "mstatus"
            };
            writeln!(s, "li {r0}, 0x2000\ncsrs {status_csr}, {r0}").unwrap();
        }
        let (ld_op, st_op, step) = if ptr_bits == 32 {
            ("lw", "sw", 4u32)
        } else {
            ("ld", "sd", 8u32)
        };
        let step4 = step * 4;
        if plan.emit_data_copy {
            if !plan.unroll_data_copy {
                writeln!(
                    s,
                    "la {r0}, __data_load\n\
                     la {r1}, __data_start\n\
                     la {r2}, __data_end\n\
                     1:\n\
                     bgeu {r1}, {r2}, 2f\n\
                     {ld_op} {r3}, 0({r0})\n\
                     {st_op} {r3}, 0({r1})\n\
                     addi {r0}, {r0}, {step}\n\
                     addi {r1}, {r1}, {step}\n\
                     j 1b\n\
                     2:"
                )
                .unwrap();
            } else {
                writeln!(
                    s,
                    "la {r0}, __data_load\n\
                     la {r1}, __data_start\n\
                     la {r2}, __data_end\n\
                     sub {r3}, {r2}, {r1}\n\
                     li {r4}, {step4}\n\
                     bltu {r3}, {r4}, 6f\n\
                     addi {r3}, {r2}, -{step4}\n\
                     1:\n\
                     bgtu {r1}, {r3}, 6f\n\
                     {ld_op} {r4}, 0({r0})\n\
                     {ld_op} {r5}, {s1}({r0})\n\
                     {ld_op} {r6}, {s2}({r0})\n\
                     {st_op} {r4}, 0({r1})\n\
                     {st_op} {r5}, {s1}({r1})\n\
                     {st_op} {r6}, {s2}({r1})\n\
                     {ld_op} {r4}, {s3}({r0})\n\
                     {st_op} {r4}, {s3}({r1})\n\
                     addi {r0}, {r0}, {step4}\n\
                     addi {r1}, {r1}, {step4}\n\
                     j 1b\n\
                     6:\n\
                     bgeu {r1}, {r2}, 2f\n\
                     {ld_op} {r3}, 0({r0})\n\
                     {st_op} {r3}, 0({r1})\n\
                     addi {r0}, {r0}, {step}\n\
                     addi {r1}, {r1}, {step}\n\
                     j 6b\n\
                     2:",
                    s1 = step,
                    s2 = step * 2,
                    s3 = step * 3,
                )
                .unwrap();
            }
        }
        if plan.emit_bss_zero {
            if !plan.unroll_bss_zero {
                writeln!(
                    s,
                    "la {r0}, __bss_start\n\
                     la {r1}, __bss_end\n\
                     li {r2}, 0\n\
                     3:\n\
                     bgeu {r0}, {r1}, 4f\n\
                     {st_op} {r2}, 0({r0})\n\
                     addi {r0}, {r0}, {step}\n\
                     j 3b\n\
                     4:"
                )
                .unwrap();
            } else {
                writeln!(
                    s,
                    "la {r0}, __bss_start\n\
                     la {r1}, __bss_end\n\
                     li {r4}, 0\n\
                     sub {r2}, {r1}, {r0}\n\
                     li {r3}, {step4}\n\
                     bltu {r2}, {r3}, 5f\n\
                     addi {r2}, {r1}, -{step4}\n\
                     3:\n\
                     bgtu {r0}, {r2}, 5f\n\
                     {st_op} {r4}, 0({r0})\n\
                     {st_op} {r4}, {s1}({r0})\n\
                     {st_op} {r4}, {s2}({r0})\n\
                     {st_op} {r4}, {s3}({r0})\n\
                     addi {r0}, {r0}, {step4}\n\
                     j 3b\n\
                     5:\n\
                     bgeu {r0}, {r1}, 4f\n\
                     {st_op} {r4}, 0({r0})\n\
                     addi {r0}, {r0}, {step}\n\
                     j 5b\n\
                     4:",
                    s1 = step,
                    s2 = step * 2,
                    s3 = step * 3,
                )
                .unwrap();
            }
        }
        writeln!(s, "tail {entry_name}").unwrap();
        s
    } else if target_triple.starts_with("aarch64") {
        let (r0, r1, r2, r3) = if preserve_boot_args {
            ("x9", "x10", "x11", "x12")
        } else {
            ("x0", "x1", "x2", "x3")
        };
        let mut s = format!(
            "adrp {r0}, __stack_top\n\
             add {r0}, {r0}, :lo12:__stack_top\n\
             mov sp, {r0}\n"
        );
        if has_fpu {
            if privilege.is_aarch64_el2() {
                // Allow FP/SIMD at EL2 by clearing CPTR_EL2.TFP (bit 10)
                writeln!(
                    s,
                    "mrs {r0}, cptr_el2\nbic {r0}, {r0}, #0x400\nmsr cptr_el2, {r0}\nisb"
                )
                .unwrap();
            } else {
                // Enable FP/SIMD at EL1 via CPACR_EL1.FPEN = 0b11 (bits 21:20)
                writeln!(s, "mov {r0}, #0x00300000\nmsr cpacr_el1, {r0}\nisb").unwrap();
            }
        }
        if has_aarch64_irq {
            // Install 2048-byte aligned VBAR_EL1 / VBAR_EL2 exception vector table
            let vbar = if privilege.is_aarch64_el2() {
                "vbar_el2"
            } else {
                "vbar_el1"
            };
            writeln!(
                s,
                "adrp {r0}, __mantle_aarch64_vectors\n\
                 add {r0}, {r0}, :lo12:__mantle_aarch64_vectors\n\
                 msr {vbar}, {r0}\n\
                 isb"
            )
            .unwrap();
        }
        if plan.emit_data_copy {
            writeln!(
                s,
                "adrp {r0}, __data_load\n\
                 add {r0}, {r0}, :lo12:__data_load\n\
                 adrp {r1}, __data_start\n\
                 add {r1}, {r1}, :lo12:__data_start\n\
                 adrp {r2}, __data_end\n\
                 add {r2}, {r2}, :lo12:__data_end\n\
                 1:\n\
                 cmp {r1}, {r2}\n\
                 b.hs 2f\n\
                 ldr {r3}, [{r0}], #8\n\
                 str {r3}, [{r1}], #8\n\
                 b 1b\n\
                 2:"
            )
            .unwrap();
        }
        if plan.emit_bss_zero {
            if !plan.unroll_bss_zero {
                writeln!(
                    s,
                    "adrp {r0}, __bss_start\n\
                     add {r0}, {r0}, :lo12:__bss_start\n\
                     adrp {r1}, __bss_end\n\
                     add {r1}, {r1}, :lo12:__bss_end\n\
                     3:\n\
                     cmp {r0}, {r1}\n\
                     b.hs 4f\n\
                     str xzr, [{r0}], #8\n\
                     b 3b\n\
                     4:"
                )
                .unwrap();
            } else {
                writeln!(
                    s,
                    "adrp {r0}, __bss_start\n\
                     add {r0}, {r0}, :lo12:__bss_start\n\
                     adrp {r1}, __bss_end\n\
                     add {r1}, {r1}, :lo12:__bss_end\n\
                     sub {r2}, {r1}, {r0}\n\
                     cmp {r2}, #32\n\
                     b.lo 5f\n\
                     sub {r2}, {r1}, #32\n\
                     3:\n\
                     cmp {r0}, {r2}\n\
                     b.hi 5f\n\
                     stp xzr, xzr, [{r0}], #16\n\
                     stp xzr, xzr, [{r0}], #16\n\
                     b 3b\n\
                     5:\n\
                     cmp {r0}, {r1}\n\
                     b.hs 4f\n\
                     str xzr, [{r0}], #8\n\
                     b 5b\n\
                     4:"
                )
                .unwrap();
            }
        }
        writeln!(s, "b {entry_name}").unwrap();
        s
    } else if target_triple.starts_with("thumb") || target_triple.starts_with("arm") {
        // On ARM Cortex-M0+/M4/M33, initial SP is loaded by hardware from `.vectors[0]`.
        // Use 16-bit Thumb-1 PC-relative literal loads (`ldr rN, =sym`) + `ldmia`/`stmia`
        // auto-incrementing word transfers for minimum code size across all Cortex-M cores.
        let mut s = String::new();
        if preserve_boot_args {
            s.push_str("push {r0-r3}\n");
        }
        if has_fpu {
            // Enable Cortex-M4F CP10/CP11 full access in SCB->CPACR (0xE000_ED88)
            s.push_str(
                "ldr r0, =0xE000ED88\n\
                 ldr r1, [r0]\n\
                 orr r1, r1, #0x00F00000\n\
                 str r1, [r0]\n\
                 dsb\n\
                 isb\n",
            );
        }
        if plan.emit_data_copy {
            s.push_str(
                "ldr r0, =__data_load\n\
                 ldr r1, =__data_start\n\
                 ldr r2, =__data_end\n\
                 1:\n\
                 cmp r1, r2\n\
                 bhs 2f\n\
                 ldmia r0!, {r3}\n\
                 stmia r1!, {r3}\n\
                 b 1b\n\
                 2:\n",
            );
        }
        if plan.emit_bss_zero {
            s.push_str(
                "ldr r0, =__bss_start\n\
                 ldr r1, =__bss_end\n\
                 movs r2, #0\n\
                 3:\n\
                 cmp r0, r1\n\
                 bhs 4f\n\
                 stmia r0!, {r2}\n\
                 b 3b\n\
                 4:\n",
            );
        }
        if preserve_boot_args {
            s.push_str("pop {r0-r3}\n");
        }
        writeln!(s, "bl {entry_name}").unwrap();
        s
    } else if target_triple.starts_with("x86_64") {
        let mut s = String::new();
        if pvh_boot {
            // Reload 64-bit data segments after far jump from 32-bit PVH entry
            s.push_str(
                "movw $$0x10, %ax\n\
                 movw %ax, %ds\n\
                 movw %ax, %es\n\
                 movw %ax, %ss\n\
                 movw %ax, %fs\n\
                 movw %ax, %gs\n",
            );
        }
        s.push_str("leaq __stack_top(%rip), %rsp\nandq $$-16, %rsp\n");
        if preserve_boot_args && !pvh_boot {
            s.push_str(
                "movq %rdi, %r12\n\
                 movq %rsi, %r13\n\
                 movq %rdx, %r14\n\
                 movq %rcx, %r15\n",
            );
        }
        if plan.emit_bss_zero {
            s.push_str(
                "leaq __bss_start(%rip), %rdi\n\
                 leaq __bss_end(%rip), %rcx\n\
                 subq %rdi, %rcx\n\
                 xorl %eax, %eax\n\
                 cld\n\
                 movq %rcx, %rdx\n\
                 shrq $$3, %rcx\n\
                 rep stosq\n\
                 movq %rdx, %rcx\n\
                 andq $$7, %rcx\n\
                 rep stosb\n",
            );
        }
        if has_x86_64_irq {
            s.push_str("call __mantle_x86_64_load_idt\n");
        }
        if preserve_boot_args {
            if pvh_boot {
                // PVH ABI passes physical `hvm_start_info` pointer in 32-bit `%ebx` (preserved
                // across `__mantle_pvh_start`, `.bss` zeroing, and `__mantle_x86_64_load_idt`).
                s.push_str("movl %ebx, %edi\n");
            } else {
                s.push_str(
                    "movq %r12, %rdi\n\
                     movq %r13, %rsi\n\
                     movq %r14, %rdx\n\
                     movq %r15, %rcx\n",
                );
            }
        }
        writeln!(s, "jmp {entry_name}").unwrap();
        s
    } else {
        format!("b {entry_name}\n")
    };

    let escaped = escape_llvm_asm(asm_body.trim_end());
    writeln!(
        out,
        "define dso_local void @__mantle_reset() #1 section \".text.entry\" {{"
    )
    .unwrap();
    writeln!(out, "entry:").unwrap();
    writeln!(out, "  call void asm sideeffect \"{escaped}\", \"\"() #2").unwrap();
    writeln!(out, "  unreachable").unwrap();
    writeln!(out, "}}").unwrap();
}

/// Emits `XEN_ELFNOTE_PHYS32_ENTRY` (`.note.Xen`) and the 32-bit protected-mode -> 64-bit
/// long-mode PVH boot trampoline (`__mantle_pvh_start`), identity-mapping the first 1 GiB
/// using 2 MiB huge pages in `.pvh_pt` (NOLOAD, 0 bytes on disk) before jumping to `__mantle_reset`.
fn emit_x86_64_pvh_boot(out: &mut String) {
    let pvh_asm = escape_llvm_asm(
        ".section .note.Xen,\"a\",@note\n\
         .balign 4\n\
         .long 4\n\
         .long 4\n\
         .long 18\n\
         .asciz \"Xen\"\n\
         .balign 4\n\
         .long __mantle_pvh_start\n\
         .section .pvh_pt,\"aw\",@nobits\n\
         .balign 4096\n\
         __mantle_pvh_pml4:\n\
         .skip 4096\n\
         __mantle_pvh_pdpt:\n\
         .skip 4096\n\
         __mantle_pvh_pd:\n\
         .skip 4096\n\
         .section .rodata.__mantle_pvh_gdt,\"a\",@progbits\n\
         .balign 8\n\
         __mantle_pvh_gdt:\n\
         .quad 0\n\
         .quad 0x00af9a000000ffff\n\
         .quad 0x00cf92000000ffff\n\
         __mantle_pvh_gdtr:\n\
         .word 23\n\
         .long __mantle_pvh_gdt\n\
         .section .text.entry,\"ax\",@progbits\n\
         .code32\n\
         .globl __mantle_pvh_start\n\
         .type __mantle_pvh_start,@function\n\
         .balign 16\n\
         __mantle_pvh_start:\n\
         cli\n\
         cld\n\
         movl $__mantle_pvh_pml4, %edi\n\
         xorl %eax, %eax\n\
         movl $3072, %ecx\n\
         rep stosl\n\
         movl $__mantle_pvh_pdpt, %eax\n\
         orl $3, %eax\n\
         movl %eax, __mantle_pvh_pml4\n\
         movl $__mantle_pvh_pd, %eax\n\
         orl $3, %eax\n\
         movl %eax, __mantle_pvh_pdpt\n\
         movl $__mantle_pvh_pd, %edi\n\
         movl $0x83, %eax\n\
         movl $512, %ecx\n\
         1:\n\
         movl %eax, 0(%edi)\n\
         movl $0, 4(%edi)\n\
         addl $0x200000, %eax\n\
         addl $8, %edi\n\
         decl %ecx\n\
         jnz 1b\n\
         movl $__mantle_pvh_pml4, %eax\n\
         movl %eax, %cr3\n\
         movl %cr4, %eax\n\
         orl $0x20, %eax\n\
         movl %eax, %cr4\n\
         movl $0xc0000080, %ecx\n\
         rdmsr\n\
         orl $0x100, %eax\n\
         wrmsr\n\
         movl %cr0, %eax\n\
         orl $0x80000001, %eax\n\
         movl %eax, %cr0\n\
         lgdt __mantle_pvh_gdtr\n\
         ljmp $0x08, $__mantle_reset\n\
         .size __mantle_pvh_start, .-__mantle_pvh_start\n\
         .code64",
    );
    writeln!(out, "module asm \"{pvh_asm}\"").unwrap();
}

/// Emits a 256-entry x86_64 IDT and 160-byte (40 B hw frame + 120 B 15-GPR) `iretq`
/// trampolines for `@irq(vector = N)` handlers, plus `__mantle_x86_64_load_idt`.
fn emit_x86_64_idt(out: &mut String, program: &MirProgram) {
    let mut vec_handlers: Vec<(u32, &str)> = Vec::new();
    for func in &program.functions {
        if !func.meta.is_irq {
            continue;
        }
        let slot = func.meta.irq_vector.unwrap_or(32);
        if slot < 256 {
            vec_handlers.push((slot, func.name.as_str()));
        }
    }

    let mut asm = String::from(
        ".section .bss.__mantle_x86_64_idt,\"aw\",@nobits\n\
         .balign 16\n\
         __mantle_x86_64_idt:\n\
         .skip 4096\n\
         __mantle_x86_64_idtr:\n\
         .skip 10\n\
         .section .text.irq,\"ax\",@progbits\n\
         .globl __mantle_x86_64_default_irq\n\
         __mantle_x86_64_default_irq:\n\
         iretq\n",
    );

    for &(slot, handler) in &vec_handlers {
        writeln!(
            asm,
            ".globl __mantle_x86_64_irq_tramp_{slot}\n\
             .balign 16\n\
             __mantle_x86_64_irq_tramp_{slot}:\n\
             pushq %rax\n\
             pushq %rcx\n\
             pushq %rdx\n\
             pushq %rsi\n\
             pushq %rdi\n\
             pushq %r8\n\
             pushq %r9\n\
             pushq %r10\n\
             pushq %r11\n\
             pushq %rbp\n\
             pushq %rbx\n\
             pushq %r12\n\
             pushq %r13\n\
             pushq %r14\n\
             pushq %r15\n\
             call {handler}\n\
             popq %r15\n\
             popq %r14\n\
             popq %r13\n\
             popq %r12\n\
             popq %rbx\n\
             popq %rbp\n\
             popq %r11\n\
             popq %r10\n\
             popq %r9\n\
             popq %r8\n\
             popq %rdi\n\
             popq %rsi\n\
             popq %rdx\n\
             popq %rcx\n\
             popq %rax\n\
             iretq"
        )
        .unwrap();
    }

    asm.push_str(
        ".globl __mantle_x86_64_load_idt\n\
         .balign 16\n\
         __mantle_x86_64_load_idt:\n\
         leaq __mantle_x86_64_idt(%rip), %rdi\n\
         leaq __mantle_x86_64_default_irq(%rip), %rax\n\
         movl $256, %ecx\n\
         1:\n\
         movw %ax, 0(%rdi)\n\
         movw $0x08, 2(%rdi)\n\
         movb $0, 4(%rdi)\n\
         movb $0x8e, 5(%rdi)\n\
         movq %rax, %rdx\n\
         shrq $16, %rdx\n\
         movw %dx, 6(%rdi)\n\
         shrq $16, %rdx\n\
         movl %edx, 8(%rdi)\n\
         movl $0, 12(%rdi)\n\
         addq $16, %rdi\n\
         decl %ecx\n\
         jnz 1b\n",
    );
    for &(slot, _) in &vec_handlers {
        let off = slot * 16;
        writeln!(
            asm,
            "leaq __mantle_x86_64_idt(%rip), %rdi\n\
             addq ${off}, %rdi\n\
             leaq __mantle_x86_64_irq_tramp_{slot}(%rip), %rax\n\
             movw %ax, 0(%rdi)\n\
             movw $0x08, 2(%rdi)\n\
             movb $0, 4(%rdi)\n\
             movb $0x8e, 5(%rdi)\n\
             movq %rax, %rdx\n\
             shrq $16, %rdx\n\
             movw %dx, 6(%rdi)\n\
             shrq $16, %rdx\n\
             movl %edx, 8(%rdi)\n\
             movl $0, 12(%rdi)"
        )
        .unwrap();
    }
    asm.push_str(
        "leaq __mantle_x86_64_idt(%rip), %rax\n\
         leaq __mantle_x86_64_idtr(%rip), %rcx\n\
         movw $4095, 0(%rcx)\n\
         movq %rax, 2(%rcx)\n\
         lidt (%rcx)\n\
         ret",
    );

    let esc = escape_llvm_asm(&asm);
    writeln!(out, "module asm \"{esc}\"").unwrap();
}

/// Emits an aligned 16-entry AArch64 EL1 `VBAR_EL1` vector table (`.text.vectors`, align 2048)
/// and full caller-saved context-save (`x0`..`x18`, `x29`, `x30`) + `eret` trampolines for `@irq`.
fn emit_aarch64_vectors(out: &mut String, program: &MirProgram) {
    // Map AArch64 exception classes (0 = Sync, 1 = IRQ, 2 = FIQ, 3 = SError)
    let mut slots: [Option<&str>; 4] = [None; 4];
    for func in &program.functions {
        if !func.meta.is_irq {
            continue;
        }
        match func.meta.irq_vector {
            Some(1000) => slots[0] = Some(func.name.as_str()),
            Some(1001) => slots[1] = Some(func.name.as_str()),
            Some(1002) => slots[2] = Some(func.name.as_str()),
            Some(1003) => slots[3] = Some(func.name.as_str()),
            None if slots[1].is_none() => {
                slots[1] = Some(func.name.as_str());
            }
            _ => {}
        }
    }

    // Default handler for unwired exception slots
    writeln!(
        out,
        "define dso_local void @__mantle_aarch64_default_irq() #1 section \".text.irq\" {{"
    )
    .unwrap();
    writeln!(out, "entry:").unwrap();
    writeln!(
        out,
        "  call void asm sideeffect \"eret\", \"\"() #2\n  unreachable"
    )
    .unwrap();
    writeln!(out, "}}").unwrap();

    // Context-save + bl <handler> + restore + eret trampolines (208 B 16-byte aligned frame)
    for (idx, handler_opt) in slots.iter().enumerate() {
        let Some(handler) = handler_opt else {
            continue;
        };
        let tramp = format!(
            "sub sp, sp, #208\n\
             stp x0, x1, [sp, #0]\n\
             stp x2, x3, [sp, #16]\n\
             stp x4, x5, [sp, #32]\n\
             stp x6, x7, [sp, #48]\n\
             stp x8, x9, [sp, #64]\n\
             stp x10, x11, [sp, #80]\n\
             stp x12, x13, [sp, #96]\n\
             stp x14, x15, [sp, #112]\n\
             stp x16, x17, [sp, #128]\n\
             stp x18, x29, [sp, #144]\n\
             str x30, [sp, #160]\n\
             bl {handler}\n\
             ldr x30, [sp, #160]\n\
             ldp x18, x29, [sp, #144]\n\
             ldp x16, x17, [sp, #128]\n\
             ldp x14, x15, [sp, #112]\n\
             ldp x12, x13, [sp, #96]\n\
             ldp x10, x11, [sp, #80]\n\
             ldp x8, x9, [sp, #64]\n\
             ldp x6, x7, [sp, #48]\n\
             ldp x4, x5, [sp, #32]\n\
             ldp x2, x3, [sp, #16]\n\
             ldp x0, x1, [sp, #0]\n\
             add sp, sp, #208\n\
             eret"
        );
        let esc = escape_llvm_asm(&tramp);
        writeln!(
            out,
            "define dso_local void @__mantle_aarch64_irq_tramp_{idx}() #1 section \".text.irq\" {{"
        )
        .unwrap();
        writeln!(out, "entry:").unwrap();
        writeln!(
            out,
            "  call void asm sideeffect \"{esc}\", \"\"() #2\n  unreachable"
        )
        .unwrap();
        writeln!(out, "}}").unwrap();
    }

    // 16-entry VBAR_EL1 table (4 groups x 4 vectors, each 128 bytes apart)
    let mut vec_asm = String::new();
    for group in 0..4 {
        for (kind, slot) in slots.iter().enumerate() {
            if group > 0 || kind > 0 {
                vec_asm.push_str(".balign 128\n");
            }
            if (group == 0 || group == 1) && slot.is_some() {
                writeln!(vec_asm, "b __mantle_aarch64_irq_tramp_{kind}").unwrap();
            } else {
                vec_asm.push_str("b __mantle_aarch64_default_irq\n");
            }
        }
    }
    let esc_vec = escape_llvm_asm(vec_asm.trim_end());
    writeln!(
        out,
        "define dso_local void @__mantle_aarch64_vectors() #1 section \".text.vectors\" align 2048 {{"
    )
    .unwrap();
    writeln!(out, "entry:").unwrap();
    writeln!(
        out,
        "  call void asm sideeffect \"{esc_vec}\", \"\"() #2\n  unreachable"
    )
    .unwrap();
    writeln!(out, "}}").unwrap();
}

fn emit_cortex_m_vectors(out: &mut String, program: &MirProgram, reset_sym: &str, test_mode: bool) {
    let mut irq_slots: BTreeMap<u32, &str> = BTreeMap::new();
    let mut max_slot: u32 = 15; // 16 ARM Cortex-M core system exceptions (0..=15)
    for func in &program.functions {
        if let Some(slot) = func.meta.irq_vector {
            irq_slots.insert(slot, func.name.as_str());
            if slot > max_slot {
                max_slot = slot;
            }
        }
    }
    if test_mode {
        // Wire HardFault (3), MemManage (4), BusFault (5), UsageFault (6) to test trap recovery.
        for fault_slot in 3..=6 {
            irq_slots.insert(fault_slot, "__mantle_test_trap");
        }
    }
    let table_len = (max_slot + 1) as usize;
    let mut uses_default = false;
    let mut entries = Vec::with_capacity(table_len);
    entries.push("ptr @__stack_top".to_owned());
    entries.push(format!("ptr @{reset_sym}"));
    for slot in 2..=max_slot {
        if let Some(handler) = irq_slots.get(&slot) {
            entries.push(format!("ptr @{handler}"));
        } else {
            uses_default = true;
            entries.push("ptr @__mantle_default_irq".to_owned());
        }
    }

    if !program.statics.iter().any(|s| s.name == "__stack_top")
        && !program.extern_symbols.iter().any(|s| s == "__stack_top")
    {
        writeln!(out, "@__stack_top = external global [0 x i8]").unwrap();
    }
    if uses_default {
        writeln!(
            out,
            "define dso_local void @__mantle_default_irq() #0 section \".text.irq\" {{"
        )
        .unwrap();
        writeln!(out, "entry:").unwrap();
        writeln!(out, "  br label %loop").unwrap();
        writeln!(out, "loop:").unwrap();
        writeln!(out, "  call void asm sideeffect \"wfi\", \"\"() #3").unwrap();
        writeln!(out, "  br label %loop").unwrap();
        writeln!(out, "}}").unwrap();
    }
    writeln!(
        out,
        "@__mantle_vectors = dso_local constant [{} x ptr] [{}], section \".vectors\", align 4",
        table_len,
        entries.join(", ")
    )
    .unwrap();
}

fn escape_llvm_asm(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for b in s.bytes() {
        match b {
            b'\n' => out.push_str("\\0A"),
            b'"' => out.push_str("\\22"),
            b'\\' => out.push_str("\\5C"),
            0x20..=0x7e => out.push(b as char),
            other => write!(out, "\\{:02X}", other).unwrap(),
        }
    }
    out
}

/// Identifies scalar MIR locals (including immutable parameters, single-def entry-block /
/// dominated locals, `CheckedArith` outputs, and `CriticalEnter` masks) whose address is never
/// taken and whose every read is strictly dominated by its single definition (with `db <= ub`
/// so emission order populates `ssa_vals` before every read).
/// These locals are forwarded directly in LLVM SSA registers without `alloca`/`store`/`load`.
fn compute_ssa_locals(func: &MirFunction, program: &MirProgram) -> Vec<bool> {
    #[derive(Clone, Copy)]
    enum DefSite {
        None,
        Param,
        Stmt(usize, usize),
    }

    let n = func.locals.len();
    let n_bb = func.blocks.len();
    let mut eligible = vec![true; n];
    let mut def_loc = vec![DefSite::None; n];

    for local in &func.locals {
        if is_zst(&local.ty)
            || matches!(
                local.ty,
                Ty::Array { .. } | Ty::Struct(_) | Ty::MaybeUninit(_)
            )
            || matches!(local.ty, Ty::Enum(i) if program.enums[i].is_tagged)
        {
            eligible[local.id.0 as usize] = false;
        }
    }
    if let Some(sret_lid) = func.sret_param
        && eligible[sret_lid.0 as usize]
    {
        def_loc[sret_lid.0 as usize] = DefSite::Param;
    }
    for &(lid, _) in &func.params {
        if eligible[lid.0 as usize] {
            def_loc[lid.0 as usize] = DefSite::Param;
        }
    }

    // Build reachability and single-predecessor domination map in O(B + E).
    let mut pred_count = vec![0u32; n_bb];
    let mut single_pred = vec![None; n_bb];
    let mut reachable_bb = vec![false; n_bb];
    let mut bb0_has_preds = false;
    let mut add_edge = |from: usize, to: usize| {
        if to >= n_bb {
            return;
        }
        if to == 0 {
            bb0_has_preds = true;
        }
        pred_count[to] += 1;
        if pred_count[to] == 1 {
            single_pred[to] = Some(from);
        } else {
            single_pred[to] = None;
        }
    };
    for (bi, bb) in func.blocks.iter().enumerate() {
        match &bb.term {
            Terminator::Goto(t) => add_edge(bi, t.0 as usize),
            Terminator::Branch {
                then_bb, else_bb, ..
            } => {
                add_edge(bi, then_bb.0 as usize);
                add_edge(bi, else_bb.0 as usize);
            }
            Terminator::Switch {
                targets, otherwise, ..
            } => {
                for &(_, t) in targets {
                    add_edge(bi, t.0 as usize);
                }
                add_edge(bi, otherwise.0 as usize);
            }
            Terminator::Return(_) | Terminator::Unreachable => {}
        }
    }
    if n_bb > 0 {
        let mut q = VecDeque::new();
        reachable_bb[0] = true;
        q.push_back(0usize);
        while let Some(bi) = q.pop_front() {
            let mut visit = |to: usize| {
                if to < n_bb && !reachable_bb[to] {
                    reachable_bb[to] = true;
                    q.push_back(to);
                }
            };
            match &func.blocks[bi].term {
                Terminator::Goto(t) => visit(t.0 as usize),
                Terminator::Branch {
                    then_bb, else_bb, ..
                } => {
                    visit(then_bb.0 as usize);
                    visit(else_bb.0 as usize);
                }
                Terminator::Switch {
                    targets, otherwise, ..
                } => {
                    for &(_, t) in targets {
                        visit(t.0 as usize);
                    }
                    visit(otherwise.0 as usize);
                }
                Terminator::Return(_) | Terminator::Unreachable => {}
            }
        }
    }

    let dominates = |db: usize, ub: usize| -> bool {
        if db >= ub || !reachable_bb[ub] {
            return false;
        }
        if db == 0 && !bb0_has_preds {
            return true;
        }
        let mut cur = ub;
        for _ in 0..16 {
            let Some(p) = single_pred[cur] else {
                return false;
            };
            if p == db {
                return true;
            }
            if p >= cur {
                return false;
            }
            cur = p;
        }
        false
    };

    let check_read =
        |idx: usize, bb_idx: usize, stmt_idx: usize, def_loc: &[DefSite], eligible: &mut [bool]| {
            if !eligible[idx] {
                return;
            }
            match def_loc[idx] {
                DefSite::Param => {}
                DefSite::Stmt(db, ds) if db == bb_idx && ds < stmt_idx => {}
                DefSite::Stmt(db, _) if dominates(db, bb_idx) => {}
                _ => eligible[idx] = false,
            }
        };

    let check_op = |op: &Operand,
                    bb_idx: usize,
                    stmt_idx: usize,
                    def_loc: &[DefSite],
                    eligible: &mut [bool]| {
        if let Operand::Local(lid, _) = op {
            check_read(lid.0 as usize, bb_idx, stmt_idx, def_loc, eligible);
        }
    };

    let check_place = |place: &MirPlace,
                       bb_idx: usize,
                       stmt_idx: usize,
                       def_loc: &[DefSite],
                       eligible: &mut [bool]| {
        match &place.base {
            MirPlaceBase::Local(lid) => eligible[lid.0 as usize] = false,
            MirPlaceBase::Ptr(op) => check_op(op, bb_idx, stmt_idx, def_loc, eligible),
            MirPlaceBase::Static(_) => {}
        }
        for proj in &place.projs {
            match proj {
                MirProj::ArrayIndex { index, .. } | MirProj::PtrIndex { index, .. } => {
                    check_op(index, bb_idx, stmt_idx, def_loc, eligible);
                }
                MirProj::Field { .. }
                | MirProj::TaggedTag { .. }
                | MirProj::TaggedPayload { .. } => {}
            }
        }
    };

    let record_def = |idx: usize,
                      bb_idx: usize,
                      stmt_idx: usize,
                      def_loc: &mut [DefSite],
                      eligible: &mut [bool]| {
        if !matches!(def_loc[idx], DefSite::None) {
            eligible[idx] = false;
        } else {
            def_loc[idx] = DefSite::Stmt(bb_idx, stmt_idx);
        }
    };

    for (bb_idx, bb) in func.blocks.iter().enumerate() {
        for (stmt_idx, stmt) in bb.stmts.iter().enumerate() {
            match stmt {
                MirStmt::Assign(dst, rv) => {
                    match rv {
                        Rvalue::Use(op)
                        | Rvalue::Unary { operand: op, .. }
                        | Rvalue::Cast { operand: op, .. }
                        | Rvalue::MmioRead { addr: op, .. }
                        | Rvalue::MmioBitfieldRead { addr: op, .. }
                        | Rvalue::SliceLen(op)
                        | Rvalue::SlicePtr(op)
                        | Rvalue::ShiftOutOfBounds { rhs: op, .. }
                        | Rvalue::BitIntrinsic { operand: op, .. } => {
                            check_op(op, bb_idx, stmt_idx, &def_loc, &mut eligible)
                        }
                        Rvalue::Binary { lhs, rhs, .. }
                        | Rvalue::SignedDivOverflow { lhs, rhs, .. }
                        | Rvalue::RotIntrinsic {
                            value: lhs,
                            shift: rhs,
                            ..
                        }
                        | Rvalue::MakeSlice { ptr: lhs, len: rhs }
                        | Rvalue::PtrAdd {
                            ptr: lhs,
                            index: rhs,
                            ..
                        }
                        | Rvalue::SliceIndex {
                            slice: lhs,
                            index: rhs,
                            ..
                        } => {
                            check_op(lhs, bb_idx, stmt_idx, &def_loc, &mut eligible);
                            check_op(rhs, bb_idx, stmt_idx, &def_loc, &mut eligible);
                        }
                        Rvalue::PlaceRead(p)
                        | Rvalue::AddrOf(p)
                        | Rvalue::AtomicLoad { place: p, .. } => {
                            check_place(p, bb_idx, stmt_idx, &def_loc, &mut eligible);
                        }
                        Rvalue::AtomicRmw { place, value, .. } => {
                            check_place(place, bb_idx, stmt_idx, &def_loc, &mut eligible);
                            check_op(value, bb_idx, stmt_idx, &def_loc, &mut eligible);
                        }
                        Rvalue::AtomicCas {
                            place,
                            expected,
                            new,
                            ..
                        } => {
                            check_place(place, bb_idx, stmt_idx, &def_loc, &mut eligible);
                            check_op(expected, bb_idx, stmt_idx, &def_loc, &mut eligible);
                            check_op(new, bb_idx, stmt_idx, &def_loc, &mut eligible);
                        }
                        Rvalue::Call { args, .. } => {
                            for a in args {
                                check_op(a, bb_idx, stmt_idx, &def_loc, &mut eligible);
                            }
                        }
                        Rvalue::IndirectCall { callee, args, .. } => {
                            check_op(callee, bb_idx, stmt_idx, &def_loc, &mut eligible);
                            for a in args {
                                check_op(a, bb_idx, stmt_idx, &def_loc, &mut eligible);
                            }
                        }
                    }
                    record_def(
                        dst.0 as usize,
                        bb_idx,
                        stmt_idx,
                        &mut def_loc,
                        &mut eligible,
                    );
                }
                MirStmt::CheckedArith {
                    dst,
                    overflow,
                    lhs,
                    rhs,
                    ..
                } => {
                    check_op(lhs, bb_idx, stmt_idx, &def_loc, &mut eligible);
                    check_op(rhs, bb_idx, stmt_idx, &def_loc, &mut eligible);
                    record_def(
                        dst.0 as usize,
                        bb_idx,
                        stmt_idx,
                        &mut def_loc,
                        &mut eligible,
                    );
                    record_def(
                        overflow.0 as usize,
                        bb_idx,
                        stmt_idx,
                        &mut def_loc,
                        &mut eligible,
                    );
                }
                MirStmt::PlaceAssign { place, value } => {
                    check_place(place, bb_idx, stmt_idx, &def_loc, &mut eligible);
                    check_op(value, bb_idx, stmt_idx, &def_loc, &mut eligible);
                }
                MirStmt::MmioWrite { addr, value, .. }
                | MirStmt::MmioBitfieldWriteRw { addr, value, .. }
                | MirStmt::MmioBitfieldWriteW1c { addr, value, .. } => {
                    check_op(addr, bb_idx, stmt_idx, &def_loc, &mut eligible);
                    check_op(value, bb_idx, stmt_idx, &def_loc, &mut eligible);
                }
                MirStmt::AtomicStore { place, value, .. } => {
                    check_place(place, bb_idx, stmt_idx, &def_loc, &mut eligible);
                    check_op(value, bb_idx, stmt_idx, &def_loc, &mut eligible);
                }
                MirStmt::CriticalEnter { saved } => {
                    record_def(
                        saved.0 as usize,
                        bb_idx,
                        stmt_idx,
                        &mut def_loc,
                        &mut eligible,
                    );
                }
                MirStmt::CriticalExit { saved } => {
                    check_read(saved.0 as usize, bb_idx, stmt_idx, &def_loc, &mut eligible);
                }
                MirStmt::CallVoid { args, .. } => {
                    for a in args {
                        check_op(a, bb_idx, stmt_idx, &def_loc, &mut eligible);
                    }
                }
                MirStmt::CallSret { dst, args, .. } => {
                    check_place(dst, bb_idx, stmt_idx, &def_loc, &mut eligible);
                    for a in args {
                        check_op(a, bb_idx, stmt_idx, &def_loc, &mut eligible);
                    }
                }
                MirStmt::IndirectCallVoid { callee, args } => {
                    check_op(callee, bb_idx, stmt_idx, &def_loc, &mut eligible);
                    for a in args {
                        check_op(a, bb_idx, stmt_idx, &def_loc, &mut eligible);
                    }
                }
                MirStmt::Asm(asm) => {
                    for o in &asm.outputs {
                        check_place(&o.place, bb_idx, stmt_idx, &def_loc, &mut eligible);
                        if let Some(tied) = &o.tied_input {
                            check_op(tied, bb_idx, stmt_idx, &def_loc, &mut eligible);
                        }
                    }
                    for inp in &asm.inputs {
                        if let MirAsmInput::Reg(op, _) = inp {
                            check_op(op, bb_idx, stmt_idx, &def_loc, &mut eligible);
                        }
                    }
                }
                MirStmt::Trap | MirStmt::AssertFail { .. } | MirStmt::Barrier(_) => {}
                MirStmt::CacheOp { addr, len, .. } => {
                    check_op(addr, bb_idx, stmt_idx, &def_loc, &mut eligible);
                    check_op(len, bb_idx, stmt_idx, &def_loc, &mut eligible);
                }
                MirStmt::TlbInvalidateAddr(vaddr) => {
                    check_op(vaddr, bb_idx, stmt_idx, &def_loc, &mut eligible);
                }
            }
        }

        let term_idx = bb.stmts.len();
        match &bb.term {
            Terminator::Branch { cond, .. } | Terminator::Switch { value: cond, .. } => {
                check_op(cond, bb_idx, term_idx, &def_loc, &mut eligible);
            }
            Terminator::Return(Some(op)) => {
                check_op(op, bb_idx, term_idx, &def_loc, &mut eligible);
            }
            Terminator::Goto(_) | Terminator::Return(None) | Terminator::Unreachable => {}
        }
    }

    eligible
        .into_iter()
        .zip(def_loc)
        .map(|(ok, d)| ok && !matches!(d, DefSite::None))
        .collect()
}

fn scalar_unsigned_bits(ty: &Ty, ptr_bits: u8) -> Option<u32> {
    match ty {
        Ty::U8 | Ty::Atomic(AtomicKind::U8) => Some(8),
        Ty::U16 | Ty::Atomic(AtomicKind::U16) => Some(16),
        Ty::U32 | Ty::Atomic(AtomicKind::U32) => Some(32),
        Ty::U64 | Ty::Atomic(AtomicKind::U64) => Some(64),
        Ty::Usize | Ty::Atomic(AtomicKind::Usize) => Some(ptr_bits as u32),
        _ => None,
    }
}

fn unsigned_mask(bits: u32) -> u128 {
    if bits >= 128 {
        u128::MAX
    } else {
        (1u128 << bits) - 1
    }
}

/// Computes conservative per-local unsigned upper bounds in `func` via monotonic downward
/// refinement from `None` (unknown). Guaranteed sound even across arbitrary loops and branches.
fn compute_fn_local_upper_bounds(func: &MirFunction, ptr_bits: u8) -> Vec<Option<u128>> {
    enum LocalDef<'a> {
        Rvalue(&'a Rvalue),
        Operand(&'a Operand),
    }

    let n = func.locals.len();
    let mut disqualified = vec![false; n];
    let mut defs: Vec<Vec<LocalDef<'_>>> = (0..n).map(|_| Vec::new()).collect();

    for (idx, loc) in func.locals.iter().enumerate() {
        if scalar_unsigned_bits(&loc.ty, ptr_bits).is_none() {
            disqualified[idx] = true;
        }
    }
    if let Some(sret_lid) = func.sret_param {
        disqualified[sret_lid.0 as usize] = true;
    }
    for &(lid, _) in &func.params {
        disqualified[lid.0 as usize] = true;
    }

    for bb in &func.blocks {
        for stmt in &bb.stmts {
            match stmt {
                MirStmt::Assign(dst, rv) => {
                    if let Rvalue::AddrOf(p) = rv
                        && let MirPlaceBase::Local(lid) = p.base
                    {
                        disqualified[lid.0 as usize] = true;
                    }
                    if !disqualified[dst.0 as usize] {
                        defs[dst.0 as usize].push(LocalDef::Rvalue(rv));
                    }
                }
                MirStmt::PlaceAssign { place, value } => {
                    if let MirPlaceBase::Local(lid) = place.base {
                        if place.projs.is_empty() && !disqualified[lid.0 as usize] {
                            defs[lid.0 as usize].push(LocalDef::Operand(value));
                        } else {
                            disqualified[lid.0 as usize] = true;
                        }
                    }
                }
                MirStmt::CheckedArith { dst, overflow, .. } => {
                    disqualified[dst.0 as usize] = true;
                    disqualified[overflow.0 as usize] = true;
                }
                MirStmt::CriticalEnter { saved } => {
                    disqualified[saved.0 as usize] = true;
                }
                MirStmt::Asm(asm) => {
                    for o in &asm.outputs {
                        if let MirPlaceBase::Local(lid) = o.place.base {
                            disqualified[lid.0 as usize] = true;
                        }
                    }
                }
                MirStmt::AtomicStore { place, .. } => {
                    if let MirPlaceBase::Local(lid) = place.base {
                        disqualified[lid.0 as usize] = true;
                    }
                }
                MirStmt::CallSret { dst, .. } => {
                    if let MirPlaceBase::Local(lid) = dst.base {
                        disqualified[lid.0 as usize] = true;
                    }
                }
                MirStmt::MmioWrite { .. }
                | MirStmt::MmioBitfieldWriteRw { .. }
                | MirStmt::MmioBitfieldWriteW1c { .. }
                | MirStmt::Trap
                | MirStmt::AssertFail { .. }
                | MirStmt::CriticalExit { .. }
                | MirStmt::Barrier(_)
                | MirStmt::CacheOp { .. }
                | MirStmt::TlbInvalidateAddr(_)
                | MirStmt::CallVoid { .. }
                | MirStmt::IndirectCallVoid { .. } => {}
            }
            if let MirStmt::Assign(
                _,
                Rvalue::AtomicRmw { place, .. } | Rvalue::AtomicCas { place, .. },
            ) = stmt
                && let MirPlaceBase::Local(lid) = place.base
            {
                disqualified[lid.0 as usize] = true;
            }
        }
    }

    let op_upper = |op: &Operand, bounds: &[Option<u128>]| -> Option<u128> {
        match op {
            Operand::IntConst(v, ty) => {
                let bits = scalar_unsigned_bits(ty, ptr_bits)?;
                Some(*v & unsigned_mask(bits))
            }
            Operand::BoolConst(b) => Some(u128::from(*b)),
            Operand::Local(lid, _) => bounds[lid.0 as usize],
            _ => None,
        }
    };

    let rv_upper = |rv: &Rvalue, res_ty: &Ty, bounds: &[Option<u128>]| -> Option<u128> {
        let bits = scalar_unsigned_bits(res_ty, ptr_bits)?;
        let ty_max = unsigned_mask(bits);
        match rv {
            Rvalue::Use(op) => op_upper(op, bounds).map(|m| m.min(ty_max)),
            Rvalue::PlaceRead(place) if place.projs.is_empty() && !place.volatile => {
                if let MirPlaceBase::Local(lid) = place.base {
                    bounds[lid.0 as usize].map(|m| m.min(ty_max))
                } else {
                    None
                }
            }
            Rvalue::Binary { op, lhs, rhs, .. } => match op {
                BinaryOp::BitAnd => match (op_upper(lhs, bounds), op_upper(rhs, bounds)) {
                    (Some(a), Some(b)) => Some(a.min(b).min(ty_max)),
                    (Some(a), None) => Some(a.min(ty_max)),
                    (None, Some(b)) => Some(b.min(ty_max)),
                    (None, None) => None,
                },
                BinaryOp::Rem if !lhs.ty().is_signed() => {
                    if let Operand::IntConst(k, _) = rhs {
                        let kv = *k & ty_max;
                        if kv > 0 {
                            let b = kv - 1;
                            return Some(op_upper(lhs, bounds).map_or(b, |a| a.min(b)));
                        }
                    }
                    None
                }
                BinaryOp::Shr if !lhs.ty().is_signed() => {
                    if let Operand::IntConst(s, _) = rhs
                        && *s < bits as u128
                    {
                        let base = op_upper(lhs, bounds).unwrap_or(ty_max).min(ty_max);
                        return Some(base >> (*s as u32));
                    }
                    None
                }
                _ => None,
            },
            Rvalue::Cast { operand, from, to } => {
                if *from == Ty::Bool && scalar_unsigned_bits(to, ptr_bits).is_some() {
                    return Some(1);
                }
                if let (Some(fb), Some(tb)) = (
                    scalar_unsigned_bits(from, ptr_bits),
                    scalar_unsigned_bits(to, ptr_bits),
                ) {
                    let from_max = unsigned_mask(fb);
                    let to_max = unsigned_mask(tb);
                    let m = op_upper(operand, bounds).unwrap_or(from_max);
                    return Some(m.min(to_max));
                }
                None
            }
            _ => None,
        }
    };

    let mut bounds: Vec<Option<u128>> = vec![None; n];
    for _ in 0..8 {
        let mut changed = false;
        for lid in 0..n {
            if disqualified[lid] || defs[lid].is_empty() {
                continue;
            }
            let res_ty = &func.locals[lid].ty;
            let mut merged: Option<u128> = Some(0);
            for d in &defs[lid] {
                let cur = match d {
                    LocalDef::Rvalue(rv) => rv_upper(rv, res_ty, &bounds),
                    LocalDef::Operand(op) => op_upper(op, &bounds),
                };
                match (merged, cur) {
                    (Some(a), Some(b)) => merged = Some(a.max(b)),
                    _ => {
                        merged = None;
                        break;
                    }
                }
            }
            if merged != bounds[lid] {
                bounds[lid] = merged;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    bounds
}

/// Whole-program closed-world static value-range analysis.
/// Returns `static_id -> (llvm_int_ty, exclusive_upper_bound)` whenever a non-escaped unsigned
/// scalar/atomic static's initializer and every write in the program are provably in `[0, upper)`.
fn compute_static_ranges(
    program: &MirProgram,
    emit_func_mask: &[bool],
    asm_referenced_syms: &HashSet<String>,
    ptr_bits: u8,
) -> HashMap<usize, (String, u128)> {
    let n_statics = program.statics.len();
    let mut max_vals: Vec<Option<u128>> = vec![None; n_statics];
    let mut bits_per_static: Vec<Option<u32>> = vec![None; n_statics];

    for (sid, st) in program.statics.iter().enumerate() {
        if st.is_extern || st.section.is_some() || asm_referenced_syms.contains(&st.name) {
            continue;
        }
        let Some(bits) = scalar_unsigned_bits(&st.ty, ptr_bits) else {
            continue;
        };
        let mask = unsigned_mask(bits);
        let init_val = match &st.init {
            None | Some(MirConst::Zero) => Some(0u128),
            Some(MirConst::Int(v, _)) => Some(*v & mask),
            _ => None,
        };
        if let Some(iv) = init_val {
            max_vals[sid] = Some(iv);
            bits_per_static[sid] = Some(bits);
        }
    }

    let op_bound = |op: &Operand, local_bounds: &[Option<u128>]| -> Option<u128> {
        match op {
            Operand::IntConst(v, ty) => {
                let bits = scalar_unsigned_bits(ty, ptr_bits)?;
                Some(*v & unsigned_mask(bits))
            }
            Operand::BoolConst(b) => Some(u128::from(*b)),
            Operand::Local(lid, _) => local_bounds[lid.0 as usize],
            _ => None,
        }
    };

    for (f_idx, func) in program.functions.iter().enumerate() {
        if !emit_func_mask[f_idx] {
            continue;
        }
        let local_bounds = compute_fn_local_upper_bounds(func, ptr_bits);
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                match stmt {
                    MirStmt::Assign(_, rv) => match rv {
                        Rvalue::AddrOf(p) => {
                            if let MirPlaceBase::Static(sid) = p.base {
                                max_vals[sid] = None;
                            }
                        }
                        Rvalue::AtomicRmw {
                            place, op, value, ..
                        } => {
                            if let MirPlaceBase::Static(sid) = place.base {
                                if !place.projs.is_empty() {
                                    max_vals[sid] = None;
                                } else if let Some(cur) = max_vals[sid] {
                                    match op {
                                        AtomicMethod::Swap => {
                                            if let Some(vb) = op_bound(value, &local_bounds) {
                                                max_vals[sid] = Some(cur.max(vb));
                                            } else {
                                                max_vals[sid] = None;
                                            }
                                        }
                                        AtomicMethod::And => {
                                            // Bitwise AND cannot exceed `cur` for unsigned ints.
                                        }
                                        _ => max_vals[sid] = None,
                                    }
                                }
                            }
                        }
                        Rvalue::AtomicCas { place, new, .. } => {
                            if let MirPlaceBase::Static(sid) = place.base {
                                if !place.projs.is_empty() {
                                    max_vals[sid] = None;
                                } else if let Some(cur) = max_vals[sid] {
                                    if let Some(vb) = op_bound(new, &local_bounds) {
                                        max_vals[sid] = Some(cur.max(vb));
                                    } else {
                                        max_vals[sid] = None;
                                    }
                                }
                            }
                        }
                        _ => {}
                    },
                    MirStmt::PlaceAssign { place, value } => {
                        if let MirPlaceBase::Static(sid) = place.base {
                            if !place.projs.is_empty() {
                                max_vals[sid] = None;
                            } else if let Some(cur) = max_vals[sid] {
                                if let Some(vb) = op_bound(value, &local_bounds) {
                                    max_vals[sid] = Some(cur.max(vb));
                                } else {
                                    max_vals[sid] = None;
                                }
                            }
                        }
                    }
                    MirStmt::AtomicStore { place, value, .. } => {
                        if let MirPlaceBase::Static(sid) = place.base {
                            if !place.projs.is_empty() {
                                max_vals[sid] = None;
                            } else if let Some(cur) = max_vals[sid] {
                                if let Some(vb) = op_bound(value, &local_bounds) {
                                    max_vals[sid] = Some(cur.max(vb));
                                } else {
                                    max_vals[sid] = None;
                                }
                            }
                        }
                    }
                    MirStmt::CallSret { dst, .. } => {
                        if let MirPlaceBase::Static(sid) = dst.base {
                            max_vals[sid] = None;
                        }
                    }
                    MirStmt::Asm(asm) => {
                        for o in &asm.outputs {
                            if let MirPlaceBase::Static(sid) = o.place.base {
                                max_vals[sid] = None;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    let mut out = HashMap::new();
    for sid in 0..n_statics {
        if let (Some(max_v), Some(bits)) = (max_vals[sid], bits_per_static[sid]) {
            let signed_max = (1u128 << (bits - 1)) - 1;
            if let Some(upper) = max_v.checked_add(1)
                && upper > 0
                && upper <= signed_max
            {
                let lt = format!("i{bits}");
                out.insert(sid, (lt, upper));
            }
        }
    }
    out
}

fn stmt_uses_float(stmt: &MirStmt, func: &MirFunction) -> bool {
    match stmt {
        MirStmt::Assign(dst, rv) => {
            if func.locals[dst.0 as usize].ty.is_float() {
                return true;
            }
            match rv {
                Rvalue::Use(op) | Rvalue::Unary { operand: op, .. } => op.ty().is_float(),
                Rvalue::Binary { lhs, rhs, ty, .. } => {
                    lhs.ty().is_float() || rhs.ty().is_float() || ty.is_float()
                }
                Rvalue::Cast { from, to, .. } => from.is_float() || to.is_float(),
                Rvalue::PlaceRead(p) => p.ty.is_float(),
                Rvalue::Call { args, ret_ty, .. } | Rvalue::IndirectCall { args, ret_ty, .. } => {
                    ret_ty.is_float() || args.iter().any(|a| a.ty().is_float())
                }
                _ => false,
            }
        }
        MirStmt::PlaceAssign { place, value } => place.ty.is_float() || value.ty().is_float(),
        MirStmt::CallVoid { args, .. } | MirStmt::IndirectCallVoid { args, .. } => {
            args.iter().any(|a| a.ty().is_float())
        }
        MirStmt::CallSret { args, ret_ty, .. } => {
            ret_ty.is_float() || args.iter().any(|a| a.ty().is_float())
        }
        _ => false,
    }
}

/// Computes the set of function names that may transitively modify RISC-V `mstatus`
/// (via inline `asm`, `extern fn`, or FP instructions when hardware FPU is enabled).
fn compute_fn_may_modify_status_csr(program: &MirProgram) -> HashSet<String> {
    let extern_names: HashSet<&str> = program.extern_fns.iter().map(|e| e.name.as_str()).collect();
    let mut dirty: HashSet<String> = HashSet::new();
    let mut calls: HashMap<&str, Vec<&str>> = HashMap::new();

    for f in &program.functions {
        let mut f_dirty = false;
        let mut callees: Vec<&str> = Vec::new();
        for bb in &f.blocks {
            for stmt in &bb.stmts {
                match stmt {
                    MirStmt::Asm(_)
                    | MirStmt::IndirectCallVoid { .. }
                    | MirStmt::Assign(_, Rvalue::IndirectCall { .. }) => f_dirty = true,
                    MirStmt::CallVoid { callee, .. } | MirStmt::CallSret { callee, .. } => {
                        if extern_names.contains(callee.as_str()) {
                            f_dirty = true;
                        } else {
                            callees.push(callee.as_str());
                        }
                    }
                    MirStmt::Assign(_, Rvalue::Call { callee, .. }) => {
                        if extern_names.contains(callee.as_str()) {
                            f_dirty = true;
                        } else {
                            callees.push(callee.as_str());
                        }
                    }
                    _ => {}
                }
                if program.has_fpu && stmt_uses_float(stmt, f) {
                    f_dirty = true;
                }
            }
        }
        if f_dirty {
            dirty.insert(f.name.clone());
        }
        calls.insert(f.name.as_str(), callees);
    }

    loop {
        let mut changed = false;
        for f in &program.functions {
            if dirty.contains(&f.name) {
                continue;
            }
            if let Some(callees) = calls.get(f.name.as_str())
                && callees.iter().any(|&c| dirty.contains(c))
            {
                dirty.insert(f.name.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    dirty
}

/// Identifies `CriticalEnter { saved }` regions on RISC-V where `mstatus` is provably immutable
/// inside the critical block (no FPU ops, no inline `asm`, no `extern fn`, and no calls to
/// functions that may modify `mstatus`), allowing single-instruction `csrw mstatus, $0` on exit.
fn compute_safe_csrw_locals(
    program: &MirProgram,
    func: &MirFunction,
    fn_may_modify_mstatus: &HashSet<String>,
) -> HashSet<LocalId> {
    let extern_names: HashSet<&str> = program.extern_fns.iter().map(|e| e.name.as_str()).collect();
    let mut safe_locals = HashSet::new();

    for (enter_bb_idx, bb) in func.blocks.iter().enumerate() {
        for (enter_stmt_idx, stmt) in bb.stmts.iter().enumerate() {
            let MirStmt::CriticalEnter { saved } = stmt else {
                continue;
            };
            let mut safe = true;
            let mut visited_bbs: HashSet<usize> = HashSet::new();
            let mut worklist: Vec<(usize, usize)> = vec![(enter_bb_idx, enter_stmt_idx + 1)];

            while let Some((b_idx, start_s)) = worklist.pop() {
                if start_s == 0 && !visited_bbs.insert(b_idx) {
                    continue;
                }
                let cur_bb = &func.blocks[b_idx];
                let mut exited = false;
                for s in &cur_bb.stmts[start_s..] {
                    match s {
                        MirStmt::CriticalExit { saved: s_id } if s_id == saved => {
                            exited = true;
                            break;
                        }
                        MirStmt::Asm(_)
                        | MirStmt::IndirectCallVoid { .. }
                        | MirStmt::Assign(_, Rvalue::IndirectCall { .. }) => {
                            safe = false;
                            break;
                        }
                        MirStmt::CallVoid { callee, .. }
                        | MirStmt::CallSret { callee, .. }
                        | MirStmt::Assign(_, Rvalue::Call { callee, .. })
                            if extern_names.contains(callee.as_str())
                                || fn_may_modify_mstatus.contains(callee) =>
                        {
                            safe = false;
                            break;
                        }
                        _ => {}
                    }
                    if program.has_fpu && stmt_uses_float(s, func) {
                        safe = false;
                        break;
                    }
                }
                if !safe {
                    break;
                }
                if exited {
                    continue;
                }
                match &cur_bb.term {
                    Terminator::Goto(t) => worklist.push((t.0 as usize, 0)),
                    Terminator::Branch {
                        then_bb, else_bb, ..
                    } => {
                        worklist.push((then_bb.0 as usize, 0));
                        worklist.push((else_bb.0 as usize, 0));
                    }
                    Terminator::Switch {
                        targets, otherwise, ..
                    } => {
                        for &(_, t) in targets {
                            worklist.push((t.0 as usize, 0));
                        }
                        worklist.push((otherwise.0 as usize, 0));
                    }
                    Terminator::Return(_) | Terminator::Unreachable => {}
                }
            }

            if safe {
                safe_locals.insert(*saved);
            }
        }
    }
    safe_locals
}
