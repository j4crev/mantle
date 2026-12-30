use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::ast::{Ast, Item, ModuleId, ModuleImport};
use crate::codegen_llvm::{
    CodegenOptions, emit_llvm_ir_with_options, emit_test_llvm_ir_with_options,
};
use crate::diag::{Diagnostics, FileMap};
use crate::intern::Interner;
use crate::layout::BoardProfile;
use crate::lexer::{lex, lex_with_offset};
use crate::mir::{MirProgram, lower};
use crate::objfmt::{OutputFormat, elf_to_bin, elf_to_ihex};
use crate::parser::{parse, parse_into};
use crate::project::resolve_import_path;
use crate::qemu;
use crate::sema::check_with_full_options;
use crate::stack_audit::{ElfAuditReport, audit_elf64};

fn write_stdout_quiet(text: &str) -> Result<(), String> {
    let mut out = io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(e) => Err(format!("failed writing to stdout: {e}")),
    }
}

fn write_stderr_quiet(text: &str) {
    let mut err = io::stderr().lock();
    let _ = err.write_all(text.as_bytes()).and_then(|()| err.flush());
}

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
    pub debug_info: bool,
    pub output: Option<PathBuf>,
    pub build_dir: PathBuf,
    pub linker_script: Option<PathBuf>,
    pub extra_objects: Vec<PathBuf>,
    pub package_roots: HashMap<String, PathBuf>,
}

impl Default for CompileOptions {
    fn default() -> Self {
        Self {
            board: BoardProfile::riscv64_qemu_virt(),
            opt: OptLevel::O2,
            format: OutputFormat::Elf,
            emit_ll: false,
            emit_ld: false,
            debug_info: false,
            output: None,
            build_dir: PathBuf::from(".mantle/build"),
            linker_script: None,
            extra_objects: Vec::new(),
            package_roots: HashMap::new(),
        }
    }
}

#[derive(Debug)]
pub struct CheckOutput {
    pub mir: MirProgram,
    pub llvm_ir: String,
    pub diags: Diagnostics,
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
    let mut ast = parse(src, &tokens, &mut interner, &mut diags);
    if diags.has_errors() {
        return Err(diags);
    }

    let builtin_syms = board.builtin_linker_symbols();
    let checked = check_with_full_options(
        &mut ast,
        &interner,
        board.ptr_bits,
        board.has_fpu,
        board.smp,
        Some(&builtin_syms),
        &mut diags,
    );
    if diags.has_errors() {
        return Err(diags);
    }

    let mir = lower(&ast, &checked, &interner);
    let llvm_ir = emit_llvm_ir_with_options(
        &mir,
        &board.target_triple,
        board.ptr_bits,
        board.flash_origin.is_some(),
        CodegenOptions {
            opt_for_size: false,
            elide_empty_reset_sections: false,
            pvh_boot: board.pvh_boot,
            privilege: board.privilege,
            smp: board.smp,
        },
        None,
    );
    let _ = filename;
    Ok(CheckOutput {
        mir,
        llvm_ir,
        diags,
    })
}

pub fn check_file(path: &Path, board: &BoardProfile) -> Result<CheckOutput, String> {
    let empty = HashMap::new();
    check_file_inner(path, board, false, false, true, &empty)
}

pub fn check_file_with_options(path: &Path, opts: &CompileOptions) -> Result<CheckOutput, String> {
    let validate_builtin = opts.linker_script.is_none() && opts.extra_objects.is_empty();
    check_file_inner(
        path,
        &opts.board,
        opts.opt == OptLevel::Oz,
        opts.debug_info,
        validate_builtin,
        &opts.package_roots,
    )
}

pub fn check_file_with_debug(
    path: &Path,
    board: &BoardProfile,
    debug_info: bool,
) -> Result<CheckOutput, String> {
    let empty = HashMap::new();
    check_file_inner(path, board, false, debug_info, true, &empty)
}

/// Runs lex -> parse -> semantic & bare-metal safety checks without lowering MIR or emitting LLVM IR.
/// Used by `mantle check` when `--emit-ll` is not requested (3x+ faster on large codebases).
pub fn check_file_frontend_only(path: &Path, opts: &CompileOptions) -> Result<Diagnostics, String> {
    let validate_builtin = opts.linker_script.is_none() && opts.extra_objects.is_empty();
    let mut files = FileMap::new();
    let mut diags = Diagnostics::new();
    let mut interner = Interner::new();
    let mut ast = Ast::new();
    let mut loaded: HashMap<PathBuf, ModuleId> = HashMap::new();

    load_module_recursive(
        path,
        true,
        &opts.package_roots,
        &mut files,
        &mut interner,
        &mut ast,
        &mut diags,
        &mut loaded,
    )?;

    if diags.has_errors() {
        return Err(diags.render_all_with_files(&files));
    }

    let builtin_syms = validate_builtin.then(|| opts.board.builtin_linker_symbols());
    let _checked = check_with_full_options(
        &mut ast,
        &interner,
        opts.board.ptr_bits,
        opts.board.has_fpu,
        opts.board.smp,
        builtin_syms.as_deref(),
        &mut diags,
    );
    if diags.has_errors() {
        return Err(diags.render_all_with_files(&files));
    }
    if diags.has_warnings() {
        write_stderr_quiet(&diags.render_all_with_files(&files));
    }
    Ok(diags)
}

fn check_file_inner(
    path: &Path,
    board: &BoardProfile,
    opt_for_size: bool,
    debug_info: bool,
    validate_builtin_linker_symbols: bool,
    package_roots: &HashMap<String, PathBuf>,
) -> Result<CheckOutput, String> {
    let mut files = FileMap::new();
    let mut diags = Diagnostics::new();
    let mut interner = Interner::new();
    let mut ast = Ast::new();
    let mut loaded: HashMap<PathBuf, ModuleId> = HashMap::new();

    load_module_recursive(
        path,
        true,
        package_roots,
        &mut files,
        &mut interner,
        &mut ast,
        &mut diags,
        &mut loaded,
    )?;

    if diags.has_errors() {
        return Err(diags.render_all_with_files(&files));
    }

    let builtin_syms = validate_builtin_linker_symbols.then(|| board.builtin_linker_symbols());
    let checked = check_with_full_options(
        &mut ast,
        &interner,
        board.ptr_bits,
        board.has_fpu,
        board.smp,
        builtin_syms.as_deref(),
        &mut diags,
    );
    if diags.has_errors() {
        return Err(diags.render_all_with_files(&files));
    }
    if diags.has_warnings() {
        write_stderr_quiet(&diags.render_all_with_files(&files));
    }

    let mir = lower(&ast, &checked, &interner);
    let llvm_ir = emit_llvm_ir_with_options(
        &mir,
        &board.target_triple,
        board.ptr_bits,
        board.flash_origin.is_some(),
        CodegenOptions {
            opt_for_size,
            elide_empty_reset_sections: validate_builtin_linker_symbols,
            pvh_boot: board.pvh_boot,
            privilege: board.privilege,
            smp: board.smp,
        },
        debug_info.then_some(&files),
    );
    Ok(CheckOutput {
        mir,
        llvm_ir,
        diags,
    })
}

#[allow(clippy::too_many_arguments)]
fn load_module_recursive(
    path: &Path,
    is_root: bool,
    package_roots: &HashMap<String, PathBuf>,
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
        let target = resolve_import_path(dir, &rel_path, package_roots);
        if target.is_file() {
            let target_id = load_module_recursive(
                &target,
                false,
                package_roots,
                files,
                interner,
                ast,
                diags,
                loaded,
            )?;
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
    let checked = check_file_with_options(path, opts)?;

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

    let ld_text_for_hash = if let Some(custom) = &opts.linker_script {
        fs::read_to_string(custom).unwrap_or_default()
    } else {
        let entry_sym = if checked.mir.uses_auto_reset() {
            "__mantle_reset"
        } else {
            checked.mir.entry_fn.as_deref().unwrap_or("_start")
        };
        opts.board.generate_linker_script(entry_sym)
    };

    let ld_path = if let Some(custom) = &opts.linker_script {
        custom.clone()
    } else {
        opts.build_dir.join(format!("{stem}.ld"))
    };

    // Incremental build cache: skip `clang` + `ld.lld` if LLVM IR, linker script, output path, and target flags match.
    let cache_key = compute_build_cache_key(&checked.llvm_ir, &ld_text_for_hash, &elf_path, opts);
    let cache_path = opts.build_dir.join(format!("{stem}.mantle.hash"));
    let cache_hit = elf_path.is_file()
        && fs::read_to_string(&cache_path)
            .map(|s| s.trim() == cache_key)
            .unwrap_or(false);

    if !cache_hit || opts.emit_ll {
        fs::write(&ll_path, &checked.llvm_ir)
            .map_err(|e| format!("failed to write '{}': {e}", ll_path.display()))?;
    }
    if (!cache_hit || opts.emit_ld) && opts.linker_script.is_none() {
        fs::write(&ld_path, &ld_text_for_hash)
            .map_err(|e| format!("failed to write '{}': {e}", ld_path.display()))?;
    }

    if opts.emit_ll {
        write_stdout_quiet(&format!(
            "--- {} ---\n{}\n",
            ll_path.display(),
            checked.llvm_ir
        ))?;
    }
    if opts.emit_ld
        && let Ok(ld_text) = fs::read_to_string(&ld_path)
    {
        write_stdout_quiet(&format!("--- {} ---\n{}\n", ld_path.display(), ld_text))?;
    }

    if !cache_hit {
        // Step 1: Compile LLVM IR (.ll) -> ELF object (.o) via clang
        let mut clang_cmd = Command::new("clang");
        clang_cmd.arg(format!("--target={}", opts.board.target_triple));
        if let Some(ref march) = opts.board.march {
            clang_cmd.arg(format!("-march={march}"));
        }
        if let Some(ref mcpu) = opts.board.mcpu {
            clang_cmd.arg(format!("-mcpu={mcpu}"));
        }
        if let Some(ref mabi) = opts.board.mabi {
            clang_cmd.arg(format!("-mabi={mabi}"));
        }
        if let Some(ref mcmodel) = opts.board.mcmodel {
            clang_cmd.arg(format!("-mcmodel={mcmodel}"));
        }
        for flag in &opts.board.extra_clang_flags {
            clang_cmd.arg(flag);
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

        let mut lld_cmd = Command::new("ld.lld");
        lld_cmd
            .arg("-T")
            .arg(&ld_path)
            .arg("--gc-sections")
            .arg("-o")
            .arg(&elf_path)
            .arg(&obj_path);
        for extra in &opts.extra_objects {
            lld_cmd.arg(extra);
        }
        let lld_out = lld_cmd
            .output()
            .map_err(|e| format!("failed to run 'ld.lld' (is lld installed on PATH?): {e}"))?;

        if !lld_out.status.success() {
            let stderr = String::from_utf8_lossy(&lld_out.stderr);
            return Err(format!("ld.lld linking failed:\n{stderr}"));
        }

        let _ = fs::write(&cache_path, &cache_key);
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

#[derive(Debug, Clone)]
pub struct TestCaseResult {
    pub name: String,
    pub passed: bool,
    pub detail: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TestRunReport {
    pub cases: Vec<TestCaseResult>,
    pub passed: usize,
    pub failed: usize,
    pub raw_stdout: String,
}

/// Compiles all `@test` functions in `path` into a freestanding QEMU test runner, executes them
/// headlessly, and returns per-test pass/fail results.
pub fn test_file(path: &Path, opts: &CompileOptions) -> Result<TestRunReport, String> {
    test_file_filtered(path, opts, None)
}

/// Like `test_file`, optionally running only `@test` functions whose name contains `filter`.
pub fn test_file_filtered(
    path: &Path,
    opts: &CompileOptions,
    filter: Option<&str>,
) -> Result<TestRunReport, String> {
    let mut files = FileMap::new();
    let mut diags = Diagnostics::new();
    let mut interner = Interner::new();
    let mut ast = Ast::new();
    let mut loaded: HashMap<PathBuf, ModuleId> = HashMap::new();

    load_module_recursive(
        path,
        true,
        &opts.package_roots,
        &mut files,
        &mut interner,
        &mut ast,
        &mut diags,
        &mut loaded,
    )?;

    if diags.has_errors() {
        return Err(diags.render_all_with_files(&files));
    }

    let builtin_syms = (opts.linker_script.is_none() && opts.extra_objects.is_empty())
        .then(|| opts.board.builtin_linker_symbols());
    let checked = check_with_full_options(
        &mut ast,
        &interner,
        opts.board.ptr_bits,
        opts.board.has_fpu,
        opts.board.smp,
        builtin_syms.as_deref(),
        &mut diags,
    );
    if diags.has_errors() {
        return Err(diags.render_all_with_files(&files));
    }
    if diags.has_warnings() {
        write_stderr_quiet(&diags.render_all_with_files(&files));
    }

    let mir = lower(&ast, &checked, &interner);
    let test_names: Vec<String> = mir
        .functions
        .iter()
        .filter(|f| f.meta.is_test && filter.is_none_or(|flt| f.name.contains(flt)))
        .map(|f| f.name.clone())
        .collect();
    if test_names.is_empty() {
        if let Some(flt) = filter {
            return Err(format!(
                "no '@test' functions matching '{flt}' found in '{}'",
                path.display()
            ));
        }
        return Err(format!(
            "no '@test' functions found in '{}'",
            path.display()
        ));
    }

    let llvm_ir = emit_test_llvm_ir_with_options(
        &mir,
        &opts.board.target_triple,
        opts.board.ptr_bits,
        opts.board.flash_origin.is_some(),
        CodegenOptions {
            opt_for_size: opts.opt == OptLevel::Oz,
            elide_empty_reset_sections: false,
            pvh_boot: opts.board.pvh_boot,
            privilege: opts.board.privilege,
            smp: opts.board.smp,
        },
        opts.debug_info.then_some(&files),
        &files,
        filter,
    );

    fs::create_dir_all(&opts.build_dir).map_err(|e| {
        format!(
            "failed to create build directory '{}': {e}",
            opts.build_dir.display()
        )
    })?;

    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("mantle_test");
    let ll_path = opts.build_dir.join(format!("{stem}_test.ll"));
    let obj_path = opts.build_dir.join(format!("{stem}_test.o"));
    let elf_path = opts.build_dir.join(format!("{stem}_test.elf"));
    let ld_text_for_hash = if let Some(custom) = &opts.linker_script {
        fs::read_to_string(custom).unwrap_or_default()
    } else {
        opts.board.generate_linker_script("__mantle_reset")
    };
    let ld_path = if let Some(custom) = &opts.linker_script {
        custom.clone()
    } else {
        opts.build_dir.join(format!("{stem}_test.ld"))
    };

    // Incremental test build cache: skip `clang` + `ld.lld` if IR, linker script, filter, and flags match.
    let cache_key =
        compute_test_build_cache_key(&llvm_ir, &ld_text_for_hash, &elf_path, filter, opts);
    let cache_path = opts.build_dir.join(format!("{stem}_test.mantle.hash"));
    let cache_hit = elf_path.is_file()
        && fs::read_to_string(&cache_path)
            .map(|s| s.trim() == cache_key)
            .unwrap_or(false);

    if !cache_hit || opts.emit_ll {
        fs::write(&ll_path, &llvm_ir)
            .map_err(|e| format!("failed to write '{}': {e}", ll_path.display()))?;
    }
    if (!cache_hit || opts.emit_ld) && opts.linker_script.is_none() {
        fs::write(&ld_path, &ld_text_for_hash)
            .map_err(|e| format!("failed to write '{}': {e}", ld_path.display()))?;
    }

    if opts.emit_ll {
        write_stdout_quiet(&format!("--- {} ---\n{}\n", ll_path.display(), llvm_ir))?;
    }
    if opts.emit_ld
        && let Ok(ld_text) = fs::read_to_string(&ld_path)
    {
        write_stdout_quiet(&format!("--- {} ---\n{}\n", ld_path.display(), ld_text))?;
    }

    if !cache_hit {
        let mut clang_cmd = Command::new("clang");
        clang_cmd.arg(format!("--target={}", opts.board.target_triple));
        if let Some(ref march) = opts.board.march {
            clang_cmd.arg(format!("-march={march}"));
        }
        if let Some(ref mcpu) = opts.board.mcpu {
            clang_cmd.arg(format!("-mcpu={mcpu}"));
        }
        if let Some(ref mabi) = opts.board.mabi {
            clang_cmd.arg(format!("-mabi={mabi}"));
        }
        if let Some(ref mcmodel) = opts.board.mcmodel {
            clang_cmd.arg(format!("-mcmodel={mcmodel}"));
        }
        for flag in &opts.board.extra_clang_flags {
            clang_cmd.arg(flag);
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

        let mut lld_cmd = Command::new("ld.lld");
        lld_cmd
            .arg("-T")
            .arg(&ld_path)
            .arg("--gc-sections")
            .arg("-o")
            .arg(&elf_path)
            .arg(&obj_path);
        for extra in &opts.extra_objects {
            lld_cmd.arg(extra);
        }
        let lld_out = lld_cmd
            .output()
            .map_err(|e| format!("failed to run 'ld.lld' (is lld installed on PATH?): {e}"))?;
        if !lld_out.status.success() {
            let stderr = String::from_utf8_lossy(&lld_out.stderr);
            return Err(format!("ld.lld linking failed:\n{stderr}"));
        }

        let _ = fs::write(&cache_path, &cache_key);
    }

    let elf_data = fs::read(&elf_path).map_err(|e| {
        format!(
            "failed to read linked test ELF '{}': {e}",
            elf_path.display()
        )
    })?;
    let _ = audit_elf64(
        &elf_data,
        &mir,
        opts.board.stack_size,
        opts.board.irq_hw_frame_bytes,
    )?;

    let res = qemu::run_captured_test(&opts.board, &elf_path, Duration::from_secs(10))?;

    let mut cases: Vec<TestCaseResult> = Vec::new();
    let mut cur_name: Option<String> = None;
    let mut cur_detail: Option<String> = None;

    for raw_line in res.stdout.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(name) = line.strip_prefix("[mantle-test] RUN ") {
            cur_name = Some(name.to_owned());
            cur_detail = None;
        } else if let Some(loc) = line.strip_prefix("[mantle-test] ASSERT ") {
            cur_detail = Some(format!("assertion failed at {loc}"));
        } else if line == "[mantle-test] TRAP" {
            cur_detail = Some("hardware trap (overflow, div-by-zero, or out-of-bounds)".to_owned());
        } else if line == "[mantle-test] NO_TRAP" {
            cur_detail = Some("expected trap, but test completed without trapping".to_owned());
        } else if let Some(name) = line.strip_prefix("[mantle-test] PASS ") {
            cases.push(TestCaseResult {
                name: name.to_owned(),
                passed: true,
                detail: None,
            });
            cur_name = None;
            cur_detail = None;
        } else if let Some(name) = line.strip_prefix("[mantle-test] FAIL ") {
            cases.push(TestCaseResult {
                name: name.to_owned(),
                passed: false,
                detail: cur_detail.take(),
            });
            cur_name = None;
        }
    }

    if let Some(unfinished) = cur_name {
        cases.push(TestCaseResult {
            name: unfinished,
            passed: false,
            detail: cur_detail.or_else(|| Some("test did not complete".to_owned())),
        });
    }

    let passed = cases.iter().filter(|c| c.passed).count();
    let failed = cases.len() - passed;
    Ok(TestRunReport {
        cases,
        passed,
        failed,
        raw_stdout: res.stdout,
    })
}

/// Disassembles a compiled ELF image using `llvm-objdump` (or `objdump` fallback).
pub fn disasm_elf(elf_path: &Path, with_source: bool) -> Result<String, String> {
    let candidates = [
        "llvm-objdump",
        "llvm-objdump-20",
        "llvm-objdump-19",
        "llvm-objdump-18",
        "llvm-objdump-17",
        "objdump",
    ];
    let mut last_err = None;
    for tool in candidates {
        let mut cmd = Command::new(tool);
        cmd.arg("-d");
        if with_source {
            cmd.arg("-S");
        }
        cmd.arg(elf_path);
        match cmd.output() {
            Ok(out) => {
                if out.status.success() {
                    return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
                }
                let stderr = String::from_utf8_lossy(&out.stderr);
                last_err = Some(format!("{tool} failed:\n{stderr}"));
            }
            Err(e) => {
                if last_err.is_none() {
                    last_err = Some(format!("failed to launch '{tool}': {e}"));
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| "no 'llvm-objdump' or 'objdump' found on PATH".into()))
}

fn compute_test_build_cache_key(
    llvm_ir: &str,
    ld_text: &str,
    elf_path: &Path,
    filter: Option<&str>,
    opts: &CompileOptions,
) -> String {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in filter.unwrap_or("").as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    let base = compute_build_cache_key(llvm_ir, ld_text, elf_path, opts);
    format!("test:{base}:{h:016x}")
}

fn compute_build_cache_key(
    llvm_ir: &str,
    ld_text: &str,
    elf_path: &Path,
    opts: &CompileOptions,
) -> String {
    fn fnv1a_step(mut h: u64, bytes: &[u8]) -> u64 {
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x1000_0000_01b3);
        }
        h
    }
    let mut h1 = 0xcbf2_9ce4_8422_2325u64;
    let mut h2 = 0x8422_2325_cbf2_9ce4u64;
    let elf_str = elf_path.to_string_lossy();
    for piece in [
        elf_str.as_bytes(),
        b"\0",
        opts.board.target_triple.as_bytes(),
        opts.board.march.as_deref().unwrap_or("").as_bytes(),
        opts.board.mcpu.as_deref().unwrap_or("").as_bytes(),
        opts.board.mabi.as_deref().unwrap_or("").as_bytes(),
        opts.board.mcmodel.as_deref().unwrap_or("").as_bytes(),
        opts.opt.flag().as_bytes(),
        if opts.debug_info { b"dbg1" } else { b"dbg0" },
        b"\0",
        ld_text.as_bytes(),
        b"\0",
        llvm_ir.as_bytes(),
    ] {
        h1 = fnv1a_step(h1, piece);
        h2 = fnv1a_step(h2 ^ 0x9e37_79b9_7f4a_7c15, piece);
    }
    for flag in &opts.board.extra_clang_flags {
        h1 = fnv1a_step(h1, flag.as_bytes());
        h2 = fnv1a_step(h2 ^ 0x9e37_79b9_7f4a_7c15, flag.as_bytes());
    }
    for extra in &opts.extra_objects {
        let p_bytes = extra.to_string_lossy();
        h1 = fnv1a_step(h1, p_bytes.as_bytes());
        h2 = fnv1a_step(h2 ^ 0x9e37_79b9_7f4a_7c15, p_bytes.as_bytes());
        if let Ok(bytes) = fs::read(extra) {
            h1 = fnv1a_step(h1, &bytes);
            h2 = fnv1a_step(h2 ^ 0x9e37_79b9_7f4a_7c15, &bytes);
        }
    }
    format!("{h1:016x}{h2:016x}")
}
