use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::ast::{Ast, Item, ModuleId, ModuleImport};
use crate::codegen_llvm::emit_llvm_ir;
use crate::diag::{Diagnostics, FileMap};
use crate::intern::Interner;
use crate::layout::BoardProfile;
use crate::lexer::{lex, lex_with_offset};
use crate::mir::{MirProgram, lower};
use crate::objfmt::{OutputFormat, elf_to_bin, elf_to_ihex};
use crate::parser::{parse, parse_into};
use crate::sema::check;
use crate::stack_audit::{ElfAuditReport, audit_elf64};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptLevel {
    O0,
    O2,
    Oz,
}

impl OptLevel {
    pub fn parse(s: &str) -> Option<Self> {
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
    pub format: OutputFormat,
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
            format: OutputFormat::Elf,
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
    pub artifact_path: PathBuf,
    pub artifact_bytes: usize,
    pub ll_path: PathBuf,
    pub ld_path: PathBuf,
    pub elf_bytes: usize,
    pub entry_addr: u64,
    pub audit: ElfAuditReport,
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

    let checked = check(&ast, &interner, board.ptr_bits, &mut diags);
    if diags.has_errors() {
        return Err(diags);
    }

    let mir = lower(&ast, &checked, &interner);
    let llvm_ir = emit_llvm_ir(
        &mir,
        board.target_triple,
        board.ptr_bits,
        board.flash_origin.is_some(),
    );
    let _ = filename;
    Ok(CheckOutput { mir, llvm_ir })
}

pub fn check_file(path: &Path, board: &BoardProfile) -> Result<CheckOutput, String> {
    let mut files = FileMap::new();
    let mut diags = Diagnostics::new();
    let mut interner = Interner::new();
    let mut ast = Ast::new();
    let mut loaded: HashMap<PathBuf, ModuleId> = HashMap::new();

    load_module_recursive(
        path,
        true,
        &mut files,
        &mut interner,
        &mut ast,
        &mut diags,
        &mut loaded,
    )?;

    if diags.has_errors() {
        return Err(diags.render_all_with_files(&files));
    }

    let checked = check(&ast, &interner, board.ptr_bits, &mut diags);
    if diags.has_errors() {
        return Err(diags.render_all_with_files(&files));
    }

    let mir = lower(&ast, &checked, &interner);
    let llvm_ir = emit_llvm_ir(
        &mir,
        board.target_triple,
        board.ptr_bits,
        board.flash_origin.is_some(),
    );
    Ok(CheckOutput { mir, llvm_ir })
}

fn load_module_recursive(
    path: &Path,
    is_root: bool,
    files: &mut FileMap,
    interner: &mut Interner,
    ast: &mut Ast,
    diags: &mut Diagnostics,
    loaded: &mut HashMap<PathBuf, ModuleId>,
) -> Result<ModuleId, String> {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(&existing) = loaded.get(&canonical) {
        return Ok(existing);
    }

    let mod_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("mod")
        .to_owned();
    let mod_id = if is_root {
        ast.module_names[0] = mod_name;
        ModuleId(0)
    } else {
        ast.add_module(mod_name)
    };
    loaded.insert(canonical, mod_id);

    let src = fs::read_to_string(path)
        .map_err(|e| format!("failed to read '{}': {e}", path.display()))?;
    let base_offset = files.add_file(path.display().to_string(), src.clone());
    let tokens = lex_with_offset(&src, base_offset, diags);
    let prev_items = ast.items.len();
    parse_into(&src, base_offset, mod_id, &tokens, interner, ast, diags);

    // Discover any explicit `import [alias from] "rel/path.mantle";` items in this file.
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let imports: Vec<_> = ast.items[prev_items..]
        .iter()
        .filter_map(|item| match item {
            Item::Import(imp) => Some((imp.alias, imp.path.clone(), imp.path_span)),
            _ => None,
        })
        .collect();

    for (alias, rel_path, imp_span) in imports {
        let target = dir.join(&rel_path);
        if target.is_file() {
            let target_id =
                load_module_recursive(&target, false, files, interner, ast, diags, loaded)?;
            ast.module_imports[mod_id.0 as usize].push(ModuleImport {
                alias: alias.map(|(s, _)| s),
                alias_span: alias.map(|(_, sp)| sp),
                target: target_id,
            });
        } else {
            diags.error(
                "E0080",
                imp_span,
                format!(
                    "cannot find imported file '{}' (resolved to '{}')",
                    rel_path,
                    target.display()
                ),
            );
        }
    }

    Ok(mod_id)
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
    let elf_path = if opts.format == OutputFormat::Elf {
        opts.output
            .clone()
            .unwrap_or_else(|| opts.build_dir.join(format!("{stem}.elf")))
    } else {
        opts.build_dir.join(format!("{stem}.elf"))
    };

    fs::write(&ll_path, &checked.llvm_ir)
        .map_err(|e| format!("failed to write '{}': {e}", ll_path.display()))?;

    let ld_path = if let Some(custom) = &opts.linker_script {
        custom.clone()
    } else {
        let entry_sym = if checked.mir.uses_auto_reset() {
            "__mantle_reset"
        } else {
            checked.mir.entry_fn.as_deref().unwrap_or("_start")
        };
        let ld_text = opts.board.generate_linker_script(entry_sym);
        let p = opts.build_dir.join(format!("{stem}.ld"));
        fs::write(&p, ld_text).map_err(|e| format!("failed to write '{}': {e}", p.display()))?;
        p
    };

    if opts.emit_ll {
        println!("--- {} ---\n{}", ll_path.display(), checked.llvm_ir);
    }
    if opts.emit_ld
        && let Ok(ld_text) = fs::read_to_string(&ld_path)
    {
        println!("--- {} ---\n{}", ld_path.display(), ld_text);
    }

    // Step 1: Compile LLVM IR (.ll) -> ELF object (.o) via clang
    let mut clang_cmd = Command::new("clang");
    clang_cmd.arg(format!("--target={}", opts.board.target_triple));
    if let Some(march) = opts.board.march {
        clang_cmd.arg(format!("-march={march}"));
    }
    if let Some(mcpu) = opts.board.mcpu {
        clang_cmd.arg(format!("-mcpu={mcpu}"));
    }
    if let Some(mabi) = opts.board.mabi {
        clang_cmd.arg(format!("-mabi={mabi}"));
    }
    if let Some(mcmodel) = opts.board.mcmodel {
        clang_cmd.arg(format!("-mcmodel={mcmodel}"));
    }
    let clang_out = clang_cmd
        .arg(opts.opt.flag())
        .arg("-ffreestanding")
        .arg("-fno-builtin")
        .arg("-nostdlib")
        .arg("-ffunction-sections")
        .arg("-fdata-sections")
        .arg("-fstack-size-section")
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
    if let Some(parent) = elf_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create '{}': {e}", parent.display()))?;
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

    // Step 3: Post-link ELF audit (zero hidden runtime calls + exact .stack_sizes budget)
    let elf_data = fs::read(&elf_path)
        .map_err(|e| format!("failed to read linked ELF '{}': {e}", elf_path.display()))?;
    let audit = audit_elf64(
        &elf_data,
        &checked.mir,
        opts.board.stack_size,
        opts.board.irq_hw_frame_bytes,
    )?;

    // Step 4: Emit requested output format (`elf`, `bin`, or `hex`)
    let (artifact_path, artifact_bytes) = match opts.format {
        OutputFormat::Elf => (elf_path.clone(), elf_data.len()),
        OutputFormat::Bin => {
            let out_path = opts
                .output
                .clone()
                .unwrap_or_else(|| opts.build_dir.join(format!("{stem}.bin")));
            if let Some(parent) = out_path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create '{}': {e}", parent.display()))?;
            }
            let bin = elf_to_bin(&elf_data)?;
            let len = bin.len();
            fs::write(&out_path, bin)
                .map_err(|e| format!("failed to write '{}': {e}", out_path.display()))?;
            (out_path, len)
        }
        OutputFormat::Hex => {
            let out_path = opts
                .output
                .clone()
                .unwrap_or_else(|| opts.build_dir.join(format!("{stem}.hex")));
            if let Some(parent) = out_path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create '{}': {e}", parent.display()))?;
            }
            let hex = elf_to_ihex(&elf_data)?;
            let len = hex.len();
            fs::write(&out_path, hex)
                .map_err(|e| format!("failed to write '{}': {e}", out_path.display()))?;
            (out_path, len)
        }
    };

    Ok(BuildOutput {
        elf_path,
        artifact_path,
        artifact_bytes,
        ll_path,
        ld_path,
        elf_bytes: elf_data.len(),
        entry_addr: audit.entry_addr,
        audit,
    })
}
