use std::env;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use mantle::driver::{
    BuildOutput, CompileOptions, HostBuildOutput, OptLevel, TestRunOutcome, build_file,
    build_host_object, check_file_frontend_only, check_file_with_options, disasm_elf,
    test_file_filtered, test_file_filtered_allow_empty,
};
use mantle::fmt::format_source;
use mantle::layout::{BoardProfile, PrivilegeMode};
use mantle::lsp;
use mantle::objfmt::OutputFormat;
use mantle::project::{
    LoadedManifest, ProjectManifest, WorkspaceManifest, WorkspaceMember, clean_project,
    clean_workspace, find_ancestor_workspace, load_manifest, load_project_or_workspace,
    load_workspace, manifest_has_workspace, scaffold_project,
};
use mantle::qemu;
use mantle::stack_audit::{
    StackUsage, format_size_json, format_size_report, format_workspace_size_json,
};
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
    mantle clean [project_dir | workspace_dir] [--workspace] [-p <member>]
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
    clean  [target]     Remove `.mantle/` build artifacts (supports workspaces)
    fmt    [paths...]   Format `.mantle` source files in-place (or verify with `--check`)
    lsp                 Run the Mantle Language Server over stdio (JSON-RPC 2.0)
    svd    <file.svd>   Generate Mantle `mmio` blocks, enums, and IRQ constants from CMSIS-SVD

    If [target] is omitted, Mantle looks for 'mantle.toml' in the current directory.
    If 'mantle.toml' contains `[workspace]`, `check`/`build`/`test`/`size`/`clean` run across members.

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
    --timeout <secs>    For 'test': test runner timeout in seconds (default: 30)
    --workspace         Run across all members of the enclosing `[workspace]`
    -p, --member <id>   Select workspace member(s) by package name or path (repeatable)
    -j, --jobs <N>      Parallel worker threads for workspace commands (default: CPU count)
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
    let mut cli_timeout: Option<Duration> = None;
    let mut cli_output: Option<PathBuf> = None;
    let mut cli_workspace = false;
    let mut cli_members: Vec<String> = Vec::new();
    let mut cli_jobs: Option<usize> = None;

    let mut i = 1usize;
    while i < args.len() {
        let arg = args[i].as_str();
        if let Some(jval) = arg.strip_prefix("-j").filter(|s| !s.is_empty()) {
            cli_jobs = Some(parse_jobs_arg(jval));
            i += 1;
            continue;
        }
        if let Some(jval) = arg.strip_prefix("--jobs=") {
            cli_jobs = Some(parse_jobs_arg(jval));
            i += 1;
            continue;
        }
        if let Some(tval) = arg.strip_prefix("--timeout=") {
            cli_timeout = Some(parse_timeout_arg(tval));
            i += 1;
            continue;
        }
        match arg {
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
            "--timeout" => {
                i += 1;
                let Some(tval) = args.get(i) else {
                    err_println!("error: --timeout requires a positive integer (seconds)");
                    process::exit(2);
                };
                cli_timeout = Some(parse_timeout_arg(tval));
            }
            "--workspace" => cli_workspace = true,
            "-p" | "--member" => {
                i += 1;
                let Some(m) = args.get(i) else {
                    err_println!("error: {arg} requires a member name or path");
                    process::exit(2);
                };
                cli_members.push(m.clone());
            }
            "-j" | "--jobs" => {
                i += 1;
                let Some(jval) = args.get(i) else {
                    err_println!("error: {arg} requires a positive integer");
                    process::exit(2);
                };
                cli_jobs = Some(parse_jobs_arg(jval));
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

    let cli = CliOverrides {
        board: cli_board,
        host: cli_host,
        privilege: cli_privilege,
        opt: cli_opt,
        format: cli_format,
        emit_ll: cli_emit_ll,
        emit_ld: cli_emit_ld,
        json: cli_json,
        debug: cli_debug,
        gdb: cli_gdb,
        linker_script: cli_linker_script,
        extra_objects: cli_extra_objects,
        filter: cli_filter,
        timeout: cli_timeout,
        output: cli_output,
    };
    validate_cli_flags(cmd, &cli);

    let jobs = cli_jobs.unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
    });

    let target = resolve_cli_target(input, cli_workspace, &cli_members);

    match target {
        ResolvedTarget::Workspace(ws, selected) => {
            if matches!(cmd, "run" | "disasm") {
                if selected.len() == 1 {
                    match load_manifest(&selected[0].manifest_path) {
                        Ok(m) => {
                            let (file, opts) = match manifest_entry_and_opts(cmd, &m) {
                                Ok(pair) => pair,
                                Err(e) => {
                                    err_println!("error: {e}");
                                    process::exit(1);
                                }
                            };
                            run_single_target(cmd, file, opts, &cli);
                            return;
                        }
                        Err(e) => {
                            err_println!("error: {e}");
                            process::exit(1);
                        }
                    }
                }
                err_println!(
                    "error: command '{cmd}' requires a single package target (use '-p <member>' / '--member <member>' or pass a member directory)"
                );
                process::exit(2);
            }
            if selected.len() > 1
                && cli.output.is_some()
                && (cmd == "build" || (cmd == "test" && cli.host))
            {
                err_println!(
                    "error: '-o' cannot be used across multiple workspace members (use '-p <member>' to target one)"
                );
                process::exit(2);
            }
            run_workspace_command(cmd, &ws, &selected, &cli, jobs);
        }
        ResolvedTarget::Package(manifest) => {
            let (file, opts) = match manifest_entry_and_opts(cmd, &manifest) {
                Ok(pair) => pair,
                Err(e) => {
                    err_println!("error: {e}");
                    process::exit(1);
                }
            };
            run_single_target(cmd, file, opts, &cli);
        }
        ResolvedTarget::SingleFile(file, opts) => {
            run_single_target(cmd, file, *opts, &cli);
        }
    }
}

struct CliOverrides {
    board: Option<BoardProfile>,
    host: bool,
    privilege: Option<PrivilegeMode>,
    opt: Option<OptLevel>,
    format: Option<OutputFormat>,
    emit_ll: bool,
    emit_ld: bool,
    json: bool,
    debug: bool,
    gdb: bool,
    linker_script: Option<PathBuf>,
    extra_objects: Vec<PathBuf>,
    filter: Option<String>,
    timeout: Option<Duration>,
    output: Option<PathBuf>,
}

enum ResolvedTarget {
    SingleFile(PathBuf, Box<CompileOptions>),
    Package(Box<ProjectManifest>),
    Workspace(WorkspaceManifest, Vec<WorkspaceMember>),
}

fn parse_jobs_arg(val: &str) -> usize {
    match val.parse::<usize>() {
        Ok(n) if n >= 1 => n,
        _ => {
            err_println!("error: invalid --jobs value '{val}' (expected positive integer >= 1)");
            process::exit(2);
        }
    }
}

fn parse_timeout_arg(val: &str) -> Duration {
    if !val.is_empty()
        && val.bytes().all(|b| b.is_ascii_digit())
        && let Ok(secs) = val.parse::<u64>()
        && secs >= 1
    {
        return Duration::from_secs(secs);
    }
    err_println!("error: invalid --timeout value '{val}' (expected positive integer seconds >= 1)");
    process::exit(2);
}

fn validate_cli_flags(cmd: &str, cli: &CliOverrides) {
    if cli.timeout.is_some() && cmd != "test" {
        err_println!("error: --timeout is only supported with 'test'");
        process::exit(2);
    }
    if cli.host {
        if !matches!(cmd, "check" | "build" | "test") {
            err_println!("error: --host is only supported with 'check', 'build', and 'test'");
            process::exit(2);
        }
        if cli.board.is_some() {
            err_println!("error: --host cannot be combined with --board");
            process::exit(2);
        }
        if cli.privilege.is_some() {
            err_println!("error: --host cannot be combined with --privilege");
            process::exit(2);
        }
        if cli.linker_script.is_some() || cli.emit_ld {
            err_println!(
                "error: --host does not use bare-metal linker scripts (--linker-script / --emit-ld)"
            );
            process::exit(2);
        }
        if cli.gdb {
            err_println!("error: --host cannot be combined with --gdb");
            process::exit(2);
        }
        if cmd == "build"
            && let Some(f) = cli.format
            && f != OutputFormat::Obj
        {
            err_println!(
                "error: --host build only supports '--format obj' (relocatable host object file)"
            );
            process::exit(2);
        }
    } else if cmd == "build" && cli.format == Some(OutputFormat::Obj) {
        err_println!(
            "error: '--format obj' requires '--host' (e.g. 'mantle build --host --format obj <target> -o out.o')"
        );
        process::exit(2);
    }
}

fn manifest_entry_and_opts(
    cmd: &str,
    manifest: &ProjectManifest,
) -> Result<(PathBuf, CompileOptions), String> {
    if cmd == "test" {
        Ok((
            manifest.test_entry().to_path_buf(),
            manifest.try_to_test_compile_options()?,
        ))
    } else {
        Ok((manifest.entry.clone(), manifest.to_compile_options()))
    }
}

fn apply_cli_overrides(
    cmd: &str,
    opts: &mut CompileOptions,
    cli: &CliOverrides,
) -> Result<(), String> {
    if cli.host {
        if cmd == "build" {
            opts.format = OutputFormat::Obj;
        }
        let smp = opts.board.smp;
        opts.board = BoardProfile::host();
        opts.board.smp = smp;
        opts.host = true;
        opts.linker_script = None;
        opts.extra_objects = cli.extra_objects.clone();
    } else {
        if let Some(ref b) = cli.board {
            if b.name != opts.board.name {
                opts.linker_script = None;
                opts.extra_objects.clear();
            }
            opts.board = b.clone();
        }
        if let Some(p) = cli.privilege {
            opts.board.privilege = p;
        }
        opts.board.validate_privilege()?;
        if let Some(f) = cli.format {
            opts.format = f;
        }
        if cmd == "build" && opts.format == OutputFormat::Obj {
            return Err(
                "'--format obj' requires '--host' (e.g. 'mantle build --host --format obj <target> -o out.o')"
                    .to_owned(),
            );
        }
        if let Some(ref ls) = cli.linker_script {
            opts.linker_script = Some(ls.clone());
        }
        opts.extra_objects.extend(cli.extra_objects.iter().cloned());
    }
    if let Some(o) = cli.opt {
        opts.opt = o;
    }
    opts.emit_ll = cli.emit_ll;
    opts.emit_ld = cli.emit_ld;
    opts.debug_info = cli.debug;
    if let Some(t) = cli.timeout {
        opts.test_timeout = t;
    }
    if let Some(ref out) = cli.output {
        opts.output = Some(out.clone());
    }
    Ok(())
}

fn resolve_workspace_manifest_path(input: Option<&Path>) -> Result<PathBuf, String> {
    match input {
        None => find_ancestor_workspace(Path::new("."))?.ok_or_else(|| {
            "no 'mantle.toml' containing '[workspace]' found in current or parent directories"
                .to_owned()
        }),
        Some(p) if p.is_dir() => {
            let direct = p.join("mantle.toml");
            if direct.is_file() && manifest_has_workspace(&direct)? {
                return Ok(direct);
            }
            find_ancestor_workspace(p)?.ok_or_else(|| {
                format!(
                    "no 'mantle.toml' containing '[workspace]' found in '{}' or parent directories",
                    p.display()
                )
            })
        }
        Some(p) if p.file_name().and_then(|s| s.to_str()) == Some("mantle.toml") => {
            if manifest_has_workspace(p)? {
                return Ok(p.to_path_buf());
            }
            find_ancestor_workspace(p)?.ok_or_else(|| {
                format!(
                    "'{}' does not define '[workspace]' and no enclosing workspace was found",
                    p.display()
                )
            })
        }
        Some(p) => Err(format!(
            "--workspace / --member cannot be used with single source file '{}'",
            p.display()
        )),
    }
}

fn resolve_cli_target(
    input: Option<PathBuf>,
    cli_workspace: bool,
    cli_members: &[String],
) -> ResolvedTarget {
    if cli_workspace || !cli_members.is_empty() {
        let ws_path = match resolve_workspace_manifest_path(input.as_deref()) {
            Ok(p) => p,
            Err(e) => {
                err_println!("error: {e}");
                process::exit(1);
            }
        };
        let ws = match load_workspace(&ws_path) {
            Ok(w) => w,
            Err(e) => {
                err_println!("error: {e}");
                process::exit(1);
            }
        };
        let selected = match ws.select_members(cli_members) {
            Ok(m) => m,
            Err(e) => {
                err_println!("error: {e}");
                process::exit(1);
            }
        };
        return ResolvedTarget::Workspace(ws, selected);
    }

    match input {
        None => {
            let manifest_path = PathBuf::from("mantle.toml");
            if !manifest_path.is_file() {
                err_println!(
                    "error: missing input file (<file.mantle>) and no 'mantle.toml' in current directory"
                );
                process::exit(2);
            }
            match load_project_or_workspace(&manifest_path) {
                Ok(LoadedManifest::Package(m)) => ResolvedTarget::Package(m),
                Ok(LoadedManifest::Workspace(ws)) => {
                    let selected = ws.members.clone();
                    ResolvedTarget::Workspace(ws, selected)
                }
                Err(e) => {
                    err_println!("error: {e}");
                    process::exit(1);
                }
            }
        }
        Some(p) if p.is_dir() => {
            let manifest_path = p.join("mantle.toml");
            match load_project_or_workspace(&manifest_path) {
                Ok(LoadedManifest::Package(m)) => ResolvedTarget::Package(m),
                Ok(LoadedManifest::Workspace(ws)) => {
                    let selected = ws.members.clone();
                    ResolvedTarget::Workspace(ws, selected)
                }
                Err(e) => {
                    err_println!("error: {e}");
                    process::exit(1);
                }
            }
        }
        Some(p) if p.file_name().and_then(|s| s.to_str()) == Some("mantle.toml") => {
            match load_project_or_workspace(&p) {
                Ok(LoadedManifest::Package(m)) => ResolvedTarget::Package(m),
                Ok(LoadedManifest::Workspace(ws)) => {
                    let selected = ws.members.clone();
                    ResolvedTarget::Workspace(ws, selected)
                }
                Err(e) => {
                    err_println!("error: {e}");
                    process::exit(1);
                }
            }
        }
        Some(p) => ResolvedTarget::SingleFile(p, Box::default()),
    }
}

fn format_stack_summary(stack: &StackUsage) -> String {
    match stack {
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
                let irq_sum: u64 = irq_layers.iter().map(|l| l.total_bytes).sum();
                format!(
                    "max stack {max_bytes}/{budget_bytes} B ({main_bytes} B main + {irq_sum} B @irq)"
                )
            }
        }
        StackUsage::Unbounded { .. } => "stack unbounded (@allow(recursion))".into(),
    }
}

fn run_single_target(cmd: &str, file: PathBuf, mut opts: CompileOptions, cli: &CliOverrides) {
    if let Err(e) = apply_cli_overrides(cmd, &mut opts, cli) {
        err_println!("error: {e}");
        process::exit(2);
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
                        let stack_summary = format_stack_summary(&out.audit.stack);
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
                if cli.gdb {
                    err_println!(
                        "GDB stub listening on tcp::1234 — connect with:\n  gdb {} -ex 'target remote :1234'",
                        out.elf_path.display()
                    );
                }
                match qemu::run_interactive_gdb(&opts.board, &out.elf_path, cli.gdb) {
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
                if cli.json {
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
        "test" => match test_file_filtered(&file, &opts, cli.filter.as_deref()) {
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

fn run_parallel<T, R, F>(items: &[T], jobs: usize, f: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    let total = items.len();
    if total <= 1 || jobs <= 1 {
        return items.iter().map(f).collect();
    }
    let worker_count = jobs.min(total);
    let next_idx = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<R>>> = Mutex::new((0..total).map(|_| None).collect());

    std::thread::scope(|s| {
        for _ in 0..worker_count {
            s.spawn(|| {
                loop {
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    if idx >= total {
                        break;
                    }
                    let res = f(&items[idx]);
                    results.lock().unwrap()[idx] = Some(res);
                }
            });
        }
    });

    results
        .into_inner()
        .unwrap()
        .into_iter()
        .map(|opt| opt.expect("every workspace member job must produce a result"))
        .collect()
}

fn load_member_target(
    cmd: &str,
    member: &WorkspaceMember,
    cli: &CliOverrides,
) -> Result<(PathBuf, CompileOptions), String> {
    let manifest = load_manifest(&member.manifest_path)?;
    let (file, mut opts) = manifest_entry_and_opts(cmd, &manifest)?;
    apply_cli_overrides(cmd, &mut opts, cli)?;
    Ok((file, opts))
}

enum MemberBuildResult {
    Native(Box<BuildOutput>),
    Host(HostBuildOutput),
}

fn run_workspace_command(
    cmd: &str,
    _ws: &WorkspaceManifest,
    members: &[WorkspaceMember],
    cli: &CliOverrides,
    jobs: usize,
) {
    match cmd {
        "check" => {
            let results: Vec<Result<Option<String>, String>> = run_parallel(members, jobs, |m| {
                let (file, opts) = load_member_target(cmd, m, cli)?;
                if opts.emit_ll {
                    let out = check_file_with_options(&file, &opts)?;
                    Ok(Some(out.llvm_ir))
                } else {
                    check_file_frontend_only(&file, &opts)?;
                    Ok(None)
                }
            });

            let mut ok_count = 0usize;
            let mut fail_count = 0usize;
            let mut stdout_open = true;
            for (m, res) in members.iter().zip(results) {
                match res {
                    Ok(maybe_ir) => {
                        ok_count += 1;
                        if let Some(ir) = maybe_ir
                            && stdout_open
                        {
                            stdout_open =
                                out_println!("; === {} ({}) ===\n{}", m.name, m.rel_path, ir);
                        }
                        if stdout_open || !cli.emit_ll {
                            err_println!(
                                "ok: {} ({}) passed all Mantle checks",
                                m.name,
                                m.rel_path
                            );
                        }
                    }
                    Err(err) => {
                        fail_count += 1;
                        err_println!("FAIL: {} ({})\n{err}", m.name, m.rel_path);
                    }
                }
            }
            if stdout_open || !cli.emit_ll {
                err_println!(
                    "workspace check: {ok_count} ok, {fail_count} failed ({} members)",
                    members.len()
                );
            }
            if fail_count > 0 {
                process::exit(1);
            }
        }
        "build" => {
            let effective_jobs = if cli.emit_ll || cli.emit_ld { 1 } else { jobs };
            let results: Vec<Result<MemberBuildResult, String>> =
                run_parallel(members, effective_jobs, |m| {
                    let (file, opts) = load_member_target(cmd, m, cli)?;
                    if opts.host {
                        build_host_object(&file, &opts).map(MemberBuildResult::Host)
                    } else {
                        build_file(&file, &opts).map(|b| MemberBuildResult::Native(Box::new(b)))
                    }
                });

            let mut ok_count = 0usize;
            let mut fail_count = 0usize;
            for (m, res) in members.iter().zip(results) {
                match res {
                    Ok(MemberBuildResult::Host(out)) => {
                        ok_count += 1;
                        err_println!(
                            "built {} ({}): host object '{}' ({} B, target {})",
                            m.name,
                            m.rel_path,
                            out.obj_path.display(),
                            out.obj_bytes,
                            out.target_triple,
                        );
                    }
                    Ok(MemberBuildResult::Native(out)) => {
                        ok_count += 1;
                        let stack_summary = format_stack_summary(&out.audit.stack);
                        err_println!(
                            "built {} ({}): '{}' (.text {} B, output {} B, entry 0x{:08x}, {})",
                            m.name,
                            m.rel_path,
                            out.artifact_path.display(),
                            out.audit.text_bytes,
                            out.artifact_bytes,
                            out.entry_addr,
                            stack_summary,
                        );
                    }
                    Err(err) => {
                        fail_count += 1;
                        err_println!("FAIL: {} ({})\n{err}", m.name, m.rel_path);
                    }
                }
            }
            err_println!(
                "workspace build: {ok_count} ok, {fail_count} failed ({} members)",
                members.len()
            );
            if fail_count > 0 {
                process::exit(1);
            }
        }
        "size" => {
            let effective_jobs = if cli.emit_ll || cli.emit_ld { 1 } else { jobs };
            let results: Vec<Result<(BoardProfile, BuildOutput), String>> =
                run_parallel(members, effective_jobs, |m| {
                    let (file, opts) = load_member_target(cmd, m, cli)?;
                    let out = build_file(&file, &opts)?;
                    Ok((opts.board, out))
                });

            let mut fail_count = 0usize;
            let mut built: Vec<(&WorkspaceMember, BoardProfile, BuildOutput)> = Vec::new();
            for (m, res) in members.iter().zip(results) {
                match res {
                    Ok((board, out)) => built.push((m, board, out)),
                    Err(err) => {
                        fail_count += 1;
                        err_println!("FAIL: {} ({})\n{err}", m.name, m.rel_path);
                    }
                }
            }
            if fail_count > 0 {
                process::exit(1);
            }

            if cli.json {
                let entries: Vec<(
                    &str,
                    &str,
                    &BoardProfile,
                    &mantle::stack_audit::ElfAuditReport,
                )> = built
                    .iter()
                    .map(|(m, board, out)| {
                        (m.name.as_str(), m.rel_path.as_str(), board, &out.audit)
                    })
                    .collect();
                let _ = out_print!("{}", format_workspace_size_json(&entries));
            } else {
                let mut stdout_open = true;
                for (idx, (m, board, out)) in built.iter().enumerate() {
                    if !stdout_open {
                        break;
                    }
                    if idx > 0 {
                        stdout_open = out_println!("");
                        if !stdout_open {
                            break;
                        }
                    }
                    stdout_open = out_println!("=== {} ({}) ===", m.name, m.rel_path);
                    if !stdout_open {
                        break;
                    }
                    stdout_open = out_print!("{}", format_size_report(board, &out.audit));
                }
            }
        }
        "test" => {
            let effective_jobs = if cli.emit_ll || cli.emit_ld { 1 } else { jobs };
            let results: Vec<Result<TestRunOutcome, String>> =
                run_parallel(members, effective_jobs, |m| {
                    let (file, opts) = load_member_target(cmd, m, cli)?;
                    test_file_filtered_allow_empty(&file, &opts, cli.filter.as_deref())
                });

            let mut total_passed = 0usize;
            let mut total_failed = 0usize;
            let mut skipped_members = 0usize;
            let mut errored_members = 0usize;
            let mut stdout_open = true;

            for (m, res) in members.iter().zip(results) {
                match res {
                    Ok(TestRunOutcome::Ran(report)) => {
                        total_passed += report.passed;
                        total_failed += report.failed;
                        if stdout_open {
                            stdout_open = out_println!(
                                "=== {} ({}) — running {} tests ===",
                                m.name,
                                m.rel_path,
                                report.cases.len()
                            );
                        }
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
                    }
                    Ok(TestRunOutcome::NoTests) => {
                        skipped_members += 1;
                        if stdout_open {
                            let reason = if cli.filter.is_some() {
                                "no matching @test functions"
                            } else {
                                "no @test functions"
                            };
                            stdout_open = out_println!(
                                "=== {} ({}) — skipped ({reason}) ===",
                                m.name,
                                m.rel_path
                            );
                        }
                    }
                    Err(err) => {
                        errored_members += 1;
                        err_println!("FAIL: {} ({})\n{err}", m.name, m.rel_path);
                    }
                }
            }

            if let Some(ref flt) = cli.filter
                && total_passed + total_failed == 0
                && errored_members == 0
            {
                err_println!("error: no '@test' functions matching '{flt}' found in workspace");
                process::exit(1);
            }

            if stdout_open {
                let status = if total_failed == 0 && errored_members == 0 {
                    "ok"
                } else {
                    "FAILED"
                };
                let _ = out_println!(
                    "\nworkspace test result: {status}. {total_passed} passed; {total_failed} failed; {skipped_members} skipped ({} members)",
                    members.len()
                );
            }
            if total_failed > 0 || errored_members > 0 {
                process::exit(1);
            }
        }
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
    let mut cli_workspace = false;
    let mut cli_members: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--workspace" => cli_workspace = true,
            "-p" | "--member" => {
                let flag = args[i].as_str();
                i += 1;
                let Some(m) = args.get(i) else {
                    err_println!("error: {flag} requires a member name or path");
                    process::exit(2);
                };
                cli_members.push(m.clone());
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
                if target.is_some() {
                    err_println!("error: unexpected extra argument '{p}'");
                    process::exit(2);
                }
                target = Some(PathBuf::from(p));
            }
        }
        i += 1;
    }

    let ws_manifest = if cli_workspace || !cli_members.is_empty() {
        match resolve_workspace_manifest_path(target.as_deref()) {
            Ok(p) => Some(p),
            Err(e) => {
                err_println!("error: {e}");
                process::exit(1);
            }
        }
    } else {
        let candidate = match target.as_deref() {
            None => PathBuf::from("mantle.toml"),
            Some(p) if p.is_dir() => p.join("mantle.toml"),
            Some(p) if p.file_name().and_then(|s| s.to_str()) == Some("mantle.toml") => {
                p.to_path_buf()
            }
            Some(_) => PathBuf::new(),
        };
        if candidate.is_file() {
            match manifest_has_workspace(&candidate) {
                Ok(true) => Some(candidate),
                Ok(false) => None,
                Err(e) => {
                    err_println!("error: {e}");
                    process::exit(1);
                }
            }
        } else {
            None
        }
    };

    if let Some(ws_path) = ws_manifest {
        let ws = match load_workspace(&ws_path) {
            Ok(w) => w,
            Err(e) => {
                err_println!("error: {e}");
                process::exit(1);
            }
        };
        let selected = match ws.select_members(&cli_members) {
            Ok(m) => m,
            Err(e) => {
                err_println!("error: {e}");
                process::exit(1);
            }
        };
        let include_root = cli_members.is_empty();
        match clean_workspace(&ws, &selected, include_root) {
            Ok(dirs) => {
                for d in &dirs {
                    err_println!("cleaned '{}'", d.display());
                }
                err_println!("workspace clean: cleaned {} directories", dirs.len());
            }
            Err(e) => {
                err_println!("error: {e}");
                process::exit(1);
            }
        }
        return;
    }

    match clean_project(target.as_deref()) {
        Ok(dir) => err_println!("cleaned '{}'", dir.display()),
        Err(e) => {
            err_println!("error: {e}");
            process::exit(1);
        }
    }
}
