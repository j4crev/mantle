use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::codegen_llvm::emit_llvm_ir;
use crate::diag::Diagnostics;
use crate::intern::Interner;
use crate::layout::BoardProfile;
use crate::lexer::lex;
use crate::mir::{MirProgram, lower};
use crate::parser::parse;
use crate::sema::check;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptLevel {
    O0,
    O2,
    Oz,
}

impl OptLevel {
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "0" | "O0" => Some(OptLevel::O0),
            "2" | "O2" => Some(OptLevel::O2),
            "z" | "Oz" => Some(OptLevel::Oz),
            _ => None,
        }
    }

    pub fn flag(self) -> &'static str {
        match self {
            OptLevel::O0 => "-O0",
            OptLevel::O2 => "-O2",
            OptLevel::Oz => "-Oz",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompileOptions {
    pub board: BoardProfile,
    pub opt: OptLevel,
    pub emit_ll: bool,
    pub emit_ld: bool,
    pub output: Option<PathBuf>,
    pub build_dir: PathBuf,
    pub linker_script: Option<PathBuf>,
}

impl Default for CompileOptions {
    fn default() -> Self {
        Self {
            board: BoardProfile::riscv64_qemu_virt(),
            opt: OptLevel::O2,
            emit_ll: false,
            emit_ld: false,
            output: None,
            build_dir: PathBuf::from(".mantle/build"),
            linker_script: None,
        }
    }
}

#[derive(Debug)]
pub struct CheckOutput {
    pub mir: MirProgram,
    pub llvm_ir: String,
}

#[derive(Debug)]
pub struct BuildOutput {
    pub elf_path: PathBuf,
    pub ll_path: PathBuf,
    pub ld_path: PathBuf,
    pub elf_bytes: usize,
    pub entry_addr: u64,
}

/// Runs lex -> parse -> sema -> MIR -> LLVM IR generation without invoking external tools.
pub fn check_source(
    filename: &str,
    src: &str,
    board: &BoardProfile,
) -> Result<CheckOutput, Diagnostics> {
    let mut diags = Diagnostics::new();
    let tokens = lex(src, &mut diags);
    let mut interner = Interner::new();
    let ast = parse(src, &tokens, &mut interner, &mut diags);
    if diags.has_errors() {
        return Err(diags);
    }

    let checked = check(&ast, &interner, &mut diags);
    if diags.has_errors() {
        return Err(diags);
    }

    let mir = lower(&ast, &checked, &interner);
    let llvm_ir = emit_llvm_ir(&mir, board.target_triple);
    let _ = filename;
    Ok(CheckOutput { mir, llvm_ir })
}

pub fn check_file(path: &Path, board: &BoardProfile) -> Result<CheckOutput, String> {
    let src = fs::read_to_string(path)
        .map_err(|e| format!("failed to read '{}': {e}", path.display()))?;
    let filename = path.display().to_string();
    check_source(&filename, &src, board).map_err(|diags| diags.render_all(&filename, &src))
}

pub fn build_file(path: &Path, opts: &CompileOptions) -> Result<BuildOutput, String> {
    let checked = check_file(path, &opts.board)?;

    fs::create_dir_all(&opts.build_dir).map_err(|e| {
        format!(
            "failed to create build directory '{}': {e}",
            opts.build_dir.display()
        )
    })?;

    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("mantle_out");

    let ll_path = opts.build_dir.join(format!("{stem}.ll"));
    let obj_path = opts.build_dir.join(format!("{stem}.o"));
    let elf_path = opts
        .output
        .clone()
        .unwrap_or_else(|| opts.build_dir.join(format!("{stem}.elf")));

    fs::write(&ll_path, &checked.llvm_ir)
        .map_err(|e| format!("failed to write '{}': {e}", ll_path.display()))?;

    let ld_path = if let Some(custom) = &opts.linker_script {
        custom.clone()
    } else {
        let entry_sym = checked.mir.entry_fn.as_deref().unwrap_or("_start");
        let ld_text = opts.board.generate_linker_script(entry_sym);
        let p = opts.build_dir.join(format!("{stem}.ld"));
        fs::write(&p, ld_text).map_err(|e| format!("failed to write '{}': {e}", p.display()))?;
        p
    };

    if opts.emit_ll {
        println!("--- {} ---\n{}", ll_path.display(), checked.llvm_ir);
    }
    if opts.emit_ld {
        if let Ok(ld_text) = fs::read_to_string(&ld_path) {
            println!("--- {} ---\n{}", ld_path.display(), ld_text);
        }
    }

    // Step 1: Compile LLVM IR (.ll) -> ELF object (.o) via clang
    let clang_out = Command::new("clang")
        .arg(format!("--target={}", opts.board.target_triple))
        .arg(format!("-march={}", opts.board.march))
        .arg(format!("-mabi={}", opts.board.mabi))
        .arg(format!("-mcmodel={}", opts.board.mcmodel))
        .arg(opts.opt.flag())
        .arg("-ffreestanding")
        .arg("-fno-builtin")
        .arg("-nostdlib")
        .arg("-ffunction-sections")
        .arg("-fdata-sections")
        .arg("-Wno-override-module")
        .arg("-c")
        .arg(&ll_path)
        .arg("-o")
        .arg(&obj_path)
        .output()
        .map_err(|e| format!("failed to run 'clang' (is clang installed on PATH?): {e}"))?;

    if !clang_out.status.success() {
        let stderr = String::from_utf8_lossy(&clang_out.stderr);
        return Err(format!("clang codegen failed:\n{stderr}"));
    }

    // Step 2: Link ELF object (.o) -> freestanding ELF via ld.lld
    if let Some(parent) = elf_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create '{}': {e}", parent.display()))?;
        }
    }

    let lld_out = Command::new("ld.lld")
        .arg("-T")
        .arg(&ld_path)
        .arg("--gc-sections")
        .arg("-o")
        .arg(&elf_path)
        .arg(&obj_path)
        .output()
        .map_err(|e| format!("failed to run 'ld.lld' (is lld installed on PATH?): {e}"))?;

    if !lld_out.status.success() {
        let stderr = String::from_utf8_lossy(&lld_out.stderr);
        return Err(format!("ld.lld linking failed:\n{stderr}"));
    }

    // Step 3: Post-link ELF64 audit (zero hidden runtime calls, zero undefined symbols)
    let elf_data = fs::read(&elf_path)
        .map_err(|e| format!("failed to read linked ELF '{}': {e}", elf_path.display()))?;
    let audit = audit_elf64(&elf_data)?;

    Ok(BuildOutput {
        elf_path,
        ll_path,
        ld_path,
        elf_bytes: elf_data.len(),
        entry_addr: audit.entry_addr,
    })
}

struct ElfAudit {
    entry_addr: u64,
}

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
];

/// Minimal pure-Rust ELF64 little-endian symbol auditor.
fn audit_elf64(data: &[u8]) -> Result<ElfAudit, String> {
    if data.len() < 64 || &data[0..4] != b"\x7fELF" {
        return Err("post-link audit failed: output is not a valid ELF file".into());
    }
    if data[4] != 2 || data[5] != 1 {
        return Err("post-link audit failed: expected 64-bit little-endian ELF".into());
    }

    let entry_addr = read_u64(data, 24);
    let e_shoff = read_u64(data, 40) as usize;
    let e_shentsize = read_u16(data, 58) as usize;
    let e_shnum = read_u16(data, 60) as usize;

    if e_shoff == 0 || e_shnum == 0 || e_shentsize < 64 {
        return Ok(ElfAudit { entry_addr });
    }

    let sh_slice = |idx: usize| -> Option<&[u8]> {
        let off = e_shoff.checked_add(idx.checked_mul(e_shentsize)?)?;
        data.get(off..off + e_shentsize)
    };

    for idx in 0..e_shnum {
        let Some(sh) = sh_slice(idx) else {
            break;
        };
        let sh_type = read_u32(sh, 4);
        // SHT_SYMTAB == 2
        if sh_type != 2 {
            continue;
        }
        let sym_off = read_u64(sh, 24) as usize;
        let sym_size = read_u64(sh, 32) as usize;
        let strtab_idx = read_u32(sh, 40) as usize;
        let entsize = read_u64(sh, 56) as usize;
        if entsize < 24 {
            continue;
        }

        let Some(str_sh) = sh_slice(strtab_idx) else {
            continue;
        };
        let str_off = read_u64(str_sh, 24) as usize;
        let str_size = read_u64(str_sh, 32) as usize;
        let Some(strtab) = data.get(str_off..str_off + str_size) else {
            continue;
        };

        let count = sym_size / entsize;
        for s in 0..count {
            let entry_off = sym_off + s * entsize;
            let Some(sym) = data.get(entry_off..entry_off + entsize) else {
                break;
            };
            let st_name = read_u32(sym, 0) as usize;
            let st_shndx = read_u16(sym, 6);
            if st_name == 0 || st_name >= strtab.len() {
                continue;
            }
            let end = strtab[st_name..]
                .iter()
                .position(|&b| b == 0)
                .map(|p| st_name + p)
                .unwrap_or(strtab.len());
            let name = String::from_utf8_lossy(&strtab[st_name..end]);

            if st_shndx == 0 && !name.is_empty() {
                return Err(format!(
                    "post-link audit failed: undefined external symbol '{name}'"
                ));
            }
            if BANNED_RUNTIME_SYMBOLS.contains(&name.as_ref()) {
                return Err(format!(
                    "post-link audit failed: hidden runtime helper '{name}' found in ELF"
                ));
            }
        }
    }

    Ok(ElfAudit { entry_addr })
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
