use std::env;
use std::path::PathBuf;
use std::process;

use mantle::driver::{CompileOptions, OptLevel, build_file, check_file};
use mantle::layout::BoardProfile;
use mantle::project::load_manifest;
use mantle::qemu;
use mantle::stack_audit::StackUsage;

fn print_usage() {
    eprintln!(
        r#"mantle — bare-metal systems programming language

USAGE:
    mantle <command> [file.mantle | project_dir | mantle.toml] [options]

COMMANDS:
    check [target]      Lex, parse, typecheck, and run static bare-metal safety checks
    build [target]      Compile and link into a freestanding ELF binary
    run   [target]      Build and boot directly in QEMU with UART streamed to terminal

    If [target] is omitted, Mantle looks for 'mantle.toml' in the current directory.

OPTIONS:
    --board <name>      Target board profile (default: riscv64-qemu-virt)
    --opt <0|2|z>       Optimization level (default: 2)
    --emit-ll           Print generated LLVM IR (.ll)
    --emit-ld           Print generated linker script (.ld)
    --linker-script <p> Use a custom linker script instead of generating one
    -o <path>           Output ELF path
    -h, --help          Show this help message"#
    );
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_usage();
        return;
    }

    let cmd = args[0].as_str();
    if !matches!(cmd, "check" | "build" | "run") {
        eprintln!("error: unknown command '{cmd}'\n");
        print_usage();
        process::exit(2);
    }

    let mut input: Option<PathBuf> = None;
    let mut cli_board: Option<BoardProfile> = None;
    let mut cli_opt: Option<OptLevel> = None;
    let mut cli_emit_ll = false;
    let mut cli_emit_ld = false;
    let mut cli_linker_script: Option<PathBuf> = None;
    let mut cli_output: Option<PathBuf> = None;

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--board" => {
                i += 1;
                let Some(name) = args.get(i) else {
                    eprintln!("error: --board requires a value");
                    process::exit(2);
                };
                match BoardProfile::from_name(name) {
                    Some(b) => cli_board = Some(b),
                    None => {
                        eprintln!("error: unknown board '{name}' (supported: riscv64-qemu-virt)");
                        process::exit(2);
                    }
                }
            }
            "--opt" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("error: --opt requires a value (0, 2, or z)");
                    process::exit(2);
                };
                match OptLevel::parse(val) {
                    Some(o) => cli_opt = Some(o),
                    None => {
                        eprintln!("error: invalid --opt '{val}' (expected 0, 2, or z)");
                        process::exit(2);
                    }
                }
            }
            "--emit-ll" => cli_emit_ll = true,
            "--emit-ld" => cli_emit_ld = true,
            "--linker-script" => {
                i += 1;
                let Some(p) = args.get(i) else {
                    eprintln!("error: --linker-script requires a path");
                    process::exit(2);
                };
                cli_linker_script = Some(PathBuf::from(p));
            }
            "-o" => {
                i += 1;
                let Some(p) = args.get(i) else {
                    eprintln!("error: -o requires an output path");
                    process::exit(2);
                };
                cli_output = Some(PathBuf::from(p));
            }
            "-h" | "--help" => {
                print_usage();
                return;
            }
            other if other.starts_with('-') => {
                eprintln!("error: unknown option '{other}'");
                process::exit(2);
            }
            path => {
                if input.is_some() {
                    eprintln!("error: unexpected extra argument '{path}'");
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
                eprintln!(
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
                    eprintln!("error: {e}");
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
                    eprintln!("error: {e}");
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
                    eprintln!("error: {e}");
                    process::exit(1);
                }
            }
        }
        Some(p) => (p, CompileOptions::default()),
    };

    if let Some(b) = cli_board {
        opts.board = b;
    }
    if let Some(o) = cli_opt {
        opts.opt = o;
    }
    opts.emit_ll = cli_emit_ll;
    opts.emit_ld = cli_emit_ld;
    if let Some(ls) = cli_linker_script {
        opts.linker_script = Some(ls);
    }
    if let Some(out) = cli_output {
        opts.output = Some(out);
    }

    match cmd {
        "check" => match check_file(&file, &opts.board) {
            Ok(out) => {
                if opts.emit_ll {
                    println!("{}", out.llvm_ir);
                }
                eprintln!("ok: '{}' passed all Mantle checks", file.display());
            }
            Err(err) => {
                eprint!("{err}");
                process::exit(1);
            }
        },
        "build" => match build_file(&file, &opts) {
            Ok(out) => {
                let stack_summary = match &out.audit.stack {
                    StackUsage::Bounded {
                        max_bytes,
                        budget_bytes,
                        ..
                    } => format!("max stack {max_bytes}/{budget_bytes} B"),
                    StackUsage::Unbounded { .. } => "stack unbounded (@allow(recursion))".into(),
                };
                eprintln!(
                    "built '{}' (.text {} B, elf {} B, entry 0x{:08x}, {})",
                    out.elf_path.display(),
                    out.audit.text_bytes,
                    out.elf_bytes,
                    out.entry_addr,
                    stack_summary,
                );
            }
            Err(err) => {
                eprintln!("{err}");
                process::exit(1);
            }
        },
        "run" => match build_file(&file, &opts) {
            Ok(out) => match qemu::run_interactive(&opts.board, &out.elf_path) {
                Ok(code) => process::exit(code),
                Err(err) => {
                    eprintln!("error: {err}");
                    process::exit(1);
                }
            },
            Err(err) => {
                eprintln!("{err}");
                process::exit(1);
            }
        },
        _ => unreachable!(),
    }
}
