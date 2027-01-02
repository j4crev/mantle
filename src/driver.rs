use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::ast::{Ast, Item, ModuleId, ModuleImport};
use crate::codegen_llvm::{
    CodegenOptions, emit_llvm_ir_with_options, emit_test_llvm_ir_with_options, validate_host_mir,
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

/// Default timeout (in seconds) for `mantle test` runners (QEMU and `--host`).
pub const DEFAULT_TEST_TIMEOUT_SECS: u64 = 30;

#[derive(Debug, Clone)]
pub struct CompileOptions {
    pub board: BoardProfile,
    pub opt: OptLevel,
    pub format: OutputFormat,
    pub host: bool,
    pub emit_ll: bool,
    pub emit_ld: bool,
    pub debug_info: bool,
    pub output: Option<PathBuf>,
    pub build_dir: PathBuf,
    pub linker_script: Option<PathBuf>,
    pub extra_objects: Vec<PathBuf>,
    pub package_roots: HashMap<String, PathBuf>,
    pub test_timeout: Duration,
}

impl Default for CompileOptions {
    fn default() -> Self {
        Self {
            board: BoardProfile::riscv64_qemu_virt(),
            opt: OptLevel::O2,
            format: OutputFormat::Elf,
            host: false,
            emit_ll: false,
            emit_ld: false,
            debug_info: false,
            output: None,
            build_dir: PathBuf::from(".mantle/build"),
            linker_script: None,
            extra_objects: Vec::new(),
            package_roots: HashMap::new(),
            test_timeout: Duration::from_secs(DEFAULT_TEST_TIMEOUT_SECS),
        }
    }
}

#[derive(Debug)]
pub struct HostBuildOutput {
    pub obj_path: PathBuf,
    pub obj_bytes: usize,
    pub ll_path: PathBuf,
    pub target_triple: String,
}

fn effective_board(opts: &CompileOptions) -> BoardProfile {
    if opts.host {
        if opts.board.name == "host" {
            opts.board.clone()
        } else {
            let mut b = BoardProfile::host();
            b.smp = opts.board.smp;
            b
        }
    } else {
        opts.board.clone()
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
            host_mode: false,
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
    check_file_inner(path, board, false, false, true, false, &empty)
}

pub fn check_file_with_options(path: &Path, opts: &CompileOptions) -> Result<CheckOutput, String> {
    let board = effective_board(opts);
    let validate_builtin =
        !opts.host && opts.linker_script.is_none() && opts.extra_objects.is_empty();
    check_file_inner(
        path,
        &board,
        opts.opt == OptLevel::Oz,
        opts.debug_info,
        validate_builtin,
        opts.host,
        &opts.package_roots,
    )
}

pub fn check_file_with_debug(
    path: &Path,
    board: &BoardProfile,
    debug_info: bool,
) -> Result<CheckOutput, String> {
    let empty = HashMap::new();
    check_file_inner(path, board, false, debug_info, true, false, &empty)
}

/// Runs lex -> parse -> semantic & bare-metal safety checks without lowering MIR or emitting LLVM IR.
/// Used by `mantle check` when `--emit-ll` is not requested (3x+ faster on large codebases).
/// When `opts.host` is enabled, also lowers MIR and validates host-mode guardrails (`E0801`).
pub fn check_file_frontend_only(path: &Path, opts: &CompileOptions) -> Result<Diagnostics, String> {
    let board = effective_board(opts);
    let validate_builtin =
        !opts.host && opts.linker_script.is_none() && opts.extra_objects.is_empty();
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

    let builtin_syms = validate_builtin.then(|| board.builtin_linker_symbols());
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
    if opts.host {
        let mir = lower(&ast, &checked, &interner);
        validate_host_mir(&mir, false, None, &mut diags);
        if diags.has_errors() {
            return Err(diags.render_all_with_files(&files));
        }
    }
    if diags.has_warnings() {
        write_stderr_quiet(&diags.render_all_with_files(&files));
    }
    Ok(diags)
}

#[allow(clippy::too_many_arguments)]
fn check_file_inner(
    path: &Path,
    board: &BoardProfile,
    opt_for_size: bool,
    debug_info: bool,
    validate_builtin_linker_symbols: bool,
    host_mode: bool,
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

    let mir = lower(&ast, &checked, &interner);
    if host_mode {
        validate_host_mir(&mir, false, None, &mut diags);
        if diags.has_errors() {
            return Err(diags.render_all_with_files(&files));
        }
    }
    if diags.has_warnings() {
        write_stderr_quiet(&diags.render_all_with_files(&files));
    }

    let llvm_ir = emit_llvm_ir_with_options(
        &mir,
        &board.target_triple,
        board.ptr_bits,
        !host_mode && board.flash_origin.is_some(),
        CodegenOptions {
            opt_for_size,
            elide_empty_reset_sections: !host_mode && validate_builtin_linker_symbols,
            pvh_boot: !host_mode && board.pvh_boot,
            privilege: board.privilege,
            smp: board.smp,
            host_mode,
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
        OutputFormat::Obj => {
            return Err(
                "'--format obj' requires '--host' (use 'mantle build --host --format obj <target> -o out.o')"
                    .to_owned(),
            );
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

/// Compiles a Mantle file or project into a relocatable native host object file (`.o`) for
/// linking into external C/Rust/Blood model checkers and test harnesses (`mantle build --host --format obj`).
/// Rejects bare-metal-only constructs (`E0801`) and skips bare-metal linker scripts and ELF audits.
pub fn build_host_object(path: &Path, opts: &CompileOptions) -> Result<HostBuildOutput, String> {
    let mut host_opts = opts.clone();
    host_opts.host = true;
    host_opts.format = OutputFormat::Obj;
    let board = effective_board(&host_opts);
    host_opts.board = board.clone();

    let checked = check_file_with_options(path, &host_opts)?;

    fs::create_dir_all(&host_opts.build_dir).map_err(|e| {
        format!(
            "failed to create build directory '{}': {e}",
            host_opts.build_dir.display()
        )
    })?;

    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("mantle_out");

    let ll_path = host_opts.build_dir.join(format!("{stem}_host.ll"));
    let obj_path = host_opts
        .output
        .clone()
        .unwrap_or_else(|| host_opts.build_dir.join(format!("{stem}_host.o")));

    let cache_key = compute_host_cache_key(
        "host-obj",
        &checked.llvm_ir,
        "",
        &obj_path,
        None,
        &board.target_triple,
        &host_opts,
    );
    let cache_path = host_opts
        .build_dir
        .join(format!("{stem}_host_obj.mantle.hash"));
    let cache_hit = obj_path.is_file()
        && fs::read_to_string(&cache_path)
            .map(|s| s.trim() == cache_key)
            .unwrap_or(false);

    if !cache_hit || host_opts.emit_ll {
        fs::write(&ll_path, &checked.llvm_ir)
            .map_err(|e| format!("failed to write '{}': {e}", ll_path.display()))?;
    }
    if host_opts.emit_ll {
        write_stdout_quiet(&format!(
            "--- {} ---\n{}\n",
            ll_path.display(),
            checked.llvm_ir
        ))?;
    }

    if !cache_hit {
        if let Some(parent) = obj_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create '{}': {e}", parent.display()))?;
        }
        let mut clang_cmd = Command::new("clang");
        clang_cmd
            .arg(format!("--target={}", board.target_triple))
            .arg(host_opts.opt.flag())
            .arg("-fPIC")
            .arg("-Wno-override-module");
        if host_opts.debug_info {
            clang_cmd.arg("-g");
        }
        let clang_out = clang_cmd
            .arg("-c")
            .arg(&ll_path)
            .arg("-o")
            .arg(&obj_path)
            .output()
            .map_err(|e| format!("failed to run 'clang' (is clang installed on PATH?): {e}"))?;
        if !clang_out.status.success() {
            let stderr = String::from_utf8_lossy(&clang_out.stderr);
            return Err(format!("clang host object compilation failed:\n{stderr}"));
        }
        let _ = fs::write(&cache_path, &cache_key);
    }

    let obj_bytes = fs::metadata(&obj_path)
        .map_err(|e| format!("failed to stat '{}': {e}", obj_path.display()))?
        .len() as usize;

    Ok(HostBuildOutput {
        obj_path,
        obj_bytes,
        ll_path,
        target_triple: board.target_triple,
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

/// Outcome of running a package's tests when zero matching `@test` functions may be allowed
/// (e.g. across workspace members containing library-only packages).
#[derive(Debug, Clone)]
pub enum TestRunOutcome {
    Ran(TestRunReport),
    NoTests,
}

/// Compiles all `@test` functions in `path` into a freestanding QEMU test runner, executes them
/// headlessly, and returns per-test pass/fail results.
pub fn test_file(path: &Path, opts: &CompileOptions) -> Result<TestRunReport, String> {
    test_file_filtered(path, opts, None)
}

/// Like `test_file`, optionally running only `@test` functions whose name contains `filter`.
/// When `opts.host` is `true`, compiles and executes tests natively on the host instead of QEMU.
pub fn test_file_filtered(
    path: &Path,
    opts: &CompileOptions,
    filter: Option<&str>,
) -> Result<TestRunReport, String> {
    match test_file_filtered_allow_empty(path, opts, filter)? {
        TestRunOutcome::Ran(report) => Ok(report),
        TestRunOutcome::NoTests => {
            if let Some(flt) = filter {
                Err(format!(
                    "no '@test' functions matching '{flt}' found in '{}'",
                    path.display()
                ))
            } else {
                Err(format!(
                    "no '@test' functions found in '{}'",
                    path.display()
                ))
            }
        }
    }
}

/// Like `test_file_filtered`, but returns `Ok(TestRunOutcome::NoTests)` instead of an error
/// when the target compiles cleanly and contains zero matching `@test` functions.
pub fn test_file_filtered_allow_empty(
    path: &Path,
    opts: &CompileOptions,
    filter: Option<&str>,
) -> Result<TestRunOutcome, String> {
    if opts.host {
        return test_file_host_filtered_allow_empty(path, opts, filter);
    }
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
        return Ok(TestRunOutcome::NoTests);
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
            host_mode: false,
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

    let res = qemu::run_captured_test(&opts.board, &elf_path, opts.test_timeout)?;
    Ok(TestRunOutcome::Ran(parse_test_report(res.stdout)))
}

/// Compiles all `@test` and `@test(should_trap)` functions in `path` into a native host
/// executable with a minimal POSIX signal-handling C harness (`sigaction` + `sigsetjmp`/`siglongjmp`),
/// executes them directly on the host CPU without QEMU, and returns per-test results.
pub fn test_file_host_filtered(
    path: &Path,
    opts: &CompileOptions,
    filter: Option<&str>,
) -> Result<TestRunReport, String> {
    match test_file_host_filtered_allow_empty(path, opts, filter)? {
        TestRunOutcome::Ran(report) => Ok(report),
        TestRunOutcome::NoTests => {
            if let Some(flt) = filter {
                Err(format!(
                    "no '@test' functions matching '{flt}' found in '{}'",
                    path.display()
                ))
            } else {
                Err(format!(
                    "no '@test' functions found in '{}'",
                    path.display()
                ))
            }
        }
    }
}

fn test_file_host_filtered_allow_empty(
    path: &Path,
    opts: &CompileOptions,
    filter: Option<&str>,
) -> Result<TestRunOutcome, String> {
    let mut host_opts = opts.clone();
    host_opts.host = true;
    let board = effective_board(&host_opts);
    host_opts.board = board.clone();

    let mut files = FileMap::new();
    let mut diags = Diagnostics::new();
    let mut interner = Interner::new();
    let mut ast = Ast::new();
    let mut loaded: HashMap<PathBuf, ModuleId> = HashMap::new();

    load_module_recursive(
        path,
        true,
        &host_opts.package_roots,
        &mut files,
        &mut interner,
        &mut ast,
        &mut diags,
        &mut loaded,
    )?;

    if diags.has_errors() {
        return Err(diags.render_all_with_files(&files));
    }

    let checked = check_with_full_options(
        &mut ast,
        &interner,
        board.ptr_bits,
        board.has_fpu,
        board.smp,
        None,
        &mut diags,
    );
    if diags.has_errors() {
        return Err(diags.render_all_with_files(&files));
    }

    let mir = lower(&ast, &checked, &interner);
    let tests: Vec<(String, bool)> = mir
        .functions
        .iter()
        .filter(|f| f.meta.is_test && filter.is_none_or(|flt| f.name.contains(flt)))
        .map(|f| (f.name.clone(), f.meta.test_should_trap))
        .collect();
    if tests.is_empty() {
        return Ok(TestRunOutcome::NoTests);
    }

    validate_host_mir(&mir, true, filter, &mut diags);
    if diags.has_errors() {
        return Err(diags.render_all_with_files(&files));
    }
    if diags.has_warnings() {
        write_stderr_quiet(&diags.render_all_with_files(&files));
    }

    let llvm_ir = emit_test_llvm_ir_with_options(
        &mir,
        &board.target_triple,
        board.ptr_bits,
        false,
        CodegenOptions {
            opt_for_size: host_opts.opt == OptLevel::Oz,
            elide_empty_reset_sections: false,
            pvh_boot: false,
            privilege: board.privilege,
            smp: board.smp,
            host_mode: true,
        },
        host_opts.debug_info.then_some(&files),
        &files,
        filter,
    );

    let harness_c = generate_host_test_harness_c(&tests);

    fs::create_dir_all(&host_opts.build_dir).map_err(|e| {
        format!(
            "failed to create build directory '{}': {e}",
            host_opts.build_dir.display()
        )
    })?;

    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("mantle_test");
    let ll_path = host_opts.build_dir.join(format!("{stem}_host_test.ll"));
    let harness_path = host_opts.build_dir.join(format!("{stem}_host_harness.c"));
    let obj_path = host_opts.build_dir.join(format!("{stem}_host_test.o"));
    let bin_path = host_opts
        .output
        .clone()
        .unwrap_or_else(|| host_opts.build_dir.join(format!("{stem}_host_test")));

    let cache_key = compute_host_cache_key(
        "host-test",
        &llvm_ir,
        &harness_c,
        &bin_path,
        filter,
        &board.target_triple,
        &host_opts,
    );
    let cache_path = host_opts
        .build_dir
        .join(format!("{stem}_host_test.mantle.hash"));
    let cache_hit = bin_path.is_file()
        && fs::read_to_string(&cache_path)
            .map(|s| s.trim() == cache_key)
            .unwrap_or(false);

    if !cache_hit || host_opts.emit_ll {
        fs::write(&ll_path, &llvm_ir)
            .map_err(|e| format!("failed to write '{}': {e}", ll_path.display()))?;
    }
    if !cache_hit {
        fs::write(&harness_path, &harness_c)
            .map_err(|e| format!("failed to write '{}': {e}", harness_path.display()))?;
    }
    if host_opts.emit_ll {
        write_stdout_quiet(&format!("--- {} ---\n{}\n", ll_path.display(), llvm_ir))?;
    }

    if !cache_hit {
        if let Some(parent) = bin_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create '{}': {e}", parent.display()))?;
        }

        // Step 1: Compile Mantle LLVM IR (.ll) -> relocatable host object (.o)
        let mut clang_obj = Command::new("clang");
        clang_obj
            .arg(format!("--target={}", board.target_triple))
            .arg(host_opts.opt.flag())
            .arg("-fPIC")
            .arg("-Wno-override-module");
        if host_opts.debug_info {
            clang_obj.arg("-g");
        }
        let obj_out = clang_obj
            .arg("-c")
            .arg(&ll_path)
            .arg("-o")
            .arg(&obj_path)
            .output()
            .map_err(|e| format!("failed to run 'clang' (is clang installed on PATH?): {e}"))?;
        if !obj_out.status.success() {
            let stderr = String::from_utf8_lossy(&obj_out.stderr);
            return Err(format!("clang host test codegen failed:\n{stderr}"));
        }

        // Step 2: Compile tiny POSIX harness + link with host libc into native executable
        let mut clang_link = Command::new("clang");
        clang_link
            .arg(format!("--target={}", board.target_triple))
            .arg(host_opts.opt.flag());
        if host_opts.debug_info {
            clang_link.arg("-g");
        }
        clang_link.arg(&harness_path).arg(&obj_path);
        for extra in &host_opts.extra_objects {
            clang_link.arg(extra);
        }
        let link_out = clang_link
            .arg("-o")
            .arg(&bin_path)
            .output()
            .map_err(|e| format!("failed to run 'clang' (is clang installed on PATH?): {e}"))?;
        if !link_out.status.success() {
            let stderr = String::from_utf8_lossy(&link_out.stderr);
            return Err(format!("clang host test linking failed:\n{stderr}"));
        }

        let _ = fs::write(&cache_path, &cache_key);
    }

    let (stdout, stderr) = run_host_binary_captured(&bin_path, host_opts.test_timeout)?;
    let report = parse_test_report(stdout);
    if report.cases.is_empty() && !stderr.trim().is_empty() {
        return Err(format!(
            "host test runner '{}' produced no test results:\n{stderr}",
            bin_path.display()
        ));
    }
    Ok(TestRunOutcome::Ran(report))
}

fn generate_host_test_harness_c(tests: &[(String, bool)]) -> String {
    let mut c = String::with_capacity(2048 + tests.len() * 96);
    c.push_str(
        r#"/* Auto-generated by Mantle (`mantle test --host`) */
#define _POSIX_C_SOURCE 200809L
#include <setjmp.h>
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <unistd.h>

static sigjmp_buf __mantle_host_jmpbuf;
static volatile sig_atomic_t __mantle_host_in_test = 0;

static void __mantle_host_write_all(const char *buf, size_t len) {
    while (len > 0) {
        ssize_t n = write(STDOUT_FILENO, buf, len);
        if (n <= 0) break;
        buf += (size_t)n;
        len -= (size_t)n;
    }
}

void __mantle_test_fail(const char *msg, size_t len) {
    __mantle_host_write_all(msg, len);
    if (__mantle_host_in_test) {
        __mantle_host_in_test = 0;
        siglongjmp(__mantle_host_jmpbuf, 2);
    }
    _exit(1);
}

static void __mantle_host_sig_handler(int sig) {
    if (__mantle_host_in_test) {
        __mantle_host_in_test = 0;
        siglongjmp(__mantle_host_jmpbuf, 1);
    }
    signal(sig, SIG_DFL);
    raise(sig);
}

static void __mantle_host_install_signals(void) {
    struct sigaction sa;
    sa.sa_handler = __mantle_host_sig_handler;
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = 0;
    sigaction(SIGILL, &sa, NULL);
    sigaction(SIGTRAP, &sa, NULL);
    sigaction(SIGFPE, &sa, NULL);
    sigaction(SIGABRT, &sa, NULL);
    sigaction(SIGBUS, &sa, NULL);
    sigaction(SIGSEGV, &sa, NULL);
}

static int __mantle_host_invoke_test(void (*fn)(void)) {
    int rc = sigsetjmp(__mantle_host_jmpbuf, 1);
    if (rc == 0) {
        __mantle_host_in_test = 1;
        fn();
        __mantle_host_in_test = 0;
    }
    return rc;
}

"#,
    );

    for (name, _) in tests {
        writeln!(c, "extern void {name}(void);").unwrap();
    }
    c.push_str(
        r#"
struct __mantle_host_test_case {
    const char *name;
    void (*fn)(void);
    int should_trap;
};

static const struct __mantle_host_test_case __mantle_host_tests[] = {
"#,
    );
    for (name, should_trap) in tests {
        let trap_flag = if *should_trap { 1 } else { 0 };
        writeln!(c, "    {{ \"{name}\", {name}, {trap_flag} }},").unwrap();
    }
    c.push_str(
        r#"};

int main(void) {
    __mantle_host_install_signals();
    int failed = 0;
    size_t count = sizeof(__mantle_host_tests) / sizeof(__mantle_host_tests[0]);
    for (size_t i = 0; i < count; i++) {
        const char *name = __mantle_host_tests[i].name;
        int should_trap = __mantle_host_tests[i].should_trap;
        printf("[mantle-test] RUN %s\n", name);
        fflush(stdout);

        int rc = __mantle_host_invoke_test(__mantle_host_tests[i].fn);
        if (rc == 1) {
            printf("[mantle-test] TRAP\n");
            fflush(stdout);
        }
        int ok = should_trap ? (rc != 0) : (rc == 0);
        if (ok) {
            printf("[mantle-test] PASS %s\n", name);
        } else {
            if (should_trap) {
                printf("[mantle-test] NO_TRAP\n");
            }
            printf("[mantle-test] FAIL %s\n", name);
            failed++;
        }
        fflush(stdout);
    }
    printf("[mantle-test] DONE\n");
    fflush(stdout);
    return failed == 0 ? 0 : 1;
}
"#,
    );
    c
}

fn run_host_binary_captured(
    bin_path: &Path,
    timeout: Duration,
) -> Result<(String, String), String> {
    let mut child = Command::new(bin_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            format!(
                "failed to execute host test binary '{}': {e}",
                bin_path.display()
            )
        })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut r) = stdout_pipe {
            let _ = r.read_to_string(&mut s);
        }
        s
    });
    let err_handle = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut r) = stderr_pipe {
            let _ = r.read_to_string(&mut s);
        }
        s
    });

    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_handle.join();
                    let _ = err_handle.join();
                    return Err(format!(
                        "host test runner timed out after {:.1}s running '{}'",
                        timeout.as_secs_f64(),
                        bin_path.display()
                    ));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(format!("failed waiting on host test runner: {e}")),
        }
    }

    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    Ok((stdout, stderr))
}

fn parse_test_report(stdout: String) -> TestRunReport {
    let mut cases: Vec<TestCaseResult> = Vec::new();
    let mut cur_name: Option<String> = None;
    let mut cur_detail: Option<String> = None;

    for raw_line in stdout.lines() {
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
    TestRunReport {
        cases,
        passed,
        failed,
        raw_stdout: stdout,
    }
}

fn compute_host_cache_key(
    kind: &str,
    llvm_ir: &str,
    harness_c: &str,
    out_path: &Path,
    filter: Option<&str>,
    target_triple: &str,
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
    let out_str = out_path.to_string_lossy();
    for piece in [
        kind.as_bytes(),
        b"\0",
        out_str.as_bytes(),
        b"\0",
        target_triple.as_bytes(),
        b"\0",
        opts.opt.flag().as_bytes(),
        if opts.debug_info { b"dbg1" } else { b"dbg0" },
        b"\0",
        filter.unwrap_or("").as_bytes(),
        b"\0",
        harness_c.as_bytes(),
        b"\0",
        llvm_ir.as_bytes(),
    ] {
        h1 = fnv1a_step(h1, piece);
        h2 = fnv1a_step(h2 ^ 0x9e37_79b9_7f4a_7c15, piece);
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
    format!("{kind}:{h1:016x}{h2:016x}")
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
