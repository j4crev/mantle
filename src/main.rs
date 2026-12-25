use std::env;
use std::path::PathBuf;
use std::process;

use mantle::driver::{CompileOptions, OptLevel, build_file, check_file};
use mantle::layout::BoardProfile;
use mantle::qemu;

fn print_usage() {
    eprintln!(
        r#"mantle — bare-metal systems programming language

USAGE:
    mantle <command> <file.mt> [options]

COMMANDS:
    check <file.mt>     Lex, parse, typecheck, and run static bare-metal safety checks
    build <file.mt>     Compile and link into a freestanding ELF binary
    run   <file.mt>     Build and boot directly in QEMU with UART streamed to terminal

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
    let mut opts = CompileOptions::default();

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
                    Some(b) => opts.board = b,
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
                match OptLevel::from_str(val) {
                    Some(o) => opts.opt = o,
                    None => {
                        eprintln!("error: invalid --opt '{val}' (expected 0, 2, or z)");
                        process::exit(2);
                    }
                }
            }
            "--emit-ll" => opts.emit_ll = true,
            "--emit-ld" => opts.emit_ld = true,
            "--linker-script" => {
                i += 1;
                let Some(p) = args.get(i) else {
                    eprintln!("error: --linker-script requires a path");
                    process::exit(2);
                };
                opts.linker_script = Some(PathBuf::from(p));
            }
            "-o" => {
                i += 1;
                let Some(p) = args.get(i) else {
                    eprintln!("error: -o requires an output path");
                    process::exit(2);
                };
                opts.output = Some(PathBuf::from(p));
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

    let Some(file) = input else {
        eprintln!("error: missing input source file (<file.mt>)");
        process::exit(2);
    };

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
                eprintln!(
                    "built '{}' ({} bytes, entry 0x{:08x})",
                    out.elf_path.display(),
                    out.elf_bytes,
                    out.entry_addr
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
