use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use crate::layout::BoardProfile;
use crate::mir::{MirProgram, MirStmt, Rvalue};

const BANNED_RUNTIME_SYMBOLS: &[&str] = &[
    "memcpy",
    "memset",
    "memmove",
    "memcmp",
    "bcmp",
    "__muldi3",
    "__divdi3",
    "__udivdi3",
    "__moddi3",
    "__umoddi3",
    "__addsf3",
    "__adddf3",
    "__mulsf3",
    "__muldf3",
    "__aeabi_memcpy",
    "__aeabi_memcpy4",
    "__aeabi_memcpy8",
    "__aeabi_memset",
    "__aeabi_memset4",
    "__aeabi_memset8",
    "__aeabi_memclr",
    "__aeabi_memclr4",
    "__aeabi_memclr8",
    "__aeabi_memmove",
    "__aeabi_memmove4",
    "__aeabi_memmove8",
    "__aeabi_idiv",
    "__aeabi_uidiv",
    "__aeabi_idivmod",
    "__aeabi_uidivmod",
    "__aeabi_ldivmod",
    "__aeabi_uldivmod",
    "__aeabi_lmul",
    "__atomic_load_1",
    "__atomic_load_2",
    "__atomic_load_4",
    "__atomic_load_8",
    "__atomic_store_1",
    "__atomic_store_2",
    "__atomic_store_4",
    "__atomic_store_8",
    "__atomic_fetch_add_8",
    "__atomic_compare_exchange_8",
];

#[derive(Debug, Clone)]
pub struct IrqStackLayer {
    pub priority: u32,
    pub hw_frame_bytes: u64,
    pub call_bytes: u64,
    pub total_bytes: u64,
    pub chain: Vec<(String, u64)>,
}

#[derive(Debug, Clone)]
pub enum StackUsage {
    Bounded {
        max_bytes: u64,
        main_bytes: u64,
        budget_bytes: u64,
        chain: Vec<(String, u64)>,
        irq_layers: Vec<IrqStackLayer>,
    },
    Unbounded {
        cycle: Vec<String>,
    },
}

#[derive(Debug, Clone)]
pub struct ElfSectionInfo {
    pub name: String,
    pub vaddr: u64,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct TaskStackReport {
    pub name: String,
    pub budget_bytes: u64,
    pub task_bytes: u64,
    pub total_bytes: u64,
    pub chain: Vec<(String, u64)>,
    pub bounded: bool,
}

#[derive(Debug, Clone)]
pub struct ElfAuditReport {
    pub entry_addr: u64,
    pub text_bytes: u64,
    pub rodata_bytes: u64,
    pub data_bytes: u64,
    pub bss_bytes: u64,
    pub sections: Vec<ElfSectionInfo>,
    pub frame_sizes: HashMap<String, u64>,
    pub call_graph: HashMap<String, Vec<String>>,
    pub stack: StackUsage,
    pub task_stacks: Vec<TaskStackReport>,
}

/// Audits a linked ELF32 or ELF64 little-endian binary for:
/// 1. Zero undefined external symbols and zero banned hidden runtime calls.
/// 2. Exact preemptive worst-case stack depth via `.stack_sizes` + MIR call graph against `stack_budget`.
pub fn audit_elf64(
    data: &[u8],
    mir: &MirProgram,
    stack_budget: u64,
    irq_hw_frame_bytes: u64,
) -> Result<ElfAuditReport, String> {
    if data.len() < 52 || &data[0..4] != b"\x7fELF" {
        return Err("post-link audit failed: output is not a valid ELF file".into());
    }
    if data[5] != 1 {
        return Err("post-link audit failed: expected little-endian ELF".into());
    }
    let is_64 = match data[4] {
        2 => {
            if data.len() < 64 {
                return Err("post-link audit failed: truncated ELF64 header".into());
            }
            true
        }
        1 => false,
        other => {
            return Err(format!(
                "post-link audit failed: unsupported ELF class {other}"
            ));
        }
    };

    let (entry_addr, e_shoff, e_shentsize, e_shnum, e_shstrndx) = if is_64 {
        (
            read_u64(data, 24),
            read_u64(data, 40) as usize,
            read_u16(data, 58) as usize,
            read_u16(data, 60) as usize,
            read_u16(data, 62) as usize,
        )
    } else {
        (
            read_u32(data, 24) as u64,
            read_u32(data, 32) as usize,
            read_u16(data, 46) as usize,
            read_u16(data, 48) as usize,
            read_u16(data, 50) as usize,
        )
    };

    let min_sh = if is_64 { 64 } else { 40 };
    let sh_slice = |idx: usize| -> Option<&[u8]> {
        if e_shoff == 0 || e_shentsize < min_sh || idx >= e_shnum {
            return None;
        }
        let off = e_shoff.checked_add(idx.checked_mul(e_shentsize)?)?;
        data.get(off..off + e_shentsize)
    };

    let sh_off_size = |sh: &[u8]| -> (usize, u64) {
        if is_64 {
            (read_u64(sh, 24) as usize, read_u64(sh, 32))
        } else {
            (read_u32(sh, 16) as usize, read_u32(sh, 20) as u64)
        }
    };

    let shstrtab: &[u8] = sh_slice(e_shstrndx)
        .and_then(|sh| {
            let (off, size) = sh_off_size(sh);
            data.get(off..off + size as usize)
        })
        .unwrap_or(&[]);

    let section_name = |sh: &[u8]| -> String {
        let name_off = read_u32(sh, 0) as usize;
        cstr_at(shstrtab, name_off)
    };

    let mut addr_to_func: HashMap<u64, String> = HashMap::new();
    let mut stack_sizes_raw: Option<&[u8]> = None;
    let mut text_bytes = 0u64;
    let mut rodata_bytes = 0u64;
    let mut data_bytes = 0u64;
    let mut bss_bytes = 0u64;
    let mut sections: Vec<ElfSectionInfo> = Vec::new();

    for idx in 0..e_shnum {
        let Some(sh) = sh_slice(idx) else {
            break;
        };
        let name = section_name(sh);
        let sh_type = read_u32(sh, 4);
        let (sh_flags, sh_addr) = if is_64 {
            (read_u64(sh, 8), read_u64(sh, 16))
        } else {
            (read_u32(sh, 8) as u64, read_u32(sh, 12) as u64)
        };
        let (sh_off, sh_size) = sh_off_size(sh);

        // SHF_ALLOC == 0x2
        if (sh_flags & 0x2) != 0 && !name.is_empty() && sh_size > 0 {
            sections.push(ElfSectionInfo {
                name: name.clone(),
                vaddr: sh_addr,
                size: sh_size,
            });
        }

        if name == ".text" {
            text_bytes = sh_size;
        } else if name == ".rodata" {
            rodata_bytes = sh_size;
        } else if name == ".data" {
            data_bytes = sh_size;
        } else if name == ".bss" {
            bss_bytes = sh_size;
        } else if name == ".stack_sizes" {
            stack_sizes_raw = data.get(sh_off..sh_off + sh_size as usize);
        }

        // SHT_SYMTAB == 2
        if sh_type == 2 {
            let (strtab_idx, entsize) = if is_64 {
                (read_u32(sh, 40) as usize, read_u64(sh, 56) as usize)
            } else {
                (read_u32(sh, 24) as usize, read_u32(sh, 36) as usize)
            };
            let min_sym = if is_64 { 24 } else { 16 };
            if entsize < min_sym {
                continue;
            }
            let Some(str_sh) = sh_slice(strtab_idx) else {
                continue;
            };
            let (str_off, str_size) = sh_off_size(str_sh);
            let Some(strtab) = data.get(str_off..str_off + str_size as usize) else {
                continue;
            };

            let count = (sh_size as usize) / entsize;
            for s in 0..count {
                let entry_off = sh_off + s * entsize;
                let Some(sym) = data.get(entry_off..entry_off + entsize) else {
                    break;
                };
                let (st_name, st_info, st_shndx, st_value) = if is_64 {
                    (
                        read_u32(sym, 0) as usize,
                        sym[4],
                        read_u16(sym, 6),
                        read_u64(sym, 8),
                    )
                } else {
                    (
                        read_u32(sym, 0) as usize,
                        sym[12],
                        read_u16(sym, 14),
                        read_u32(sym, 4) as u64,
                    )
                };
                if st_name == 0 || st_name >= strtab.len() {
                    continue;
                }
                let sym_name = cstr_at(strtab, st_name);

                if st_shndx == 0 && !sym_name.is_empty() {
                    return Err(format!(
                        "post-link audit failed: undefined external symbol '{sym_name}'"
                    ));
                }
                if BANNED_RUNTIME_SYMBOLS.contains(&sym_name.as_str()) {
                    return Err(format!(
                        "post-link audit failed: hidden runtime helper '{sym_name}' found in ELF"
                    ));
                }
                // STT_FUNC == 2; clear Thumb LSB bit 0 on ARM when matching .stack_sizes
                if (st_info & 0x0f) == 2 && st_shndx != 0 && !sym_name.is_empty() {
                    addr_to_func.insert(st_value, sym_name.clone());
                    if !is_64 && (st_value & 1) == 1 {
                        addr_to_func.insert(st_value & !1, sym_name);
                    }
                }
            }
        }
    }

    let mut frame_sizes: HashMap<String, u64> = HashMap::new();
    let addr_bytes = if is_64 { 8 } else { 4 };
    if let Some(raw) = stack_sizes_raw {
        let mut cursor = 0usize;
        while cursor + addr_bytes <= raw.len() {
            let fn_addr = if is_64 {
                read_u64(raw, cursor)
            } else {
                read_u32(raw, cursor) as u64
            };
            cursor += addr_bytes;
            let Some((frame_sz, next)) = read_uleb128(raw, cursor) else {
                break;
            };
            cursor = next;
            if let Some(fn_name) = addr_to_func.get(&fn_addr) {
                frame_sizes.insert(fn_name.clone(), frame_sz);
            }
        }
    }

    let StackAuditResult {
        stack,
        call_graph,
        task_stacks,
    } = compute_stack_usage(mir, &frame_sizes, stack_budget, irq_hw_frame_bytes)?;

    Ok(ElfAuditReport {
        entry_addr,
        text_bytes,
        rodata_bytes,
        data_bytes,
        bss_bytes,
        sections,
        frame_sizes,
        call_graph,
        stack,
        task_stacks,
    })
}

/// Reads per-function `.stack_sizes` frame bytes from a linked ELF32/ELF64 binary (for LSP inlay hints).
pub fn read_elf_frame_sizes(data: &[u8]) -> Option<HashMap<String, u64>> {
    if data.len() < 52 || &data[0..4] != b"\x7fELF" || data[5] != 1 {
        return None;
    }
    let is_64 = match data[4] {
        2 if data.len() >= 64 => true,
        1 => false,
        _ => return None,
    };
    let (shoff, shentsize, shnum, shstrndx) = if is_64 {
        (
            read_u64(data, 40) as usize,
            read_u16(data, 58) as usize,
            read_u16(data, 60) as usize,
            read_u16(data, 62) as usize,
        )
    } else {
        (
            read_u32(data, 32) as usize,
            read_u16(data, 46) as usize,
            read_u16(data, 48) as usize,
            read_u16(data, 50) as usize,
        )
    };
    if shnum == 0 || shentsize < 40 || shstrndx >= shnum {
        return None;
    }
    let sh_entry = |i: usize| -> Option<&[u8]> {
        let off = shoff.checked_add(i.checked_mul(shentsize)?)?;
        data.get(off..off + shentsize)
    };
    let shstr_hdr = sh_entry(shstrndx)?;
    let (shstr_off, shstr_size) = if is_64 {
        (
            read_u64(shstr_hdr, 24) as usize,
            read_u64(shstr_hdr, 32) as usize,
        )
    } else {
        (
            read_u32(shstr_hdr, 16) as usize,
            read_u32(shstr_hdr, 20) as usize,
        )
    };
    let shstrtab = data.get(shstr_off..shstr_off.checked_add(shstr_size)?)?;

    let mut addr_to_func: HashMap<u64, String> = HashMap::new();
    let mut stack_sizes_raw: Option<&[u8]> = None;

    for i in 0..shnum {
        let sh = sh_entry(i)?;
        let name = cstr_at(shstrtab, read_u32(sh, 0) as usize);
        let sh_type = read_u32(sh, 4);
        let (sh_off, sh_size) = if is_64 {
            (read_u64(sh, 24) as usize, read_u64(sh, 32) as usize)
        } else {
            (read_u32(sh, 16) as usize, read_u32(sh, 20) as usize)
        };
        if name == ".stack_sizes" {
            stack_sizes_raw = data.get(sh_off..sh_off.checked_add(sh_size)?);
        }
        if sh_type == 2 {
            let (strtab_idx, entsize) = if is_64 {
                (
                    read_u32(sh, 40) as usize,
                    (read_u64(sh, 56) as usize).max(24),
                )
            } else {
                (
                    read_u32(sh, 24) as usize,
                    (read_u32(sh, 36) as usize).max(16),
                )
            };
            let str_sh = sh_entry(strtab_idx)?;
            let (str_off, str_size) = if is_64 {
                (read_u64(str_sh, 24) as usize, read_u64(str_sh, 32) as usize)
            } else {
                (read_u32(str_sh, 16) as usize, read_u32(str_sh, 20) as usize)
            };
            let strtab = data.get(str_off..str_off.checked_add(str_size)?)?;
            let symtab = data.get(sh_off..sh_off.checked_add(sh_size)?)?;
            for sym in symtab.chunks_exact(entsize) {
                let (st_name, st_info, st_shndx, st_value) = if is_64 {
                    (
                        read_u32(sym, 0) as usize,
                        sym[4],
                        read_u16(sym, 6),
                        read_u64(sym, 8),
                    )
                } else {
                    (
                        read_u32(sym, 0) as usize,
                        sym[12],
                        read_u16(sym, 14),
                        read_u32(sym, 4) as u64,
                    )
                };
                let sym_name = cstr_at(strtab, st_name);
                if (st_info & 0x0f) == 2 && st_shndx != 0 && !sym_name.is_empty() {
                    addr_to_func.insert(st_value, sym_name.clone());
                    if !is_64 && (st_value & 1) == 1 {
                        addr_to_func.insert(st_value & !1, sym_name);
                    }
                }
            }
        }
    }

    let raw = stack_sizes_raw?;
    let mut frame_sizes = HashMap::new();
    let addr_bytes = if is_64 { 8 } else { 4 };
    let mut cursor = 0usize;
    while cursor + addr_bytes <= raw.len() {
        let fn_addr = if is_64 {
            read_u64(raw, cursor)
        } else {
            read_u32(raw, cursor) as u64
        };
        cursor += addr_bytes;
        let (frame_sz, next) = read_uleb128(raw, cursor)?;
        cursor = next;
        if let Some(fn_name) = addr_to_func.get(&fn_addr) {
            frame_sizes.insert(fn_name.clone(), frame_sz);
        }
    }
    Some(frame_sizes)
}

struct StackAuditResult {
    stack: StackUsage,
    call_graph: HashMap<String, Vec<String>>,
    task_stacks: Vec<TaskStackReport>,
}

fn compute_stack_usage(
    mir: &MirProgram,
    frame_sizes: &HashMap<String, u64>,
    stack_budget: u64,
    irq_hw_frame_bytes: u64,
) -> Result<StackAuditResult, String> {
    let known_non_irq_fns: HashSet<&str> = mir
        .functions
        .iter()
        .filter(|f| !f.meta.is_irq)
        .map(|f| f.name.as_str())
        .collect();
    let mut call_graph: HashMap<String, Vec<String>> = HashMap::new();
    let mut recursion_depth: HashMap<String, Option<u64>> = HashMap::new();

    for f in &mir.functions {
        if f.meta.allow_recursion {
            recursion_depth.insert(f.name.clone(), f.meta.recursion_max_depth);
        }
        let mut callees: Vec<String> = Vec::new();
        for bb in &f.blocks {
            for stmt in &bb.stmts {
                match stmt {
                    MirStmt::CallVoid { callee, .. } | MirStmt::CallSret { callee, .. } => {
                        if !callees.contains(callee) {
                            callees.push(callee.clone());
                        }
                    }
                    MirStmt::Assign(_, Rvalue::Call { callee, .. }) => {
                        if !callees.contains(callee) {
                            callees.push(callee.clone());
                        }
                    }
                    MirStmt::Asm(asm) => {
                        // Discover asm `tail`/`call` targets (e.g. `_start -> kmain`), skipping `@irq`
                        // handlers which are installed into `mtvec` via `la`, never directly called.
                        for tok in asm
                            .raw_template
                            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                            .filter(|s| !s.is_empty())
                        {
                            if tok != f.name && known_non_irq_fns.contains(tok) {
                                let owned = tok.to_owned();
                                if !callees.contains(&owned) {
                                    callees.push(owned);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some(ind_targets) = mir.indirect_call_targets.get(&f.name) {
            for target in ind_targets {
                if !callees.contains(target) {
                    callees.push(target.clone());
                }
            }
        }
        call_graph.insert(f.name.clone(), callees);
    }

    let mut main_roots: Vec<String> = Vec::new();
    if let Some(entry) = &mir.entry_fn {
        main_roots.push(entry.clone());
    }

    let mut irq_by_priority: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    for f in &mir.functions {
        if f.meta.is_irq {
            irq_by_priority
                .entry(f.meta.irq_priority)
                .or_default()
                .push(f.name.clone());
        }
    }

    if main_roots.is_empty() && irq_by_priority.is_empty() {
        main_roots = mir
            .functions
            .iter()
            .filter(|f| !f.meta.is_task)
            .map(|f| f.name.clone())
            .collect();
    }

    enum WalkOutcome {
        Bounded(u64, Vec<(String, u64)>),
        Unbounded(Vec<String>),
    }

    fn walk(
        node: &str,
        call_graph: &HashMap<String, Vec<String>>,
        indirect_stack_caps: &HashMap<String, Vec<u64>>,
        frame_sizes: &HashMap<String, u64>,
        recursion_depth: &HashMap<String, Option<u64>>,
        stack_path: &mut Vec<String>,
    ) -> WalkOutcome {
        let own_frame = *frame_sizes.get(node).unwrap_or(&0);
        stack_path.push(node.to_owned());

        let mut best_child_bytes = 0u64;
        let mut best_child_chain: Vec<(String, u64)> = Vec::new();

        if let Some(caps) = indirect_stack_caps.get(node) {
            for &cap in caps {
                if cap >= best_child_bytes {
                    best_child_bytes = cap;
                    best_child_chain = vec![(format!("<indirect @stack({cap})>"), cap)];
                }
            }
        }

        if let Some(callees) = call_graph.get(node) {
            for callee in callees {
                if let Some(pos) = stack_path.iter().position(|s| s == callee) {
                    let cycle = &stack_path[pos..];
                    let bounded_depth = cycle
                        .iter()
                        .filter_map(|name| recursion_depth.get(name).copied().flatten())
                        .min();
                    let Some(depth) = bounded_depth else {
                        let mut cyc: Vec<String> = cycle.to_vec();
                        cyc.push(callee.clone());
                        stack_path.pop();
                        return WalkOutcome::Unbounded(cyc);
                    };
                    let cycle_frame: u64 = cycle
                        .iter()
                        .map(|n| *frame_sizes.get(n).unwrap_or(&0))
                        .sum();
                    let extra = cycle_frame.saturating_mul(depth.saturating_sub(1));
                    if extra >= best_child_bytes {
                        best_child_bytes = extra;
                        best_child_chain =
                            vec![(format!("{} (x{} recursion)", callee, depth), extra)];
                    }
                } else {
                    match walk(
                        callee,
                        call_graph,
                        indirect_stack_caps,
                        frame_sizes,
                        recursion_depth,
                        stack_path,
                    ) {
                        WalkOutcome::Unbounded(cyc) => {
                            stack_path.pop();
                            return WalkOutcome::Unbounded(cyc);
                        }
                        WalkOutcome::Bounded(bytes, chain) => {
                            if bytes >= best_child_bytes {
                                best_child_bytes = bytes;
                                best_child_chain = chain;
                            }
                        }
                    }
                }
            }
        }

        stack_path.pop();
        let mut full_chain = Vec::with_capacity(1 + best_child_chain.len());
        full_chain.push((node.to_owned(), own_frame));
        full_chain.extend(best_child_chain);
        WalkOutcome::Bounded(own_frame.saturating_add(best_child_bytes), full_chain)
    }

    // Verify all explicit `@stack(N)` function-pointer conversion contracts post-link.
    for (fn_name, cap) in &mir.fn_ptr_stack_caps {
        let mut sp = Vec::new();
        match walk(
            fn_name,
            &call_graph,
            &mir.indirect_stack_caps,
            frame_sizes,
            &recursion_depth,
            &mut sp,
        ) {
            WalkOutcome::Unbounded(cycle) => {
                return Err(format!(
                    "function pointer '@stack({cap})' contract violated: target '{fn_name}' has unbounded recursion ({})",
                    cycle.join(" -> ")
                ));
            }
            WalkOutcome::Bounded(bytes, chain) if bytes > *cap => {
                let trace = chain
                    .iter()
                    .map(|(n, b)| format!("{n} ({b} B)"))
                    .collect::<Vec<_>>()
                    .join(" -> ");
                return Err(format!(
                    "function pointer '@stack({cap})' contract violated: target '{fn_name}' requires {bytes} bytes, exceeds cap of {cap} bytes\n  call path: {trace}"
                ));
            }
            _ => {}
        }
    }

    let mut main_bytes = 0u64;
    let mut main_chain: Vec<(String, u64)> = Vec::new();
    let mut stack_path = Vec::new();

    for root in &main_roots {
        match walk(
            root,
            &call_graph,
            &mir.indirect_stack_caps,
            frame_sizes,
            &recursion_depth,
            &mut stack_path,
        ) {
            WalkOutcome::Unbounded(cycle) => {
                return Ok(StackAuditResult {
                    stack: StackUsage::Unbounded { cycle },
                    call_graph,
                    task_stacks: Vec::new(),
                });
            }
            WalkOutcome::Bounded(bytes, chain) => {
                if bytes > main_bytes || main_chain.is_empty() {
                    main_bytes = bytes;
                    main_chain = chain;
                }
            }
        }
    }

    // Priority-group preemptive IRQ accounting:
    // Within each priority level, take max(hw_frame + irq_worst) (same priority cannot preempt itself).
    // Across distinct priority levels, sum the heaviest handler from each level on top of main_bytes.
    let mut irq_layers: Vec<IrqStackLayer> = Vec::new();
    let mut total_irq_bytes = 0u64;
    for (priority, irqs) in &irq_by_priority {
        let mut best_call_bytes = 0u64;
        let mut best_chain: Vec<(String, u64)> = Vec::new();
        for irq_root in irqs {
            match walk(
                irq_root,
                &call_graph,
                &mir.indirect_stack_caps,
                frame_sizes,
                &recursion_depth,
                &mut stack_path,
            ) {
                WalkOutcome::Unbounded(cycle) => {
                    return Ok(StackAuditResult {
                        stack: StackUsage::Unbounded { cycle },
                        call_graph,
                        task_stacks: Vec::new(),
                    });
                }
                WalkOutcome::Bounded(bytes, chain) => {
                    if bytes > best_call_bytes || best_chain.is_empty() {
                        best_call_bytes = bytes;
                        best_chain = chain;
                    }
                }
            }
        }
        let layer_total = best_call_bytes.saturating_add(irq_hw_frame_bytes);
        total_irq_bytes = total_irq_bytes.saturating_add(layer_total);
        irq_layers.push(IrqStackLayer {
            priority: *priority,
            hw_frame_bytes: irq_hw_frame_bytes,
            call_bytes: best_call_bytes,
            total_bytes: layer_total,
            chain: best_chain,
        });
    }

    let worst_bytes = main_bytes.saturating_add(total_irq_bytes);

    if worst_bytes > stack_budget {
        let fmt_chain = |chain: &[(String, u64)]| -> String {
            chain
                .iter()
                .map(|(n, b)| format!("{n} ({b} B)"))
                .collect::<Vec<_>>()
                .join(" -> ")
        };
        if irq_layers.is_empty() {
            let trace = fmt_chain(&main_chain);
            return Err(format!(
                "stack budget exceeded: worst-case call path requires {worst_bytes} bytes, budget is {stack_budget} bytes\n  call path: {trace}"
            ));
        }
        let mut msg = format!(
            "stack budget exceeded: worst-case preemptive stack requires {worst_bytes} bytes, budget is {stack_budget} bytes"
        );
        if !main_chain.is_empty() {
            msg.push_str(&format!(
                "\n  main path ({main_bytes} B): {}",
                fmt_chain(&main_chain)
            ));
        }
        for layer in &irq_layers {
            let hw_note = if layer.hw_frame_bytes > 0 {
                format!(" [+{} B hw frame]", layer.hw_frame_bytes)
            } else {
                String::new()
            };
            msg.push_str(&format!(
                "\n  + @irq [priority {}] (+{} B): {}{hw_note}",
                layer.priority,
                layer.total_bytes,
                fmt_chain(&layer.chain)
            ));
        }
        return Err(msg);
    }

    // Audit each independent `@task(stack = ...)` root against its own declared stack budget
    // (including preemptive `@irq` layers that can interrupt any running task).
    let mut task_stacks: Vec<TaskStackReport> = Vec::new();
    for f in &mir.functions {
        if !f.meta.is_task {
            continue;
        }
        let budget = f.meta.task_stack_budget.unwrap_or(stack_budget);
        let mut tsp = Vec::new();
        match walk(
            &f.name,
            &call_graph,
            &mir.indirect_stack_caps,
            frame_sizes,
            &recursion_depth,
            &mut tsp,
        ) {
            WalkOutcome::Unbounded(_) => {
                task_stacks.push(TaskStackReport {
                    name: f.name.clone(),
                    budget_bytes: budget,
                    task_bytes: 0,
                    total_bytes: 0,
                    chain: Vec::new(),
                    bounded: false,
                });
            }
            WalkOutcome::Bounded(t_bytes, t_chain) => {
                let total = t_bytes.saturating_add(total_irq_bytes);
                if total > budget {
                    let trace = t_chain
                        .iter()
                        .map(|(n, b)| format!("{n} ({b} B)"))
                        .collect::<Vec<_>>()
                        .join(" -> ");
                    return Err(format!(
                        "task '{}' stack budget exceeded: worst-case stack requires {total} bytes ({t_bytes} B task + {total_irq_bytes} B irq), budget is {budget} bytes\n  task path: {trace}",
                        f.name
                    ));
                }
                task_stacks.push(TaskStackReport {
                    name: f.name.clone(),
                    budget_bytes: budget,
                    task_bytes: t_bytes,
                    total_bytes: total,
                    chain: t_chain,
                    bounded: true,
                });
            }
        }
    }

    Ok(StackAuditResult {
        stack: StackUsage::Bounded {
            max_bytes: worst_bytes,
            main_bytes,
            budget_bytes: stack_budget,
            chain: main_chain,
            irq_layers,
        },
        call_graph,
        task_stacks,
    })
}

/// Formats a detailed Flash/RAM section breakdown and call-graph stack-frame tree for `mantle size`.
pub fn format_size_report(board: &BoardProfile, audit: &ElfAuditReport) -> String {
    let mut out = String::new();
    writeln!(
        out,
        "Board: {} ({}, entry 0x{:08x})",
        board.name, board.target_triple, audit.entry_addr
    )
    .unwrap();
    writeln!(out).unwrap();
    writeln!(out, "Sections:").unwrap();
    writeln!(out, "  {:<18} {:>12} {:>10}", "SECTION", "VADDR", "SIZE").unwrap();
    for sec in &audit.sections {
        writeln!(
            out,
            "  {:<18} 0x{:08x} {:>8} B",
            sec.name, sec.vaddr, sec.size
        )
        .unwrap();
    }

    writeln!(out).unwrap();
    writeln!(out, "Memory Regions:").unwrap();
    let is_std_section =
        |name: &str| matches!(name, ".text" | ".rodata" | ".data" | ".bss" | ".stack");
    if let (Some(flash_orig), Some(flash_len)) = (board.flash_origin, board.flash_length) {
        let flash_end = flash_orig.saturating_add(flash_len);
        let mut other_flash = 0u64;
        let is_extra_region_sec = |sec: &ElfSectionInfo| -> bool {
            board.extra_regions.iter().any(|r| {
                let end = r.origin.saturating_add(r.length);
                (sec.vaddr >= r.origin && sec.vaddr < end) || sec.name == format!(".{}", r.name)
            })
        };
        let mut other_ram = 0u64;
        for sec in &audit.sections {
            if is_std_section(&sec.name) || is_extra_region_sec(sec) {
                continue;
            }
            if sec.vaddr >= flash_orig && sec.vaddr < flash_end {
                other_flash = other_flash.saturating_add(sec.size);
            } else {
                other_ram = other_ram.saturating_add(sec.size);
            }
        }
        let flash_used = audit.text_bytes + audit.rodata_bytes + audit.data_bytes + other_flash;
        let flash_pct = if flash_len > 0 {
            (flash_used as f64 / flash_len as f64) * 100.0
        } else {
            0.0
        };
        let ram_used = audit.data_bytes + audit.bss_bytes + other_ram + board.stack_size;
        let ram_pct = if board.ram_length > 0 {
            (ram_used as f64 / board.ram_length as f64) * 100.0
        } else {
            0.0
        };
        let other_f_str = if other_flash > 0 {
            format!(" + other {other_flash} B")
        } else {
            String::new()
        };
        let other_r_str = if other_ram > 0 {
            format!(" + other {other_ram} B")
        } else {
            String::new()
        };
        writeln!(
            out,
            "  FLASH (0x{flash_orig:08x}): {:>8} / {:>8} B ({flash_pct:.2}%)  [.text {} B + .rodata {} B + .data {} B{other_f_str}]",
            flash_used, flash_len, audit.text_bytes, audit.rodata_bytes, audit.data_bytes
        )
        .unwrap();
        writeln!(
            out,
            "  RAM   (0x{:08x}): {:>8} / {:>8} B ({ram_pct:.2}%)  [.data {} B + .bss {} B{other_r_str} + stack {} B]",
            board.ram_origin, ram_used, board.ram_length, audit.data_bytes, audit.bss_bytes, board.stack_size
        )
        .unwrap();
    } else {
        let is_extra_region_sec = |sec: &ElfSectionInfo| -> bool {
            board.extra_regions.iter().any(|r| {
                let end = r.origin.saturating_add(r.length);
                (sec.vaddr >= r.origin && sec.vaddr < end) || sec.name == format!(".{}", r.name)
            })
        };
        let other_ram: u64 = audit
            .sections
            .iter()
            .filter(|sec| !is_std_section(&sec.name) && !is_extra_region_sec(sec))
            .map(|sec| sec.size)
            .sum();
        let ram_used = audit.text_bytes
            + audit.rodata_bytes
            + audit.data_bytes
            + audit.bss_bytes
            + other_ram
            + board.stack_size;
        let ram_pct = if board.ram_length > 0 {
            (ram_used as f64 / board.ram_length as f64) * 100.0
        } else {
            0.0
        };
        let other_r_str = if other_ram > 0 {
            format!(" + other {other_ram} B")
        } else {
            String::new()
        };
        writeln!(
            out,
            "  RAM   (0x{:08x}): {:>8} / {:>8} B ({ram_pct:.2}%)  [.text {} B + .rodata {} B + .data {} B + .bss {} B{other_r_str} + stack {} B]",
            board.ram_origin,
            ram_used,
            board.ram_length,
            audit.text_bytes,
            audit.rodata_bytes,
            audit.data_bytes,
            audit.bss_bytes,
            board.stack_size
        )
        .unwrap();
    }

    for reg in &board.extra_regions {
        let end = reg.origin.saturating_add(reg.length);
        let used: u64 = audit
            .sections
            .iter()
            .filter(|sec| {
                (sec.vaddr >= reg.origin && sec.vaddr < end) || sec.name == format!(".{}", reg.name)
            })
            .map(|sec| sec.size)
            .sum();
        let pct = if reg.length > 0 {
            (used as f64 / reg.length as f64) * 100.0
        } else {
            0.0
        };
        writeln!(
            out,
            "  {:<5} (0x{:08x}): {:>8} / {:>8} B ({pct:.2}%)  [sections: {}]",
            reg.name.to_ascii_uppercase(),
            reg.origin,
            used,
            reg.length,
            reg.sections.join(", ")
        )
        .unwrap();
    }

    writeln!(out).unwrap();
    writeln!(out, "Stack Call-Graph Tree (.stack_sizes):").unwrap();
    match &audit.stack {
        StackUsage::Bounded {
            max_bytes,
            main_bytes,
            budget_bytes,
            chain,
            irq_layers,
        } => {
            let pct = if *budget_bytes > 0 {
                (*max_bytes as f64 / *budget_bytes as f64) * 100.0
            } else {
                0.0
            };
            writeln!(
                out,
                "  Worst-case preemptive stack: {max_bytes} / {budget_bytes} B ({pct:.2}%)"
            )
            .unwrap();
            if let Some((root, _)) = chain.first() {
                writeln!(out, "  Main ({main_bytes} B worst-case):").unwrap();
                let mut visited = Vec::new();
                format_call_tree(
                    &mut out,
                    root,
                    "    ",
                    &audit.call_graph,
                    &audit.frame_sizes,
                    &mut visited,
                );
            }
            for layer in irq_layers {
                let hw_note = if layer.hw_frame_bytes > 0 {
                    format!(" + {} B hw frame", layer.hw_frame_bytes)
                } else {
                    String::new()
                };
                writeln!(
                    out,
                    "  @irq [priority {}] ({} B total = {} B call{hw_note}):",
                    layer.priority, layer.total_bytes, layer.call_bytes
                )
                .unwrap();
                if let Some((root, _)) = layer.chain.first() {
                    let mut visited = Vec::new();
                    format_call_tree(
                        &mut out,
                        root,
                        "    ",
                        &audit.call_graph,
                        &audit.frame_sizes,
                        &mut visited,
                    );
                }
            }
        }
        StackUsage::Unbounded { cycle } => {
            writeln!(
                out,
                "  Worst-case stack: UNBOUNDED (@allow(recursion) cycle: {})",
                cycle.join(" -> ")
            )
            .unwrap();
        }
    }
    for task in &audit.task_stacks {
        if task.bounded {
            let pct = if task.budget_bytes > 0 {
                (task.total_bytes as f64 / task.budget_bytes as f64) * 100.0
            } else {
                0.0
            };
            writeln!(
                out,
                "  @task '{}' ({} / {} B, {pct:.2}%, {} B own path):",
                task.name, task.total_bytes, task.budget_bytes, task.task_bytes
            )
            .unwrap();
            let mut visited = Vec::new();
            format_call_tree(
                &mut out,
                &task.name,
                "    ",
                &audit.call_graph,
                &audit.frame_sizes,
                &mut visited,
            );
        } else {
            writeln!(out, "  @task '{}': UNBOUNDED", task.name).unwrap();
        }
    }
    out
}

/// Formats `mantle size --json` output for CI footprint and stack-budget tracking.
pub fn format_size_json(board: &BoardProfile, audit: &ElfAuditReport) -> String {
    fn esc(s: &str) -> String {
        let mut o = String::with_capacity(s.len());
        for c in s.chars() {
            match c {
                '"' => o.push_str("\\\""),
                '\\' => o.push_str("\\\\"),
                '\n' => o.push_str("\\n"),
                '\r' => o.push_str("\\r"),
                '\t' => o.push_str("\\t"),
                other => o.push(other),
            }
        }
        o
    }

    let is_extra_region_sec = |sec: &ElfSectionInfo| -> bool {
        board.extra_regions.iter().any(|r| {
            let end = r.origin.saturating_add(r.length);
            (sec.vaddr >= r.origin && sec.vaddr < end) || sec.name == format!(".{}", r.name)
        })
    };
    let is_std_section =
        |name: &str| matches!(name, ".text" | ".rodata" | ".data" | ".bss" | ".stack");
    let (flash_json, ram_used) = if let (Some(flash_orig), Some(flash_len)) =
        (board.flash_origin, board.flash_length)
    {
        let flash_end = flash_orig.saturating_add(flash_len);
        let mut other_flash = 0u64;
        let mut other_ram = 0u64;
        for sec in &audit.sections {
            if is_std_section(&sec.name) || is_extra_region_sec(sec) {
                continue;
            }
            if sec.vaddr >= flash_orig && sec.vaddr < flash_end {
                other_flash = other_flash.saturating_add(sec.size);
            } else {
                other_ram = other_ram.saturating_add(sec.size);
            }
        }
        let flash_used = audit.text_bytes + audit.rodata_bytes + audit.data_bytes + other_flash;
        let ram_u = audit.data_bytes + audit.bss_bytes + other_ram + board.stack_size;
        (
            format!(
                "{{\"origin\": {flash_orig}, \"used_bytes\": {flash_used}, \"total_bytes\": {flash_len}}}"
            ),
            ram_u,
        )
    } else {
        let other_ram: u64 = audit
            .sections
            .iter()
            .filter(|sec| !is_std_section(&sec.name) && !is_extra_region_sec(sec))
            .map(|sec| sec.size)
            .sum();
        let ram_u = audit.text_bytes
            + audit.rodata_bytes
            + audit.data_bytes
            + audit.bss_bytes
            + other_ram
            + board.stack_size;
        ("null".to_owned(), ram_u)
    };

    let mut out = String::new();
    writeln!(out, "{{").unwrap();
    writeln!(out, "  \"board\": \"{}\",", esc(&board.name)).unwrap();
    writeln!(
        out,
        "  \"target_triple\": \"{}\",",
        esc(&board.target_triple)
    )
    .unwrap();
    writeln!(out, "  \"entry_addr\": {},", audit.entry_addr).unwrap();
    writeln!(out, "  \"text_bytes\": {},", audit.text_bytes).unwrap();
    writeln!(out, "  \"rodata_bytes\": {},", audit.rodata_bytes).unwrap();
    writeln!(out, "  \"data_bytes\": {},", audit.data_bytes).unwrap();
    writeln!(out, "  \"bss_bytes\": {},", audit.bss_bytes).unwrap();
    writeln!(out, "  \"flash\": {flash_json},").unwrap();
    writeln!(
        out,
        "  \"ram\": {{\"origin\": {}, \"used_bytes\": {ram_used}, \"total_bytes\": {}, \"stack_reserved_bytes\": {}}},",
        board.ram_origin, board.ram_length, board.stack_size
    )
    .unwrap();
    if !board.extra_regions.is_empty() {
        writeln!(out, "  \"regions\": [").unwrap();
        for (idx, reg) in board.extra_regions.iter().enumerate() {
            let end = reg.origin.saturating_add(reg.length);
            let used: u64 = audit
                .sections
                .iter()
                .filter(|sec| {
                    (sec.vaddr >= reg.origin && sec.vaddr < end)
                        || sec.name == format!(".{}", reg.name)
                })
                .map(|sec| sec.size)
                .sum();
            let comma = if idx + 1 < board.extra_regions.len() {
                ","
            } else {
                ""
            };
            writeln!(
                out,
                "    {{\"name\": \"{}\", \"origin\": {}, \"used_bytes\": {used}, \"total_bytes\": {}}}{comma}",
                esc(&reg.name),
                reg.origin,
                reg.length
            )
            .unwrap();
        }
        writeln!(out, "  ],").unwrap();
    }

    // Sections
    writeln!(out, "  \"sections\": [").unwrap();
    for (idx, sec) in audit.sections.iter().enumerate() {
        let comma = if idx + 1 < audit.sections.len() {
            ","
        } else {
            ""
        };
        writeln!(
            out,
            "    {{\"name\": \"{}\", \"vaddr\": {}, \"size\": {}}}{comma}",
            esc(&sec.name),
            sec.vaddr,
            sec.size
        )
        .unwrap();
    }
    writeln!(out, "  ],").unwrap();

    // Per-function .stack_sizes (sorted deterministically)
    let sorted_frames: BTreeMap<&String, u64> =
        audit.frame_sizes.iter().map(|(k, &v)| (k, v)).collect();
    writeln!(out, "  \"frame_sizes\": {{").unwrap();
    for (idx, (fname, sz)) in sorted_frames.iter().enumerate() {
        let comma = if idx + 1 < sorted_frames.len() {
            ","
        } else {
            ""
        };
        writeln!(out, "    \"{}\": {sz}{comma}", esc(fname)).unwrap();
    }
    writeln!(out, "  }},").unwrap();

    // Worst-case stack summary
    match &audit.stack {
        StackUsage::Bounded {
            max_bytes,
            main_bytes,
            budget_bytes,
            chain,
            irq_layers,
        } => {
            writeln!(out, "  \"stack\": {{").unwrap();
            writeln!(out, "    \"bounded\": true,").unwrap();
            writeln!(out, "    \"max_bytes\": {max_bytes},").unwrap();
            writeln!(out, "    \"main_bytes\": {main_bytes},").unwrap();
            writeln!(out, "    \"budget_bytes\": {budget_bytes},").unwrap();
            let chain_items: Vec<String> = chain
                .iter()
                .map(|(n, b)| format!("{{\"fn\": \"{}\", \"bytes\": {b}}}", esc(n)))
                .collect();
            writeln!(out, "    \"chain\": [{}],", chain_items.join(", ")).unwrap();
            let layer_items: Vec<String> = irq_layers
                .iter()
                .map(|l| {
                    format!(
                        "{{\"priority\": {}, \"hw_frame_bytes\": {}, \"call_bytes\": {}, \"total_bytes\": {}}}",
                        l.priority, l.hw_frame_bytes, l.call_bytes, l.total_bytes
                    )
                })
                .collect();
            writeln!(out, "    \"irq_layers\": [{}]", layer_items.join(", ")).unwrap();
            writeln!(
                out,
                "  }}{}",
                if audit.task_stacks.is_empty() {
                    ""
                } else {
                    ","
                }
            )
            .unwrap();
        }
        StackUsage::Unbounded { cycle } => {
            let cyc: Vec<String> = cycle.iter().map(|c| format!("\"{}\"", esc(c))).collect();
            writeln!(
                out,
                "  \"stack\": {{\"bounded\": false, \"cycle\": [{}]}}{}",
                cyc.join(", "),
                if audit.task_stacks.is_empty() {
                    ""
                } else {
                    ","
                }
            )
            .unwrap();
        }
    }
    if !audit.task_stacks.is_empty() {
        writeln!(out, "  \"tasks\": [").unwrap();
        for (idx, t) in audit.task_stacks.iter().enumerate() {
            let comma = if idx + 1 < audit.task_stacks.len() {
                ","
            } else {
                ""
            };
            writeln!(
                out,
                "    {{\"name\": \"{}\", \"bounded\": {}, \"task_bytes\": {}, \"total_bytes\": {}, \"budget_bytes\": {}}}{comma}",
                esc(&t.name),
                t.bounded,
                t.task_bytes,
                t.total_bytes,
                t.budget_bytes
            )
            .unwrap();
        }
        writeln!(out, "  ]").unwrap();
    }
    writeln!(out, "}}").unwrap();
    out
}

/// Formats `mantle size --json` output for a `[workspace]` as a single JSON object containing
/// `{ "members": [ { "name": "...", "path": "...", "size": { ... } }, ... ] }`.
pub fn format_workspace_size_json(
    members: &[(&str, &str, &BoardProfile, &ElfAuditReport)],
) -> String {
    fn esc(s: &str) -> String {
        let mut o = String::with_capacity(s.len());
        for c in s.chars() {
            match c {
                '"' => o.push_str("\\\""),
                '\\' => o.push_str("\\\\"),
                '\n' => o.push_str("\\n"),
                '\r' => o.push_str("\\r"),
                '\t' => o.push_str("\\t"),
                other => o.push(other),
            }
        }
        o
    }

    let mut out = String::new();
    writeln!(out, "{{").unwrap();
    writeln!(out, "  \"members\": [").unwrap();
    for (idx, (name, rel_path, board, audit)) in members.iter().enumerate() {
        let inner = format_size_json(board, audit);
        let comma = if idx + 1 < members.len() { "," } else { "" };
        writeln!(out, "    {{").unwrap();
        writeln!(out, "      \"name\": \"{}\",", esc(name)).unwrap();
        writeln!(out, "      \"path\": \"{}\",", esc(rel_path)).unwrap();
        let trimmed = inner.trim_end();
        let mut lines = trimmed.lines();
        if let Some(first) = lines.next() {
            writeln!(out, "      \"size\": {first}").unwrap();
            for line in lines {
                writeln!(out, "      {line}").unwrap();
            }
        }
        writeln!(out, "    }}{comma}").unwrap();
    }
    writeln!(out, "  ]").unwrap();
    writeln!(out, "}}").unwrap();
    out
}

fn format_call_tree(
    out: &mut String,
    node: &str,
    indent: &str,
    call_graph: &HashMap<String, Vec<String>>,
    frame_sizes: &HashMap<String, u64>,
    stack: &mut Vec<String>,
) {
    let own = *frame_sizes.get(node).unwrap_or(&0);
    if stack.iter().any(|s| s == node) {
        writeln!(out, "{indent}{node} ({own} B) [recursive]").unwrap();
        return;
    }
    writeln!(out, "{indent}{node} ({own} B)").unwrap();
    stack.push(node.to_owned());
    if let Some(callees) = call_graph.get(node) {
        let child_indent = format!("{indent}  ");
        for callee in callees {
            format_call_tree(out, callee, &child_indent, call_graph, frame_sizes, stack);
        }
    }
    stack.pop();
}

fn cstr_at(tab: &[u8], off: usize) -> String {
    if off >= tab.len() {
        return String::new();
    }
    let end = tab[off..]
        .iter()
        .position(|&b| b == 0)
        .map(|p| off + p)
        .unwrap_or(tab.len());
    String::from_utf8_lossy(&tab[off..end]).into_owned()
}

fn read_uleb128(data: &[u8], mut cursor: usize) -> Option<(u64, usize)> {
    let mut result = 0u64;
    let mut shift = 0u32;
    while cursor < data.len() {
        let byte = data[cursor];
        cursor += 1;
        result |= ((byte & 0x7f) as u64) << shift;
        if (byte & 0x80) == 0 {
            return Some((result, cursor));
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
    None
}

fn read_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn read_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn read_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}
