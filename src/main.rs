use std::env;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process;

use mantle::driver::{
    CompileOptions, OptLevel, build_file, build_host_object, check_file_frontend_only,
    check_file_with_options, disasm_elf, test_file_filtered,
};
use mantle::fmt::format_source;
use mantle::layout::{BoardProfile, PrivilegeMode};
use mantle::lsp;
use mantle::objfmt::OutputFormat;
use mantle::project::{clean_project, load_manifest, scaffold_project};
use mantle::qemu;
use mantle::stack_audit::{StackUsage, format_size_json, format_size_report};
use mantle::svd::svd_to_mantle;

/// Writes formatted output to stdout. Returns `false` if stdout closed (`BrokenPipe`),
/// or exits with status `1` on any other I/O error.
fn write_stdout_fmt(args: fmt::Arguments<'_>) -> bool {
    let mut out = io::stdout().lock();
    match out.write_fmt(args).and_then(|()| out.flush()) {
        Ok(()) => true,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => false,
        Err(e) => {
            let _ = writeln!(io::stderr(), "error: failed writing to stdout: {e}");
            process::exit(1);
        }
    }
}

fn write_stderr_fmt(args: fmt::Arguments<'_>) {
    let mut err = io::stderr().lock();
    let _ = err.write_fmt(args).and_then(|()| err.flush());
}

macro_rules! out_print {
    ($($arg:tt)*) => {
        write_stdout_fmt(format_args!($($arg)*))
    };
}

macro_rules! out_println {
    ($($arg:tt)*) => {
        write_stdout_fmt(format_args!("{}\n", format_args!($($arg)*)))
    };
}

macro_rules! err_print {
    ($($arg:tt)*) => {
        write_stderr_fmt(format_args!($($arg)*))
    };
}

macro_rules! err_println {
    ($($arg:tt)*) => {
        write_stderr_fmt(format_args!("{}\n", format_args!($($arg)*)))
    };
}

fn usage_text() -> String {
    format!(
        r#"mantle — bare-metal systems programming language

USAGE:
    mantle <command> [file.mantle | project_dir | mantle.toml] [options]
    mantle init [--board <name>]
    mantle new <name> [--board <name>]
    mantle clean [project_dir]
    mantle fmt [--check] [file.mantle | dir ...]
    mantle lsp [--board <name>]
    mantle svd <file.svd> [-o <out.mantle>]

COMMANDS:
    check  [target]     Lex, parse, typecheck, and run static safety checks (or `--host`)
    build  [target]     Compile and link a freestanding ELF/BIN/HEX (or host `.o` with `--host`)
    run    [target]     Build and boot directly in QEMU (or custom target.runner)
    test   [target]     Build and run `@test` functions in QEMU (or natively with `--host`)
    size   [target]     Show Flash/RAM section sizes and call-graph `.stack_sizes` tree (`--json`)
    disasm [target]     Build and disassemble the linked ELF binary via llvm-objdump/objdump
    init                Initialize a Mantle project (`mantle.toml` + `src/main.mantle`) in `.`
    new    <name>       Create a new Mantle project directory with `mantle.toml` and starter code
    clean  [target]     Remove `.mantle/` build artifacts
    fmt    [paths...]   Format `.mantle` source files in-place (or verify with `--check`)
    lsp                 Run the Mantle Language Server over stdio (JSON-RPC 2.0)
    svd    <file.svd>   Generate Mantle `mmio` blocks, enums, and IRQ constants from CMSIS-SVD

    If [target] is omitted, Mantle looks for 'mantle.toml' in the current directory.

OPTIONS:
    --board <name>      Target board profile ({boards})
    --host              Compile/test natively on the host CPU (for 'test', 'build --format obj', 'check')
    --privilege <mode>  Target privilege mode (machine|supervisor on RISC-V, el1|el2 on AArch64)
    --opt <0|2|z>       Optimization level (default: 2)
    --format <elf|bin|hex|obj> Output format for 'build' (default: elf; 'obj' with --host)
    --json              For 'size': emit machine-readable JSON for CI tracking
    -g, --debug         Emit DWARF debug info (.debug_info / .debug_line)
    --gdb               For 'run': enable DWARF debug info and pause QEMU for GDB on tcp::1234 (-s -S)
    --emit-ll           Print generated LLVM IR (.ll)
    --emit-ld           Print generated linker script (.ld)
    --linker-script <p> Use a custom linker script instead of generating one
    --link-obj <path>   Link an additional .o/.a object or archive (repeatable)
    --filter <substr>   For 'test': run only '@test' functions matching substring
    -o <path>           Output path
    -V, --version       Print version information
    -h, --help          Show this help message"#,
        boards = BoardProfile::supported_names()
    )
}

fn print_usage() {
    let _ = out_println!("{}", usage_text());
}

fn print_usage_err() {
    err_println!("{}", usage_text());
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_usage();
        return;
    }
    if matches!(args[0].as_str(), "-V" | "--version" | "version") {
        let _ = out_println!("mantle {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    let cmd = args[0].as_str();
    if cmd == "svd" {
        run_svd_cmd(&args[1..]);
        return;
    }
    if cmd == "fmt" {
        run_fmt_cmd(&args[1..]);
        return;
    }
    if cmd == "init" {
        run_init_or_new_cmd(false, &args[1..]);
        return;
    }
    if cmd == "new" {
        run_init_or_new_cmd(true, &args[1..]);
        return;
    }
    if cmd == "clean" {
        run_clean_cmd(&args[1..]);
        return;
    }
    if cmd == "lsp" {
        run_lsp_cmd(&args[1..]);
        return;
    }
    if !matches!(cmd, "check" | "build" | "run" | "test" | "size" | "disasm") {
        err_println!("error: unknown command '{cmd}'\n");
        print_usage_err();
        process::exit(2);
    }

    let mut input: Option<PathBuf> = None;
    let mut cli_board: Option<BoardProfile> = None;
    let mut cli_host = false;
    let mut cli_privilege: Option<PrivilegeMode> = None;
    let mut cli_opt: Option<OptLevel> = None;
    let mut cli_format: Option<OutputFormat> = None;
    let mut cli_emit_ll = false;
    let mut cli_emit_ld = false;
    let mut cli_json = false;
    let mut cli_debug = false;
    let mut cli_gdb = false;
    let mut cli_linker_script: Option<PathBuf> = None;
    let mut cli_extra_objects: Vec<PathBuf> = Vec::new();
    let mut cli_filter: Option<String> = None;
    let mut cli_output: Option<PathBuf> = None;

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--board" => {
                i += 1;
                let Some(name) = args.get(i) else {
                    err_println!("error: --board requires a value");
                    process::exit(2);
                };
                match BoardProfile::from_name(name) {
                    Some(b) => cli_board = Some(b),
                    None => {
                        err_println!(
                            "error: unknown board '{name}' (supported: {})",
                            BoardProfile::supported_names()
                        );
                        process::exit(2);
                    }
                }
            }
            "--host" => cli_host = true,
            "--privilege" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    err_println!(
                        "error: --privilege requires a value (machine, supervisor, el1, el2)"
                    );
                    process::exit(2);
                };
                match PrivilegeMode::parse(val) {
                    Some(p) => cli_privilege = Some(p),
                    None => {
                        err_println!(
                            "error: invalid --privilege '{val}' (expected machine, supervisor, el1, el2, or default)"
                        );
                        process::exit(2);
                    }
                }
            }
            "--opt" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    err_println!("error: --opt requires a value (0, 2, or z)");
                    process::exit(2);
                };
                match OptLevel::parse(val) {
                    Some(o) => cli_opt = Some(o),
                    None => {
                        err_println!("error: invalid --opt '{val}' (expected 0, 2, or z)");
                        process::exit(2);
                    }
                }
            }
            "--format" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    err_println!("error: --format requires a value (elf, bin, hex, or obj)");
                    process::exit(2);
                };
                match OutputFormat::parse(val) {
                    Some(f) => cli_format = Some(f),
                    None => {
                        err_println!(
                            "error: invalid --format '{val}' (expected elf, bin, hex, or obj)"
                        );
                        process::exit(2);
                    }
                }
            }
            "--emit-ll" => cli_emit_ll = true,
            "--emit-ld" => cli_emit_ld = true,
            "--json" => cli_json = true,
            "-g" | "--debug" => cli_debug = true,
            "--gdb" => {
                cli_gdb = true;
                cli_debug = true;
            }
            "--linker-script" => {
                i += 1;
                let Some(p) = args.get(i) else {
                    err_println!("error: --linker-script requires a path");
                    process::exit(2);
                };
                cli_linker_script = Some(PathBuf::from(p));
            }
            "--link-obj" => {
                i += 1;
                let Some(p) = args.get(i) else {
                    err_println!("error: --link-obj requires a path");
                    process::exit(2);
                };
                cli_extra_objects.push(PathBuf::from(p));
            }
            "--filter" => {
                i += 1;
                let Some(f) = args.get(i) else {
                    err_println!("error: --filter requires a pattern");
                    process::exit(2);
                };
                cli_filter = Some(f.clone());
            }
            "-o" => {
                i += 1;
                let Some(p) = args.get(i) else {
                    err_println!("error: -o requires an output path");
                    process::exit(2);
                };
                cli_output = Some(PathBuf::from(p));
            }
            "-h" | "--help" => {
                print_usage();
                return;
            }
            other if other.starts_with('-') => {
                err_println!("error: unknown option '{other}'");
                process::exit(2);
            }
            path => {
                if input.is_some() {
                    err_println!("error: unexpected extra argument '{path}'");
                    process::exit(2);
                }
                input = Some(PathBuf::from(path));
            }
        }
        i += 1;
    }

    // Resolve target: explicit .mantle file, project directory, mantle.toml, or ./mantle.toml
    let (file, mut opts) = match input {
        None => {
            let manifest_path = PathBuf::from("mantle.toml");
            if !manifest_path.is_file() {
                err_println!(
                    "error: missing input file (<file.mantle>) and no 'mantle.toml' in current directory"
                );
                process::exit(2);
            }
            match load_manifest(&manifest_path) {
                Ok(m) => {
                    let o = m.to_compile_options();
                    (m.entry, o)
                }
                Err(e) => {
                    err_println!("error: {e}");
                    process::exit(1);
                }
            }
        }
        Some(p) if p.is_dir() => {
            let manifest_path = p.join("mantle.toml");
            match load_manifest(&manifest_path) {
                Ok(m) => {
                    let o = m.to_compile_options();
                    (m.entry, o)
                }
                Err(e) => {
                    err_println!("error: {e}");
                    process::exit(1);
                }
            }
        }
        Some(p) if p.file_name().and_then(|s| s.to_str()) == Some("mantle.toml") => {
            match load_manifest(&p) {
                Ok(m) => {
                    let o = m.to_compile_options();
                    (m.entry, o)
                }
                Err(e) => {
                    err_println!("error: {e}");
                    process::exit(1);
                }
            }
        }
        Some(p) => (p, CompileOptions::default()),
    };

    if cli_host {
        if !matches!(cmd, "check" | "build" | "test") {
            err_println!("error: --host is only supported with 'check', 'build', and 'test'");
            process::exit(2);
        }
        if cli_board.is_some() {
            err_println!("error: --host cannot be combined with --board");
            process::exit(2);
        }
        if cli_privilege.is_some() {
            err_println!("error: --host cannot be combined with --privilege");
            process::exit(2);
        }
        if cli_linker_script.is_some() || cli_emit_ld {
            err_println!(
                "error: --host does not use bare-metal linker scripts (--linker-script / --emit-ld)"
            );
            process::exit(2);
        }
        if cli_gdb {
            err_println!("error: --host cannot be combined with --gdb");
            process::exit(2);
        }
        if cmd == "build" {
            if let Some(f) = cli_format
                && f != OutputFormat::Obj
            {
                err_println!(
                    "error: --host build only supports '--format obj' (relocatable host object file)"
                );
                process::exit(2);
            }
            opts.format = OutputFormat::Obj;
        }
        let smp = opts.board.smp;
        opts.board = BoardProfile::host();
        opts.board.smp = smp;
        opts.host = true;
        opts.linker_script = None;
        opts.extra_objects = cli_extra_objects;
    } else {
        if let Some(b) = cli_board {
            opts.board = b;
        }
        if let Some(p) = cli_privilege {
            opts.board.privilege = p;
        }
        if let Err(e) = opts.board.validate_privilege() {
            err_println!("error: {e}");
            process::exit(2);
        }
        if let Some(f) = cli_format {
            opts.format = f;
        }
        if cmd == "build" && opts.format == OutputFormat::Obj {
            err_println!(
                "error: '--format obj' requires '--host' (e.g. 'mantle build --host --format obj <target> -o out.o')"
            );
            process::exit(2);
        }
        if let Some(ls) = cli_linker_script {
            opts.linker_script = Some(ls);
        }
        opts.extra_objects.extend(cli_extra_objects);
    }
    if let Some(o) = cli_opt {
        opts.opt = o;
    }
    opts.emit_ll = cli_emit_ll;
    opts.emit_ld = cli_emit_ld;
    opts.debug_info = cli_debug;
    if let Some(out) = cli_output {
        opts.output = Some(out);
    }

    match cmd {
        "check" => {
            if opts.emit_ll {
                match check_file_with_options(&file, &opts) {
                    Ok(out) => {
                        if out_println!("{}", out.llvm_ir) {
                            err_println!("ok: '{}' passed all Mantle checks", file.display());
                        }
                    }
                    Err(err) => {
                        err_print!("{err}");
                        process::exit(1);
                    }
                }
            } else {
                match check_file_frontend_only(&file, &opts) {
                    Ok(_) => {
                        err_println!("ok: '{}' passed all Mantle checks", file.display());
                    }
                    Err(err) => {
                        err_print!("{err}");
                        process::exit(1);
                    }
                }
            }
        }
        "build" => {
            if opts.host {
                match build_host_object(&file, &opts) {
                    Ok(out) => {
                        err_println!(
                            "built host object '{}' ({} B, target {})",
                            out.obj_path.display(),
                            out.obj_bytes,
                            out.target_triple,
                        );
                    }
                    Err(err) => {
                        err_println!("{err}");
                        process::exit(1);
                    }
                }
            } else {
                match build_file(&file, &opts) {
                    Ok(out) => {
                        let stack_summary = match &out.audit.stack {
                            StackUsage::Bounded {
                                max_bytes,
                                main_bytes,
                                budget_bytes,
                                irq_layers,
                                ..
                            } => {
                                if irq_layers.is_empty() {
                                    format!("max stack {max_bytes}/{budget_bytes} B")
                                } else {
                                    let irq_sum: u64 =
                                        irq_layers.iter().map(|l| l.total_bytes).sum();
                                    format!(
                                        "max stack {max_bytes}/{budget_bytes} B ({main_bytes} B main + {irq_sum} B @irq)"
                                    )
                                }
                            }
                            StackUsage::Unbounded { .. } => {
                                "stack unbounded (@allow(recursion))".into()
                            }
                        };
                        err_println!(
                            "built '{}' (.text {} B, output {} B, entry 0x{:08x}, {})",
                            out.artifact_path.display(),
                            out.audit.text_bytes,
                            out.artifact_bytes,
                            out.entry_addr,
                            stack_summary,
                        );
                    }
                    Err(err) => {
                        err_println!("{err}");
                        process::exit(1);
                    }
                }
            }
        }
        "run" => match build_file(&file, &opts) {
            Ok(out) => {
                if cli_gdb {
                    err_println!(
                        "GDB stub listening on tcp::1234 — connect with:\n  gdb {} -ex 'target remote :1234'",
                        out.elf_path.display()
                    );
                }
                match qemu::run_interactive_gdb(&opts.board, &out.elf_path, cli_gdb) {
                    Ok(code) => process::exit(code),
                    Err(err) => {
                        err_println!("error: {err}");
                        process::exit(1);
                    }
                }
            }
            Err(err) => {
                err_println!("{err}");
                process::exit(1);
            }
        },
        "size" => match build_file(&file, &opts) {
            Ok(out) => {
                if cli_json {
                    let _ = out_print!("{}", format_size_json(&opts.board, &out.audit));
                } else {
                    let _ = out_print!("{}", format_size_report(&opts.board, &out.audit));
                }
            }
            Err(err) => {
                err_println!("{err}");
                process::exit(1);
            }
        },
        "disasm" => match build_file(&file, &opts) {
            Ok(out) => match disasm_elf(&out.elf_path, opts.debug_info) {
                Ok(text) => {
                    let _ = out_print!("{text}");
                }
                Err(err) => {
                    err_println!("error: {err}");
                    process::exit(1);
                }
            },
            Err(err) => {
                err_println!("{err}");
                process::exit(1);
            }
        },
        "test" => match test_file_filtered(&file, &opts, cli_filter.as_deref()) {
            Ok(report) => {
                let mut stdout_open = out_println!("running {} tests", report.cases.len());
                for c in &report.cases {
                    if !stdout_open {
                        break;
                    }
                    stdout_open = if c.passed {
                        out_println!("test {} ... ok", c.name)
                    } else if let Some(detail) = &c.detail {
                        out_println!("test {} ... FAILED ({detail})", c.name)
                    } else {
                        out_println!("test {} ... FAILED", c.name)
                    };
                }
                if stdout_open {
                    let _ = out_println!(
                        "\ntest result: {}. {} passed; {} failed",
                        if report.failed == 0 { "ok" } else { "FAILED" },
                        report.passed,
                        report.failed
                    );
                }
                if report.failed > 0 {
                    process::exit(1);
                }
            }
            Err(err) => {
                err_println!("error: {err}");
                process::exit(1);
            }
        },
        _ => unreachable!(),
    }
}

fn run_svd_cmd(args: &[String]) {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-o" => {
                i += 1;
                let Some(p) = args.get(i) else {
                    err_println!("error: -o requires an output path");
                    process::exit(2);
                };
                output = Some(PathBuf::from(p));
            }
            "-h" | "--help" => {
                print_usage();
                return;
            }
            other if other.starts_with('-') => {
                err_println!("error: unknown option '{other}'");
                process::exit(2);
            }
            p => {
                if input.is_some() {
                    err_println!("error: unexpected extra argument '{p}'");
                    process::exit(2);
                }
                input = Some(PathBuf::from(p));
            }
        }
        i += 1;
    }
    let Some(svd_path) = input else {
        err_println!("error: missing SVD input file (<file.svd>)");
        process::exit(2);
    };
    let xml = match fs::read_to_string(&svd_path) {
        Ok(s) => s,
        Err(e) => {
            err_println!("error: failed to read '{}': {e}", svd_path.display());
            process::exit(1);
        }
    };
    match svd_to_mantle(&xml) {
        Ok(generated) => {
            if let Some(out_path) = output {
                if let Err(e) = fs::write(&out_path, generated) {
                    err_println!("error: failed to write '{}': {e}", out_path.display());
                    process::exit(1);
                }
                err_println!("generated '{}'", out_path.display());
            } else {
                let _ = out_print!("{generated}");
            }
        }
        Err(e) => {
            err_println!("error: {e}");
            process::exit(1);
        }
    }
}

fn collect_mantle_files(path: &std::path::Path, out: &mut Vec<PathBuf>) {
    if path.is_file() {
        if path.extension().and_then(|s| s.to_str()) == Some("mantle") {
            out.push(path.to_path_buf());
        }
    } else if path.is_dir()
        && let Ok(entries) = fs::read_dir(path)
    {
        for entry in entries.flatten() {
            let p = entry.path();
            let name = entry.file_name();
            if name == ".git" || name == ".mantle" || name == "target" {
                continue;
            }
            collect_mantle_files(&p, out);
        }
    }
}

fn run_fmt_cmd(args: &[String]) {
    let mut check_only = false;
    let mut targets: Vec<PathBuf> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--check" => check_only = true,
            "-h" | "--help" => {
                print_usage();
                return;
            }
            other if other.starts_with('-') => {
                err_println!("error: unknown option '{other}'");
                process::exit(2);
            }
            p => targets.push(PathBuf::from(p)),
        }
    }
    if targets.is_empty() {
        targets.push(PathBuf::from("."));
    }

    let mut files = Vec::new();
    for t in &targets {
        if t.is_file() {
            files.push(t.clone());
        } else if t.is_dir() {
            collect_mantle_files(t, &mut files);
        } else {
            err_println!("error: path '{}' not found", t.display());
            process::exit(1);
        }
    }
    files.sort();
    if files.is_empty() {
        err_println!("no '.mantle' files found");
        return;
    }

    let mut unformatted = 0usize;
    for path in &files {
        let src = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                err_println!("error: failed to read '{}': {e}", path.display());
                process::exit(1);
            }
        };
        match format_source(&src) {
            Ok(formatted) => {
                if formatted != src {
                    unformatted += 1;
                    if check_only {
                        err_println!("would reformat '{}'", path.display());
                    } else if let Err(e) = fs::write(path, formatted) {
                        err_println!("error: failed to write '{}': {e}", path.display());
                        process::exit(1);
                    }
                }
            }
            Err(e) => {
                err_println!("error formatting '{}':\n{e}", path.display());
                process::exit(1);
            }
        }
    }
    if check_only && unformatted > 0 {
        process::exit(1);
    }
}

fn run_lsp_cmd(args: &[String]) {
    let mut board = BoardProfile::riscv64_qemu_virt();
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--board" => {
                i += 1;
                let Some(name) = args.get(i) else {
                    err_println!("error: --board requires a value");
                    process::exit(2);
                };
                match BoardProfile::from_name(name) {
                    Some(b) => board = b,
                    None => {
                        err_println!(
                            "error: unknown board '{name}' (supported: {})",
                            BoardProfile::supported_names()
                        );
                        process::exit(2);
                    }
                }
            }
            "--stdio" => {}
            "-h" | "--help" => {
                print_usage();
                return;
            }
            other => {
                err_println!("error: unknown option '{other}'");
                process::exit(2);
            }
        }
        i += 1;
    }
    if let Err(e) = lsp::run_stdio(board) {
        if e.kind() == io::ErrorKind::BrokenPipe {
            return;
        }
        err_println!("lsp error: {e}");
        process::exit(1);
    }
}

fn run_init_or_new_cmd(is_new: bool, args: &[String]) {
    let mut board = BoardProfile::riscv64_qemu_virt();
    let mut name_arg: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--board" => {
                i += 1;
                let Some(bname) = args.get(i) else {
                    err_println!("error: --board requires a value");
                    process::exit(2);
                };
                match BoardProfile::from_name(bname) {
                    Some(b) => board = b,
                    None => {
                        err_println!(
                            "error: unknown board '{bname}' (supported: {})",
                            BoardProfile::supported_names()
                        );
                        process::exit(2);
                    }
                }
            }
            "-h" | "--help" => {
                print_usage();
                return;
            }
            other if other.starts_with('-') => {
                err_println!("error: unknown option '{other}'");
                process::exit(2);
            }
            pos => {
                if name_arg.is_some() {
                    err_println!("error: unexpected extra argument '{pos}'");
                    process::exit(2);
                }
                name_arg = Some(pos.to_owned());
            }
        }
        i += 1;
    }

    let (dir, pkg_name) = if is_new {
        let Some(n) = name_arg else {
            err_println!("error: 'mantle new' requires a project name (e.g. 'mantle new blinky')");
            process::exit(2);
        };
        let d = PathBuf::from(&n);
        let pname = d
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("mantle_app")
            .to_owned();
        (d, pname)
    } else {
        let d = name_arg
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let pname = fs::canonicalize(&d)
            .ok()
            .and_then(|c| c.file_name().map(|s| s.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "mantle_app".to_owned());
        (d, pname)
    };

    if let Err(e) = scaffold_project(&dir, &pkg_name, &board) {
        err_println!("error: {e}");
        process::exit(1);
    }
    err_println!(
        "created Mantle project '{pkg_name}' in '{}' (board: {})",
        dir.display(),
        board.name
    );
}

fn run_clean_cmd(args: &[String]) {
    let mut target: Option<PathBuf> = None;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                print_usage();
                return;
            }
            other if other.starts_with('-') => {
                err_println!("error: unknown option '{other}'");
                process::exit(2);
            }
            p => {
                if target.is_some() {
                    err_println!("error: unexpected extra argument '{p}'");
                    process::exit(2);
                }
                target = Some(PathBuf::from(p));
            }
        }
    }
    match clean_project(target.as_deref()) {
        Ok(dir) => err_println!("cleaned '{}'", dir.display()),
        Err(e) => {
            err_println!("error: {e}");
            process::exit(1);
        }
    }
}
