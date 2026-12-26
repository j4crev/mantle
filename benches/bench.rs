use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use mantle::driver::{
    CompileOptions, OptLevel, build_file, check_file_frontend_only, check_file_with_debug,
    check_file_with_options, check_source, test_file,
};
use mantle::fmt::format_source;
use mantle::layout::BoardProfile;
use mantle::lsp::{JsonVal, LspServer, parse_json};
use mantle::qemu::run_captured;
use mantle::stack_audit::{StackUsage, audit_elf64};
use mantle::svd::svd_to_mantle;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut suite = "all".to_owned();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--suite" => {
                i += 1;
                if let Some(s) = args.get(i) {
                    suite = s.clone();
                }
            }
            "--bench" => {} // passed automatically by `cargo bench`
            "-h" | "--help" => {
                eprintln!(
                    "Usage: cargo bench -- [--suite all|compile|size|runtime]\n\
                     Runs Mantle's zero-dependency compiler, footprint, and deterministic QEMU minstret benchmarks."
                );
                return;
            }
            _ => {}
        }
        i += 1;
    }

    let work_dir = env::temp_dir().join(format!("mantle_bench_{}", std::process::id()));
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir).expect("failed to create bench temp dir");

    println!("# Mantle Benchmarks\n");
    println!(
        "- Toolchain: `{}`, `{}`, `{}`",
        tool_version("clang"),
        tool_version("ld.lld"),
        tool_version("qemu-system-riscv64"),
    );
    println!();

    match suite.as_str() {
        "compile" => run_compile_suite(&work_dir),
        "size" => run_size_suite(&work_dir),
        "runtime" => run_runtime_suite(&work_dir),
        "all" => {
            run_compile_suite(&work_dir);
            run_size_suite(&work_dir);
            run_runtime_suite(&work_dir);
        }
        other => {
            eprintln!("error: unknown suite '{other}' (expected all|compile|size|runtime)");
            let _ = fs::remove_dir_all(&work_dir);
            std::process::exit(2);
        }
    }

    let _ = fs::remove_dir_all(&work_dir);
}

fn tool_version(bin: &str) -> String {
    Command::new(bin)
        .arg("--version")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.lines().next().map(|l| l.trim().to_owned()))
        .unwrap_or_else(|| format!("{bin} (unknown)"))
}

fn median_us(mut samples: Vec<u128>) -> f64 {
    samples.sort_unstable();
    let mid = samples.len() / 2;
    samples[mid] as f64
}

fn fmt_ms(us: f64) -> String {
    if us < 1000.0 {
        format!("{us:.0} µs")
    } else {
        format!("{:.2} ms", us / 1000.0)
    }
}

// ============================================================================
// Suite 1: Compiler & Developer-Loop Latency
// ============================================================================

fn run_compile_suite(work_dir: &Path) {
    println!("## 1. Compiler & Developer-Loop Latency\n");

    // 1A. Build pipeline stage breakdown
    println!("### 1A. Build Pipeline Stage Breakdown (median of 5 runs)\n");
    println!(
        "| Target | Opt | Frontend + IR | `clang` (`.ll -> .o`) | `ld.lld` link | ELF Audit | Total |"
    );
    println!("| :--- | :---: | ---: | ---: | ---: | ---: | ---: |");

    let rv = BoardProfile::riscv64_qemu_virt();
    for (label, path_str) in [
        ("hello_uart", "examples/hello_uart.mantle"),
        ("timer_scheduler", "examples/timer_scheduler.mantle"),
        ("uart_shell", "examples/uart_shell.mantle"),
    ] {
        let path = Path::new(path_str);
        for (opt_label, opt) in [
            ("O0", OptLevel::O0),
            ("O2", OptLevel::O2),
            ("Oz", OptLevel::Oz),
        ] {
            let bdir = work_dir.join(format!("stage_{label}_{opt_label}"));
            fs::create_dir_all(&bdir).unwrap();
            let mut fe_s = Vec::new();
            let mut cc_s = Vec::new();
            let mut ld_s = Vec::new();
            let mut au_s = Vec::new();
            let mut tot_s = Vec::new();

            let stage_opts = CompileOptions {
                board: rv.clone(),
                opt,
                ..CompileOptions::default()
            };
            for _ in 0..5 {
                let t0 = Instant::now();
                let checked =
                    check_file_with_options(path, &stage_opts).expect("check_file failed");
                let t1 = Instant::now();

                let ll_path = bdir.join("out.ll");
                let obj_path = bdir.join("out.o");
                let ld_path = bdir.join("out.ld");
                let elf_path = bdir.join("out.elf");
                fs::write(&ll_path, &checked.llvm_ir).unwrap();
                let entry_sym = if checked.mir.uses_auto_reset() {
                    "__mantle_reset"
                } else {
                    checked.mir.entry_fn.as_deref().unwrap_or("_start")
                };
                fs::write(&ld_path, rv.generate_linker_script(entry_sym)).unwrap();

                let st_cc = Command::new("clang")
                    .args([
                        &format!("--target={}", rv.target_triple),
                        "-march=rv64imac",
                        "-mabi=lp64",
                        "-mcmodel=medany",
                        opt.flag(),
                        "-ffreestanding",
                        "-fno-builtin",
                        "-nostdlib",
                        "-ffunction-sections",
                        "-fdata-sections",
                        "-fstack-size-section",
                        "-Wno-override-module",
                        "-c",
                    ])
                    .arg(&ll_path)
                    .arg("-o")
                    .arg(&obj_path)
                    .status()
                    .unwrap();
                assert!(st_cc.success());
                let t2 = Instant::now();

                let st_ld = Command::new("ld.lld")
                    .arg("-T")
                    .arg(&ld_path)
                    .arg("--gc-sections")
                    .arg("-o")
                    .arg(&elf_path)
                    .arg(&obj_path)
                    .status()
                    .unwrap();
                assert!(st_ld.success());
                let t3 = Instant::now();

                let elf_data = fs::read(&elf_path).unwrap();
                let _ = audit_elf64(
                    &elf_data,
                    &checked.mir,
                    rv.stack_size,
                    rv.irq_hw_frame_bytes,
                )
                .unwrap();
                let t4 = Instant::now();

                fe_s.push((t1 - t0).as_micros());
                cc_s.push((t2 - t1).as_micros());
                ld_s.push((t3 - t2).as_micros());
                au_s.push((t4 - t3).as_micros());
                tot_s.push((t4 - t0).as_micros());
            }

            println!(
                "| `{label}` | `{opt_label}` | {} | {} | {} | {} | **{}** |",
                fmt_ms(median_us(fe_s)),
                fmt_ms(median_us(cc_s)),
                fmt_ms(median_us(ld_s)),
                fmt_ms(median_us(au_s)),
                fmt_ms(median_us(tot_s)),
            );
        }
    }
    println!();

    // 1B. Frontend, Formatter, LSP, and SVD Scaling
    println!("### 1B. Frontend, Formatter, LSP, and SVD Scaling (median of 5 runs)\n");
    println!(
        "| Workload | Size | `check` (FE+IR) | Throughput | `mantle fmt` | `lsp` open (diag) | `lsp` hover (cached) |"
    );
    println!("| :--- | ---: | ---: | ---: | ---: | ---: | ---: |");

    for (label, n_funcs) in [
        ("small (~150 LOC)", 12),
        ("medium (~1.2k LOC)", 100),
        ("large (~6k LOC)", 500),
    ] {
        let src = generate_synthetic_firmware(n_funcs);
        let loc = src.lines().count();

        let mut chk_s = Vec::new();
        let mut fmt_s = Vec::new();
        let mut lsp_open_s = Vec::new();
        let mut lsp_hover_s = Vec::new();
        for _ in 0..5 {
            let t0 = Instant::now();
            let _ = check_source("synth.mantle", &src, &rv).expect("synth check failed");
            chk_s.push(t0.elapsed().as_micros());

            let t1 = Instant::now();
            let _ = format_source(&src).expect("synth fmt failed");
            fmt_s.push(t1.elapsed().as_micros());

            let mut srv = LspServer::default();
            let uri = "file:///tmp/synth.mantle";
            let open = JsonVal::Obj(vec![
                ("jsonrpc".into(), JsonVal::Str("2.0".into())),
                ("method".into(), JsonVal::Str("textDocument/didOpen".into())),
                (
                    "params".into(),
                    JsonVal::Obj(vec![(
                        "textDocument".into(),
                        JsonVal::Obj(vec![
                            ("uri".into(), JsonVal::Str(uri.into())),
                            ("text".into(), JsonVal::Str(src.clone())),
                        ]),
                    )]),
                ),
            ]);
            let t2 = Instant::now();
            let _ = srv.handle_message(&open);
            lsp_open_s.push(t2.elapsed().as_micros());

            let hover = JsonVal::Obj(vec![
                ("jsonrpc".into(), JsonVal::Str("2.0".into())),
                ("id".into(), JsonVal::Num(1)),
                ("method".into(), JsonVal::Str("textDocument/hover".into())),
                (
                    "params".into(),
                    JsonVal::Obj(vec![
                        (
                            "textDocument".into(),
                            JsonVal::Obj(vec![("uri".into(), JsonVal::Str(uri.into()))]),
                        ),
                        (
                            "position".into(),
                            JsonVal::Obj(vec![
                                ("line".into(), JsonVal::Num(1)),
                                ("character".into(), JsonVal::Num(6)),
                            ]),
                        ),
                    ]),
                ),
            ]);
            let t3 = Instant::now();
            let _ = srv.handle_message(&hover);
            lsp_hover_s.push(t3.elapsed().as_micros());
        }

        let chk_us = median_us(chk_s);
        let kloc_s = (loc as f64 / 1000.0) / (chk_us / 1_000_000.0);
        println!(
            "| {label} | {loc} LOC | {} | {:.0} kLOC/s | {} | {} | {} |",
            fmt_ms(chk_us),
            kloc_s,
            fmt_ms(median_us(fmt_s)),
            fmt_ms(median_us(lsp_open_s)),
            fmt_ms(median_us(lsp_hover_s)),
        );
    }

    // SVD import benchmark (200 registers)
    let svd_xml = generate_synthetic_svd(10, 20);
    let mut svd_s = Vec::new();
    for _ in 0..5 {
        let t0 = Instant::now();
        let gen_src = svd_to_mantle(&svd_xml).expect("svd failed");
        assert!(!gen_src.is_empty());
        svd_s.push(t0.elapsed().as_micros());
    }
    let svd_us = median_us(svd_s);
    println!(
        "| `mantle svd` (200 regs) | {} KB XML | {} | {:.1} MB/s | — | — | — |",
        svd_xml.len() / 1024,
        fmt_ms(svd_us),
        (svd_xml.len() as f64 / 1_000_000.0) / (svd_us / 1_000_000.0),
    );

    // Large (5,514 LOC) deep IDE & debug-info scaling: JSON-parsed LSP open, inlayHint,
    // documentSymbol, references, frontend-only `check`, and `--debug` DWARF emission.
    let large_src = generate_synthetic_firmware(500);
    let large_inlay_src = large_src
        .replace("let p: Packet =", "let p =")
        .replace("let mut acc: u32 =", "let mut acc =");
    let large_path = work_dir.join("synth_large.mantle");
    fs::write(&large_path, &large_src).unwrap();
    let large_loc = large_src.lines().count();
    let large_opts = CompileOptions {
        board: rv.clone(),
        ..CompileOptions::default()
    };

    let mut fe_only_s = Vec::new();
    let mut dbg_ir_s = Vec::new();
    let mut json_open_s = Vec::new();
    let mut inlay_s = Vec::new();
    let mut docsym_s = Vec::new();
    let mut refs_s = Vec::new();
    let mut semtok_s = Vec::new();

    let uri = "file:///tmp/synth_large.mantle";
    let open_json = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("method".into(), JsonVal::Str("textDocument/didOpen".into())),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![
                    ("uri".into(), JsonVal::Str(uri.into())),
                    ("text".into(), JsonVal::Str(large_inlay_src)),
                ]),
            )]),
        ),
    ])
    .serialize();
    let inlay_req = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("id".into(), JsonVal::Num(2)),
        (
            "method".into(),
            JsonVal::Str("textDocument/inlayHint".into()),
        ),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![("uri".into(), JsonVal::Str(uri.into()))]),
            )]),
        ),
    ]);
    let docsym_req = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("id".into(), JsonVal::Num(3)),
        (
            "method".into(),
            JsonVal::Str("textDocument/documentSymbol".into()),
        ),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![("uri".into(), JsonVal::Str(uri.into()))]),
            )]),
        ),
    ]);
    let refs_req = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("id".into(), JsonVal::Num(4)),
        (
            "method".into(),
            JsonVal::Str("textDocument/references".into()),
        ),
        (
            "params".into(),
            JsonVal::Obj(vec![
                (
                    "textDocument".into(),
                    JsonVal::Obj(vec![("uri".into(), JsonVal::Str(uri.into()))]),
                ),
                (
                    "position".into(),
                    JsonVal::Obj(vec![
                        ("line".into(), JsonVal::Num(6)),
                        ("character".into(), JsonVal::Num(6)),
                    ]),
                ),
            ]),
        ),
    ]);
    let semtok_req = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("id".into(), JsonVal::Num(5)),
        (
            "method".into(),
            JsonVal::Str("textDocument/semanticTokens/full".into()),
        ),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![("uri".into(), JsonVal::Str(uri.into()))]),
            )]),
        ),
    ]);

    for _ in 0..5 {
        let t0 = Instant::now();
        let _ = check_file_frontend_only(&large_path, &large_opts).expect("fe-only check failed");
        fe_only_s.push(t0.elapsed().as_micros());

        let t1 = Instant::now();
        let _ = check_file_with_debug(&large_path, &rv, true).expect("debug IR check failed");
        dbg_ir_s.push(t1.elapsed().as_micros());

        let mut srv = LspServer::default();
        let t2 = Instant::now();
        let parsed = parse_json(&open_json).expect("json parse failed");
        let _ = srv.handle_message(&parsed);
        json_open_s.push(t2.elapsed().as_micros());

        let t3 = Instant::now();
        let _ = srv.handle_message(&inlay_req);
        inlay_s.push(t3.elapsed().as_micros());

        let t4 = Instant::now();
        let _ = srv.handle_message(&docsym_req);
        docsym_s.push(t4.elapsed().as_micros());

        let t5 = Instant::now();
        let _ = srv.handle_message(&refs_req);
        refs_s.push(t5.elapsed().as_micros());

        let t6 = Instant::now();
        let _ = srv.handle_message(&semtok_req);
        semtok_s.push(t6.elapsed().as_micros());
    }

    // 500-fn HAL/firmware cold build (-O0 & -O2) measuring dead-function pruning + expanded SSA
    let mut hal_o0_s = Vec::new();
    let mut hal_o2_s = Vec::new();
    for iter in 0..3 {
        let bdir0 = work_dir.join(format!("hal_o0_{iter}"));
        let t0 = Instant::now();
        let _ = build_file(
            &large_path,
            &CompileOptions {
                board: rv.clone(),
                opt: OptLevel::O0,
                build_dir: bdir0,
                ..CompileOptions::default()
            },
        )
        .expect("500-fn O0 build failed");
        hal_o0_s.push(t0.elapsed().as_micros());

        let bdir2 = work_dir.join(format!("hal_o2_{iter}"));
        let t1 = Instant::now();
        let _ = build_file(
            &large_path,
            &CompileOptions {
                board: rv.clone(),
                opt: OptLevel::O2,
                build_dir: bdir2,
                ..CompileOptions::default()
            },
        )
        .expect("500-fn O2 build failed");
        hal_o2_s.push(t1.elapsed().as_micros());
    }

    let fe_only_us = median_us(fe_only_s);
    let fe_only_kloc = (large_loc as f64 / 1000.0) / (fe_only_us / 1_000_000.0);
    println!(
        "| `mantle check` (FE only, large) | {large_loc} LOC | {} | {:.0} kLOC/s | — | {} (`json+open`) | {} (`inlay`) |",
        fmt_ms(fe_only_us),
        fe_only_kloc,
        fmt_ms(median_us(json_open_s)),
        fmt_ms(median_us(inlay_s)),
    );
    println!(
        "| `--debug` DWARF + LSP indexing | {large_loc} LOC | {} (`FE+IR+dbg`) | — | {} (`semTok`) | {} (`symbols`) | {} (`refs`) |",
        fmt_ms(median_us(dbg_ir_s)),
        fmt_ms(median_us(semtok_s)),
        fmt_ms(median_us(docsym_s)),
        fmt_ms(median_us(refs_s)),
    );
    println!(
        "| 500-fn HAL cold build (`-O0`/`-O2`) | {large_loc} LOC | {} (`-O0`) | — | {} (`-O2`) | — | — |",
        fmt_ms(median_us(hal_o0_s)),
        fmt_ms(median_us(hal_o2_s)),
    );
    println!();

    // 1C. End-to-End Edit -> QEMU Boot Loop
    println!("### 1C. End-to-End Edit → QEMU Loop (`--opt 2`, median of 3 runs)\n");
    println!("| Command | Cold Build | Cached Rebuild | QEMU Exec | Total (Cold / Cached) |");
    println!("| :--- | ---: | ---: | ---: | ---: |");

    for (label, path_str) in [
        (
            "mantle run examples/hello_uart.mantle",
            "examples/hello_uart.mantle",
        ),
        (
            "mantle run examples/timer_scheduler.mantle",
            "examples/timer_scheduler.mantle",
        ),
        (
            "mantle run examples/uart_shell.mantle",
            "examples/uart_shell.mantle",
        ),
    ] {
        let path = Path::new(path_str);
        let stem = path.file_stem().unwrap().to_str().unwrap();
        let mut cold_s = Vec::new();
        let mut warm_s = Vec::new();
        let mut qemu_s = Vec::new();
        for run in 0..3 {
            let bdir = work_dir.join(format!("e2e_{stem}_{run}"));
            let opts = CompileOptions {
                board: rv.clone(),
                opt: OptLevel::O2,
                build_dir: bdir,
                ..CompileOptions::default()
            };
            let t0 = Instant::now();
            let built = build_file(path, &opts).expect("build failed");
            let t1 = Instant::now();
            let _ = build_file(path, &opts).expect("cached build failed");
            let t2 = Instant::now();
            let res = run_captured(&opts.board, &built.elf_path, Duration::from_secs(5))
                .expect("qemu run failed");
            assert_eq!(res.exit_code, 0);
            let t3 = Instant::now();
            cold_s.push((t1 - t0).as_micros());
            warm_s.push((t2 - t1).as_micros());
            qemu_s.push((t3 - t2).as_micros());
        }
        let cold_us = median_us(cold_s);
        let warm_us = median_us(warm_s);
        let q_us = median_us(qemu_s);
        println!(
            "| `{label}` | {} | {} | {} | **{} / {}** |",
            fmt_ms(cold_us),
            fmt_ms(warm_us),
            fmt_ms(q_us),
            fmt_ms(cold_us + q_us),
            fmt_ms(warm_us + q_us),
        );
    }

    // `mantle test` E2E (cold vs. cached rebuild)
    let mut test_cold_s = Vec::new();
    let mut test_warm_s = Vec::new();
    for run in 0..3 {
        let t_opts = CompileOptions {
            board: rv.clone(),
            opt: OptLevel::O2,
            build_dir: work_dir.join(format!("e2e_test_{run}")),
            ..CompileOptions::default()
        };
        let t0 = Instant::now();
        let rep = test_file(Path::new("examples/timer_scheduler.mantle"), &t_opts)
            .expect("test_file failed");
        assert_eq!(rep.failed, 0);
        let t1 = Instant::now();
        let rep2 = test_file(Path::new("examples/timer_scheduler.mantle"), &t_opts)
            .expect("cached test_file failed");
        assert_eq!(rep2.failed, 0);
        let t2 = Instant::now();
        test_cold_s.push((t1 - t0).as_micros());
        test_warm_s.push((t2 - t1).as_micros());
    }
    println!(
        "| `mantle test examples/timer_scheduler.mantle` | — | — | — | **{} / {}** |",
        fmt_ms(median_us(test_cold_s)),
        fmt_ms(median_us(test_warm_s)),
    );
    println!();
}

fn generate_synthetic_firmware(n_funcs: usize) -> String {
    let mut s = String::with_capacity(n_funcs * 256);
    s.push_str(
        "mmio Uart0 @ 0x1000_0000 {\n\
             thr: wo u8 @ 0x00,\n\
             lsr: ro u8 @ 0x05 { tx_empty: bit 5 },\n\
         }\n\
         static TICKS: AtomicU64 = 0;\n\
         struct Packet { kind: u8, len: u16, crc: u32 }\n\
         enum State: u8 { Idle, Busy, Done }\n\n",
    );
    for i in 0..n_funcs {
        s.push_str(&format!(
            "fn worker_{i}(x: u32, st: State) -> u32 {{\n\
                 let p: Packet = Packet {{ kind: 1, len: 8, crc: x +% {i} }};\n\
                 let mut acc: u32 = p.crc;\n\
                 match st {{\n\
                     State::Idle => {{ acc +%= 1; }}\n\
                     State::Busy => {{ acc +%= 2; }}\n\
                     State::Done => {{ acc +%= 3; }}\n\
                 }}\n\
                 return acc ^ (TICKS.load() as u32);\n\
             }}\n\n"
        ));
    }
    s.push_str(
        "@entry\n\
         fn kmain() -> ! {\n\
             wait Uart0.lsr.tx_empty;\n\
             Uart0.thr = worker_0(7, State::Idle) as u8;\n\
             loop { asm(\"wfi\"); }\n\
         }\n",
    );
    s
}

fn generate_synthetic_svd(n_periphs: usize, regs_per_periph: usize) -> String {
    let mut s = String::from("<device><peripherals>\n");
    for p in 0..n_periphs {
        let base = 0x4000_0000u64 + (p as u64) * 0x1000;
        s.push_str(&format!(
            "<peripheral><name>TIMER{p}</name><baseAddress>0x{base:08X}</baseAddress><registers>\n"
        ));
        for r in 0..regs_per_periph {
            let off = r * 4;
            s.push_str(&format!(
                "<register><name>REG{r}</name><addressOffset>0x{off:02X}</addressOffset><size>32</size><access>read-write</access>\
                 <fields><field><name>EN</name><bitOffset>0</bitOffset><bitWidth>1</bitWidth></field>\
                 <field><name>MODE</name><bitOffset>1</bitOffset><bitWidth>3</bitWidth></field></fields></register>\n"
            ));
        }
        s.push_str("</registers></peripheral>\n");
    }
    s.push_str("</peripherals></device>\n");
    s
}

// ============================================================================
// Suite 2: Firmware Footprint & Mantle-vs-C Overhead
// ============================================================================

struct CElfSizes {
    text: u64,
    rodata: u64,
    data: u64,
    bss: u64,
    max_stack: u64,
}

fn build_c_equivalent(
    work_dir: &Path,
    name: &str,
    c_src: &str,
    board: &BoardProfile,
    opt: OptLevel,
    entry_sym: &str,
) -> CElfSizes {
    let dir = work_dir.join(format!("c_{name}_{}", opt.flag().trim_start_matches('-')));
    fs::create_dir_all(&dir).unwrap();
    let c_path = dir.join(format!("{name}.c"));
    let o_path = dir.join(format!("{name}.o"));
    let ld_path = dir.join(format!("{name}.ld"));
    let elf_path = dir.join(format!("{name}.elf"));

    fs::write(&c_path, c_src).unwrap();
    fs::write(&ld_path, board.generate_linker_script(entry_sym)).unwrap();

    let mut cmd = Command::new("clang");
    cmd.arg(format!("--target={}", board.target_triple));
    if let Some(ref march) = board.march {
        cmd.arg(format!("-march={march}"));
    }
    if let Some(ref mcpu) = board.mcpu {
        cmd.arg(format!("-mcpu={mcpu}"));
    }
    if let Some(ref mabi) = board.mabi {
        cmd.arg(format!("-mabi={mabi}"));
    }
    if let Some(ref mcmodel) = board.mcmodel {
        cmd.arg(format!("-mcmodel={mcmodel}"));
    }
    let out = cmd
        .args([
            opt.flag(),
            "-ffreestanding",
            "-fno-builtin",
            "-nostdlib",
            "-ffunction-sections",
            "-fdata-sections",
            "-fstack-size-section",
            "-c",
        ])
        .arg(&c_path)
        .arg("-o")
        .arg(&o_path)
        .output()
        .expect("failed to run clang for C baseline");
    assert!(
        out.status.success(),
        "C compile failed for {name}:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let ld_out = Command::new("ld.lld")
        .arg("-T")
        .arg(&ld_path)
        .arg("--gc-sections")
        .arg("-o")
        .arg(&elf_path)
        .arg(&o_path)
        .output()
        .expect("failed to link C baseline");
    assert!(
        ld_out.status.success(),
        "C link failed for {name}:\n{}",
        String::from_utf8_lossy(&ld_out.stderr)
    );

    let elf = fs::read(&elf_path).unwrap();
    inspect_elf_sizes(&elf)
}

fn inspect_elf_sizes(data: &[u8]) -> CElfSizes {
    let is_64 = data[4] == 2;
    let r16 = |o: usize| u16::from_le_bytes([data[o], data[o + 1]]);
    let r32 = |o: usize| u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]);
    let r64 = |o: usize| {
        u64::from_le_bytes([
            data[o],
            data[o + 1],
            data[o + 2],
            data[o + 3],
            data[o + 4],
            data[o + 5],
            data[o + 6],
            data[o + 7],
        ])
    };
    let (e_shoff, e_shentsize, e_shnum, e_shstrndx) = if is_64 {
        (
            r64(40) as usize,
            r16(58) as usize,
            r16(60) as usize,
            r16(62) as usize,
        )
    } else {
        (
            r32(32) as usize,
            r16(46) as usize,
            r16(48) as usize,
            r16(50) as usize,
        )
    };
    let sh_off_size = |sh: usize| -> (usize, u64) {
        if is_64 {
            (r64(sh + 24) as usize, r64(sh + 32))
        } else {
            (r32(sh + 16) as usize, r32(sh + 20) as u64)
        }
    };
    let (str_off, str_sz) = sh_off_size(e_shoff + e_shstrndx * e_shentsize);
    let shstrtab = &data[str_off..str_off + str_sz as usize];

    let mut sizes = CElfSizes {
        text: 0,
        rodata: 0,
        data: 0,
        bss: 0,
        max_stack: 0,
    };

    for i in 0..e_shnum {
        let sh = e_shoff + i * e_shentsize;
        let name_off = r32(sh) as usize;
        let end = shstrtab[name_off..]
            .iter()
            .position(|&b| b == 0)
            .map(|p| name_off + p)
            .unwrap_or(shstrtab.len());
        let name = std::str::from_utf8(&shstrtab[name_off..end]).unwrap_or("");
        let (off, sz) = sh_off_size(sh);
        match name {
            ".text" => sizes.text = sz,
            ".rodata" => sizes.rodata = sz,
            ".data" => sizes.data = sz,
            ".bss" => sizes.bss = sz,
            ".stack_sizes" => {
                // Sum max single-frame size as conservative lower bound for flat single-fn baselines
                let raw = &data[off..off + sz as usize];
                let addr_bytes = if is_64 { 8 } else { 4 };
                let mut c = 0usize;
                let mut total = 0u64;
                while c + addr_bytes <= raw.len() {
                    c += addr_bytes;
                    let mut val = 0u64;
                    let mut shift = 0u32;
                    while c < raw.len() {
                        let byte = raw[c];
                        c += 1;
                        val |= ((byte & 0x7f) as u64) << shift;
                        if (byte & 0x80) == 0 {
                            break;
                        }
                        shift += 7;
                    }
                    total = total.saturating_add(val);
                }
                sizes.max_stack = total;
            }
            _ => {}
        }
    }
    sizes
}

fn stack_bytes(u: &StackUsage) -> u64 {
    match u {
        StackUsage::Bounded { max_bytes, .. } => *max_bytes,
        StackUsage::Unbounded { .. } => 0,
    }
}

fn run_size_suite(work_dir: &Path) {
    println!("## 2. Firmware Footprint & Mantle-vs-C Comparison\n");

    // 2A. Reference examples across all 3 architectures
    println!("### 2A. Multi-Arch Reference Examples\n");
    println!(
        "| Example | Board | Opt | `.text` | `.rodata` | `.data` | `.bss` | Worst-Case Stack |"
    );
    println!("| :--- | :--- | :---: | ---: | ---: | ---: | ---: | ---: |");

    let cases = [
        (
            "hello_uart.mantle",
            BoardProfile::riscv64_qemu_virt(),
            OptLevel::O2,
        ),
        (
            "hello_uart.mantle",
            BoardProfile::riscv64_qemu_virt(),
            OptLevel::Oz,
        ),
        (
            "timer_scheduler.mantle",
            BoardProfile::riscv64_qemu_virt(),
            OptLevel::O2,
        ),
        (
            "uart_shell.mantle",
            BoardProfile::riscv64_qemu_virt(),
            OptLevel::O2,
        ),
        (
            "cortex_m4_blinky.mantle",
            BoardProfile::arm_cortex_m4(),
            OptLevel::Oz,
        ),
        (
            "aarch64_uart.mantle",
            BoardProfile::aarch64_qemu_virt(),
            OptLevel::O2,
        ),
    ];
    for (file, board, opt) in cases {
        let p = Path::new("examples").join(file);
        let opts = CompileOptions {
            board: board.clone(),
            opt,
            build_dir: work_dir.join(format!("ex_{}_{}_{}", file, board.name, opt.flag())),
            ..CompileOptions::default()
        };
        let built = build_file(&p, &opts).expect("example build failed");
        let a = &built.audit;
        println!(
            "| `{file}` | `{}` | `{}` | {} B | {} B | {} B | {} B | {} B |",
            board.name,
            opt.flag().trim_start_matches('-'),
            a.text_bytes,
            a.rodata_bytes,
            a.data_bytes,
            a.bss_bytes,
            stack_bytes(&a.stack),
        );
    }
    println!();

    // 2B. Apples-to-apples Mantle vs. Freestanding C (`clang` + `ld.lld`, same target flags)
    println!("### 2B. Mantle vs. Freestanding C (Same `clang` + `ld.lld` Backend)\n");
    println!(
        "| Benchmark | Target / Opt | Mantle `.text` | C `.text` | Delta | Mantle Stack | C Stack |"
    );
    println!("| :--- | :--- | ---: | ---: | ---: | ---: | ---: |");

    let rv = BoardProfile::riscv64_qemu_virt();
    let cm4 = BoardProfile::arm_cortex_m4();

    // Case 1: hello_uart (RISC-V O2 & Oz)
    let c_hello_uart = r#"
#include <stdint.h>
static inline void uart_putc(uint8_t c) {
    volatile uint8_t *lsr = (volatile uint8_t *)0x10000005ULL;
    volatile uint8_t *thr = (volatile uint8_t *)0x10000000ULL;
    while (((*lsr) & 0x20u) == 0) {}
    *thr = c;
}
void kmain(void) {
    const char *s = "hello from mantle\n";
    for (int i = 0; i < 18; i++) uart_putc((uint8_t)s[i]);
    *(volatile uint32_t *)0x00100000ULL = 0x5555u;
    for (;;) __asm__ volatile("wfi");
}
__attribute__((naked, noreturn, section(".text.entry")))
void _start(void) {
    __asm__ volatile("la sp, __stack_top; tail kmain");
}
"#;
    for opt in [OptLevel::O2, OptLevel::Oz] {
        let m = build_file(
            Path::new("examples/hello_uart.mantle"),
            &CompileOptions {
                board: rv.clone(),
                opt,
                build_dir: work_dir.join(format!("m_hello_{}", opt.flag())),
                ..CompileOptions::default()
            },
        )
        .unwrap();
        let c = build_c_equivalent(work_dir, "hello_uart", c_hello_uart, &rv, opt, "_start");
        let delta = m.audit.text_bytes as i64 - c.text as i64;
        println!(
            "| `hello_uart` | `riscv64` `{}` | {} B | {} B | {:+} B | {} B | {} B |",
            opt.flag().trim_start_matches('-'),
            m.audit.text_bytes,
            c.text,
            delta,
            stack_bytes(&m.audit.stack),
            c.max_stack,
        );
    }

    // Case 2: CRC32 kernel — Mantle Checked vs. Mantle Wrapping vs. C (RISC-V O2 & Cortex-M4 Oz)
    // Uses `static mut DATA` + MMIO-provided length so LLVM emits the real CRC32 loop (no constant folding).
    let m_crc_checked = r#"
mmio Dev @ 0x1000_0000 {
    out: wo u32 @ 0x00,
    len: ro u32 @ 0x04,
}
static mut DATA: [u8; 64] = [0x5A; 64];
fn crc32(buf: []const u8) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    let mut i: usize = 0;
    while i < buf.len {
        crc ^= buf[i] as u32;
        let mut bit: u32 = 0;
        while bit < 8 {
            if (crc & 1) != 0 { crc = (crc >> 1) ^ 0xEDB8_8320; } else { crc = crc >> 1; }
            bit += 1;
        }
        i += 1;
    }
    return ~crc;
}
@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain", options(noreturn));
}
fn kmain() -> ! {
    let n: usize = (Dev.len & 63) as usize;
    Dev.out = crc32(DATA[0..n]);
    loop { asm("wfi"); }
}
"#;
    let m_crc_wrap = m_crc_checked
        .replace("bit += 1;", "bit +%= 1;")
        .replace("i += 1;", "i +%= 1;");
    let c_crc_rv = r#"
#include <stdint.h>
#include <stddef.h>
static uint8_t DATA[64] = { [0 ... 63] = 0x5A };
static uint32_t crc32(const uint8_t *buf, size_t len) {
    uint32_t crc = 0xFFFFFFFFu;
    for (size_t i = 0; i < len; i++) {
        crc ^= (uint32_t)buf[i];
        for (uint32_t bit = 0; bit < 8; bit++) {
            if (crc & 1u) crc = (crc >> 1) ^ 0xEDB88320u;
            else crc >>= 1;
        }
    }
    return ~crc;
}
void kmain(void) {
    size_t n = (*(volatile uint32_t *)0x10000004ULL) & 63u;
    *(volatile uint32_t *)0x10000000ULL = crc32(DATA, n);
    for (;;) __asm__ volatile("wfi");
}
__attribute__((naked, noreturn, section(".text.entry")))
void _start(void) {
    __asm__ volatile("la sp, __stack_top; tail kmain");
}
"#;
    let m_crc_cm4 = r#"
mmio Dev @ 0x4000_0000 {
    out: wo u32 @ 0x00,
    len: ro u32 @ 0x04,
}
static mut DATA: [u8; 64] = [0x5A; 64];
fn crc32(buf: []const u8) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    let mut i: usize = 0;
    while i < buf.len {
        crc ^= buf[i] as u32;
        let mut bit: u32 = 0;
        while bit < 8 {
            if (crc & 1) != 0 { crc = (crc >> 1) ^ 0xEDB8_8320; } else { crc = crc >> 1; }
            bit += 1;
        }
        i += 1;
    }
    return ~crc;
}
@entry
fn kmain() -> ! {
    let n: usize = (Dev.len & 63) as usize;
    Dev.out = crc32(DATA[0..n]);
    loop { asm("wfi"); }
}
"#;
    let m_crc_cm4_wrap = m_crc_cm4
        .replace("bit += 1;", "bit +%= 1;")
        .replace("i += 1;", "i +%= 1;");
    let c_crc_cm4 = r#"
#include <stdint.h>
#include <stddef.h>
extern uint8_t __stack_top, __data_load, __data_start, __data_end, __bss_start, __bss_end;
static uint8_t DATA[64] = { [0 ... 63] = 0x5A };
void default_irq(void) { for (;;) __asm__ volatile("wfi"); }
static uint32_t crc32(const uint8_t *buf, size_t len) {
    uint32_t crc = 0xFFFFFFFFu;
    for (size_t i = 0; i < len; i++) {
        crc ^= (uint32_t)buf[i];
        for (uint32_t bit = 0; bit < 8; bit++) {
            if (crc & 1u) crc = (crc >> 1) ^ 0xEDB88320u;
            else crc >>= 1;
        }
    }
    return ~crc;
}
void kmain(void) {
    size_t n = (*(volatile uint32_t *)0x40000004u) & 63u;
    *(volatile uint32_t *)0x40000000u = crc32(DATA, n);
    for (;;) __asm__ volatile("wfi");
}
__attribute__((noreturn, section(".text.entry")))
void reset_handler(void) {
    for (uint8_t *s = &__data_load, *d = &__data_start; d < &__data_end; ) *d++ = *s++;
    for (uint8_t *b = &__bss_start; b < &__bss_end; ) *b++ = 0;
    kmain();
}
__attribute__((used, section(".vectors")))
void (*const VECTORS[16])(void) = {
    (void (*)(void))&__stack_top, reset_handler,
    default_irq, default_irq, default_irq, default_irq, default_irq,
    default_irq, default_irq, default_irq, default_irq, default_irq,
    default_irq, default_irq, default_irq, default_irq,
};
"#;
    for (board_lbl, board, opt, m_chk_src, m_wrp_src, c_src, c_entry) in [
        (
            "riscv64",
            rv.clone(),
            OptLevel::O2,
            m_crc_checked,
            m_crc_wrap.as_str(),
            c_crc_rv,
            "_start",
        ),
        (
            "cortex-m4",
            cm4.clone(),
            OptLevel::Oz,
            m_crc_cm4,
            m_crc_cm4_wrap.as_str(),
            c_crc_cm4,
            "reset_handler",
        ),
    ] {
        let m_chk_p = work_dir.join(format!("m_crc_chk_{board_lbl}.mantle"));
        let m_wrp_p = work_dir.join(format!("m_crc_wrp_{board_lbl}.mantle"));
        fs::write(&m_chk_p, m_chk_src).unwrap();
        fs::write(&m_wrp_p, m_wrp_src).unwrap();

        let m_chk = build_file(
            &m_chk_p,
            &CompileOptions {
                board: board.clone(),
                opt,
                build_dir: work_dir.join(format!("b_crc_chk_{board_lbl}")),
                ..CompileOptions::default()
            },
        )
        .unwrap();
        let m_wrp = build_file(
            &m_wrp_p,
            &CompileOptions {
                board: board.clone(),
                opt,
                build_dir: work_dir.join(format!("b_crc_wrp_{board_lbl}")),
                ..CompileOptions::default()
            },
        )
        .unwrap();
        let c = build_c_equivalent(
            work_dir,
            &format!("crc32_{board_lbl}"),
            c_src,
            &board,
            opt,
            c_entry,
        );

        let opt_s = opt.flag().trim_start_matches('-');
        println!(
            "| `crc32` (checked math) | `{board_lbl}` `{opt_s}` | {} B | {} B | {:+} B | {} B | {} B |",
            m_chk.audit.text_bytes,
            c.text,
            m_chk.audit.text_bytes as i64 - c.text as i64,
            stack_bytes(&m_chk.audit.stack),
            c.max_stack,
        );
        println!(
            "| `crc32` (wrapping `+%=`) | `{board_lbl}` `{opt_s}` | {} B | {} B | {:+} B | {} B | {} B |",
            m_wrp.audit.text_bytes,
            c.text,
            m_wrp.audit.text_bytes as i64 - c.text as i64,
            stack_bytes(&m_wrp.audit.stack),
            c.max_stack,
        );
    }

    // Case 3: Cortex-M4 Blinky with Vector Table + SysTick ISR vs C
    let c_cm4_blinky = r#"
#include <stdint.h>
extern uint8_t __stack_top;
extern uint8_t __data_load, __data_start, __data_end, __bss_start, __bss_end;
static volatile uint32_t TICKS = 0;
void default_irq(void) { for (;;) __asm__ volatile("wfi"); }
void systick_isr(void) { TICKS += 1; }
void kmain(void) {
    *(volatile uint32_t *)0xE000E014u = 15999u;
    *(volatile uint32_t *)0xE000E010u = 7u;
    uint32_t next = 500u;
    for (;;) {
        while (TICKS < next) {}
        *(volatile uint32_t *)0x40020014u ^= (1u << 5);
        next += 500u;
    }
}
__attribute__((noreturn, section(".text.entry")))
void reset_handler(void) {
    for (uint8_t *s = &__data_load, *d = &__data_start; d < &__data_end; ) *d++ = *s++;
    for (uint8_t *b = &__bss_start; b < &__bss_end; ) *b++ = 0;
    kmain();
}
__attribute__((used, section(".vectors")))
void (*const VECTORS[16])(void) = {
    (void (*)(void))&__stack_top, reset_handler,
    default_irq, default_irq, default_irq, default_irq, default_irq,
    default_irq, default_irq, default_irq, default_irq, default_irq,
    default_irq, default_irq, default_irq, systick_isr,
};
"#;
    let m_cm4 = build_file(
        Path::new("examples/cortex_m4_blinky.mantle"),
        &CompileOptions {
            board: cm4.clone(),
            opt: OptLevel::Oz,
            build_dir: work_dir.join("m_cm4_blinky"),
            ..CompileOptions::default()
        },
    )
    .unwrap();
    let c_cm4 = build_c_equivalent(
        work_dir,
        "cm4_blinky",
        c_cm4_blinky,
        &cm4,
        OptLevel::Oz,
        "reset_handler",
    );
    println!(
        "| `cortex_m4_blinky` (`.vectors` + reset + ISR) | `cortex-m4` `Oz` | {} B | {} B | {:+} B | {} B | {} B |",
        m_cm4.audit.text_bytes,
        c_cm4.text,
        m_cm4.audit.text_bytes as i64 - c_cm4.text as i64,
        stack_bytes(&m_cm4.audit.stack),
        c_cm4.max_stack,
    );
    println!();
}

// ============================================================================
// Suite 3: Deterministic Execution Microbenchmarks (`minstret` in QEMU RV64)
// ============================================================================

fn parse_metric_lines(stdout: &str) -> Vec<(String, u64, u64)> {
    let mut rows = Vec::new();
    for line in stdout.lines() {
        // Format: BENCH <name> <minstret> <checksum>
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() == 4 && parts[0] == "BENCH" {
            let insts: u64 = parts[2].parse().unwrap_or(0);
            let chk: u64 = parts[3].parse().unwrap_or(0);
            rows.push((parts[1].to_owned(), insts, chk));
        }
    }
    rows
}

fn run_qemu_icount(board: &BoardProfile, elf: &Path) -> String {
    let out = Command::new(&board.qemu_bin)
        .args([
            "-machine",
            &board.qemu_machine,
            "-bios",
            "none",
            "-icount",
            "shift=0",
            "-nographic",
            "-serial",
            "stdio",
            "-monitor",
            "none",
            "-kernel",
        ])
        .arg(elf)
        .output()
        .expect("failed to launch QEMU with -icount shift=0");
    assert!(
        out.status.success(),
        "QEMU -icount failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn run_runtime_suite(work_dir: &Path) {
    println!(
        "## 3. Deterministic Execution Microbenchmarks (`minstret` Retired Instructions in QEMU `riscv64` `-icount shift=0`, `--opt 2`)\n"
    );
    println!(
        "| Kernel | Mantle `minstret` | C (`clang -O2`) `minstret` | Ratio (Mantle / C) | Checksum Match |"
    );
    println!("| :--- | ---: | ---: | ---: | :---: |");

    let rv = BoardProfile::riscv64_qemu_virt();

    let mantle_bench_src = r#"
mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

mmio Power @ 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

@repr(C)
struct DmaDesc {
    addr: u64,
    len: u32,
    flags: u32,
}

@repr(C)
struct Packet {
    hdr: u64,
    payload: [u8; 512],
}

static mut BUF: [u8; 4096] = [0; 4096];
static mut RING_BUF: [u8; 64] = [0; 64];
static RING_HEAD: AtomicUsize = 0;
static RING_TAIL: AtomicUsize = 0;
static mut CRIT_HEAD: usize = 0;
static mut CRIT_TAIL: usize = 0;
static mut DMA_RING: [DmaDesc; 4] = [DmaDesc { addr: 0, len: 0, flags: 0 }; 4];
static mut COPY_SRC: [u8; 256] = [7; 256];

fn putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

fn puts(s: []const u8) {
    for b in s { putc(b); }
}

fn put_u64(v: u64) {
    if v == 0 { putc('0'); return; }
    let mut digits: [u8; 20] = [0; 20];
    let mut n: usize = 0;
    let mut cur: u64 = v;
    while cur > 0 {
        digits[n] = ('0' as u8) + ((cur % 10) as u8);
        cur = cur / 10;
        n += 1;
    }
    while n > 0 {
        n -= 1;
        putc(digits[n]);
    }
}

fn rdinstret() -> u64 {
    let mut c: u64 = 0;
    asm("csrr {out}, minstret", out = out(reg) c, clobber("memory"));
    return c;
}

fn report(name: []const u8, insts: u64, chk: u64) {
    puts("BENCH ");
    puts(name);
    putc(' ');
    put_u64(insts);
    putc(' ');
    put_u64(chk);
    putc('\n');
}

fn kernel_crc32_checked(buf: []const u8) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    let mut i: usize = 0;
    while i < buf.len {
        crc ^= buf[i] as u32;
        let mut bit: u32 = 0;
        while bit < 8 {
            if (crc & 1) != 0 { crc = (crc >> 1) ^ 0xEDB8_8320; } else { crc = crc >> 1; }
            bit += 1;
        }
        i += 1;
    }
    return ~crc;
}

fn kernel_crc32_wrapping(buf: []const u8) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    let mut i: usize = 0;
    while i < buf.len {
        crc ^= buf[i] as u32;
        let mut bit: u32 = 0;
        while bit < 8 {
            if (crc & 1) != 0 { crc = (crc >> 1) ^ 0xEDB8_8320; } else { crc = crc >> 1; }
            bit +%= 1;
        }
        i +%= 1;
    }
    return ~crc;
}

fn kernel_ring_atomic() -> u64 {
    RING_HEAD.store(0);
    RING_TAIL.store(0);
    let mut acc: u64 = 0;
    let mut i: u64 = 0;
    while i < 1024 {
        let h: usize = RING_HEAD.load();
        RING_BUF[h] = (i & 0xff) as u8;
        RING_HEAD.store((h +% 1) & 63);
        let t: usize = RING_TAIL.load();
        acc +%= RING_BUF[t] as u64;
        RING_TAIL.store((t +% 1) & 63);
        i +%= 1;
    }
    return acc;
}

fn kernel_ring_critical() -> u64 {
    CRIT_HEAD = 0;
    CRIT_TAIL = 0;
    let mut acc: u64 = 0;
    let mut i: u64 = 0;
    while i < 1024 {
        critical {
            RING_BUF[CRIT_HEAD] = (i & 0xff) as u8;
            CRIT_HEAD = (CRIT_HEAD +% 1) & 63;
            acc +%= RING_BUF[CRIT_TAIL] as u64;
            CRIT_TAIL = (CRIT_TAIL +% 1) & 63;
        }
        i +%= 1;
    }
    return acc;
}

fn kernel_match_fsm(buf: []const u8) -> u64 {
    let mut acc: u64 = 0;
    let mut i: usize = 0;
    while i < 2048 {
        let b: u8 = buf[i];
        let v: u64 = match b & 7 {
            0 => 3,
            1 => 7,
            2 => 11,
            3 => 13,
            4 => 17,
            5 => 19,
            6 => 23,
            _ => 29,
        };
        acc +%= v;
        i +%= 1;
    }
    return acc;
}

fn kernel_dma_volatile(buf_addr: usize) -> u64 {
    let ring: *volatile DmaDesc = &mut DMA_RING[0] as *volatile DmaDesc;
    ring[0].addr = buf_addr as u64;
    ring[0].len = 1024;
    ring[0].flags = 1;
    let rx: []volatile u8 = (buf_addr as *volatile u8)[0..1024];
    let mut acc: u64 = 0;
    let mut i: usize = 0;
    while i < 1024 {
        acc +%= rx[i] as u64;
        i +%= 1;
    }
    return acc +% (ring[0].len as u64);
}

fn kernel_buf_zero_512() -> u64 {
    let mut acc: u64 = 0;
    let mut r: u64 = 0;
    while r < 16 {
        let mut buf: [u8; 512] = [0; 512];
        buf[0] = r as u8;
        buf[511] = (r +% 1) as u8;
        let ptr: usize = &mut buf[0] as usize;
        asm("/* {p} */", p = in(reg) ptr, clobber("memory"));
        acc +%= (buf[0] as u64) +% (buf[255] as u64) +% (buf[511] as u64);
        r +%= 1;
    }
    return acc;
}

fn kernel_buf_copy_256() -> u64 {
    let mut acc: u64 = 0;
    let mut r: u64 = 0;
    while r < 16 {
        COPY_SRC[0] = r as u8;
        let mut cp: [u8; 256] = COPY_SRC;
        let ptr: usize = &mut cp[0] as usize;
        asm("/* {p} */", p = in(reg) ptr, clobber("memory"));
        acc +%= (cp[0] as u64) +% (cp[128] as u64) +% (cp[255] as u64);
        r +%= 1;
    }
    return acc;
}

fn kernel_struct_zero_512() -> u64 {
    let mut acc: u64 = 0;
    let mut r: u64 = 0;
    while r < 16 {
        let mut p: Packet = Packet { hdr: r, payload: [0; 512] };
        p.payload[0] = r as u8;
        p.payload[511] = (r +% 1) as u8;
        let ptr: usize = &mut p.payload[0] as usize;
        asm("/* {x} */", x = in(reg) ptr, clobber("memory"));
        acc +%= p.hdr +% (p.payload[0] as u64) +% (p.payload[511] as u64);
        r +%= 1;
    }
    return acc;
}

@entry
fn kmain() -> ! {
    let boot_insts: u64 = rdinstret();
    report("boot_auto_reset", boot_insts, 1);

    let mut idx: usize = 0;
    while idx < 4096 {
        BUF[idx] = ((idx *% 37 +% 13) & 0xff) as u8;
        idx +%= 1;
    }

    let t0 = rdinstret();
    let c1 = kernel_crc32_checked(BUF[0..4096]) as u64;
    let t1 = rdinstret();
    report("crc32_4k_checked", t1 -% t0, c1);

    let t2 = rdinstret();
    let c2 = kernel_crc32_wrapping(BUF[0..4096]) as u64;
    let t3 = rdinstret();
    report("crc32_4k_wrapping", t3 -% t2, c2);

    let t4 = rdinstret();
    let c3 = kernel_ring_atomic();
    let t5 = rdinstret();
    report("ring_1k_atomic", t5 -% t4, c3);

    let t6 = rdinstret();
    let c4 = kernel_ring_critical();
    let t7 = rdinstret();
    report("ring_1k_critical", t7 -% t6, c4);

    let t8 = rdinstret();
    let c5 = kernel_match_fsm(BUF[0..2048]);
    let t9 = rdinstret();
    report("fsm_switch_2k", t9 -% t8, c5);

    let buf_addr = &mut BUF[0] as usize;
    let t10 = rdinstret();
    let c6 = kernel_dma_volatile(buf_addr);
    let t11 = rdinstret();
    report("dma_volatile_1k", t11 -% t10, c6);

    let t12 = rdinstret();
    let c7 = kernel_buf_zero_512();
    let t13 = rdinstret();
    report("buf_zero_512_x16", t13 -% t12, c7);

    let t14 = rdinstret();
    let c8 = kernel_buf_copy_256();
    let t15 = rdinstret();
    report("buf_copy_256_x16", t15 -% t14, c8);

    let t16 = rdinstret();
    let c9 = kernel_struct_zero_512();
    let t17 = rdinstret();
    report("struct_zero_512_x16", t17 -% t16, c9);

    Power.finisher = 0x5555;
    loop { asm("wfi"); }
}
"#;

    let c_bench_src = r#"
#include <stdint.h>
#include <stddef.h>
#include <stdatomic.h>

struct DmaDesc { uint64_t addr; uint32_t len; uint32_t flags; };
struct Packet { uint64_t hdr; uint8_t payload[512]; };

static uint8_t BUF[4096];
static uint8_t RING_BUF[64];
_Atomic size_t RING_HEAD = 0;
_Atomic size_t RING_TAIL = 0;
static size_t CRIT_HEAD = 0;
static size_t CRIT_TAIL = 0;
static struct DmaDesc DMA_RING[4];
static uint8_t COPY_SRC[256] __attribute__((aligned(8))) = { [0 ... 255] = 7 };

static void putc_uart(uint8_t c) {
    volatile uint8_t *lsr = (volatile uint8_t *)0x10000005ULL;
    volatile uint8_t *thr = (volatile uint8_t *)0x10000000ULL;
    while (((*lsr) & 0x20u) == 0) {}
    *thr = c;
}
static void puts_uart(const char *s) { while (*s) putc_uart((uint8_t)*s++); }
static void put_u64(uint64_t v) {
    if (v == 0) { putc_uart('0'); return; }
    char d[20]; int n = 0;
    while (v > 0) { d[n++] = (char)('0' + (v % 10)); v /= 10; }
    while (n > 0) putc_uart((uint8_t)d[--n]);
}
static inline uint64_t rdinstret(void) {
    uint64_t c;
    __asm__ volatile("csrr %0, minstret" : "=r"(c) :: "memory");
    return c;
}
static void report(const char *name, uint64_t insts, uint64_t chk) {
    puts_uart("BENCH "); puts_uart(name); putc_uart(' ');
    put_u64(insts); putc_uart(' '); put_u64(chk); putc_uart('\n');
}

__attribute__((noinline))
static uint32_t kernel_crc32(const uint8_t *buf, size_t len) {
    uint32_t crc = 0xFFFFFFFFu;
    for (size_t i = 0; i < len; i++) {
        crc ^= (uint32_t)buf[i];
        for (uint32_t bit = 0; bit < 8; bit++) {
            if (crc & 1u) crc = (crc >> 1) ^ 0xEDB88320u;
            else crc >>= 1;
        }
    }
    return ~crc;
}

__attribute__((noinline))
static uint64_t kernel_ring_atomic(void) {
    atomic_store_explicit(&RING_HEAD, 0, memory_order_release);
    atomic_store_explicit(&RING_TAIL, 0, memory_order_release);
    uint64_t acc = 0;
    for (uint64_t i = 0; i < 1024; i++) {
        size_t h = atomic_load_explicit(&RING_HEAD, memory_order_acquire);
        RING_BUF[h] = (uint8_t)(i & 0xff);
        atomic_store_explicit(&RING_HEAD, (h + 1) & 63, memory_order_release);
        size_t t = atomic_load_explicit(&RING_TAIL, memory_order_acquire);
        acc += RING_BUF[t];
        atomic_store_explicit(&RING_TAIL, (t + 1) & 63, memory_order_release);
    }
    return acc;
}

__attribute__((noinline))
static uint64_t kernel_ring_critical(void) {
    CRIT_HEAD = 0; CRIT_TAIL = 0;
    uint64_t acc = 0;
    for (uint64_t i = 0; i < 1024; i++) {
        uint64_t saved;
        __asm__ volatile("csrrci %0, mstatus, 8" : "=&r"(saved) :: "memory");
        RING_BUF[CRIT_HEAD] = (uint8_t)(i & 0xff);
        CRIT_HEAD = (CRIT_HEAD + 1) & 63;
        acc += RING_BUF[CRIT_TAIL];
        CRIT_TAIL = (CRIT_TAIL + 1) & 63;
        __asm__ volatile("csrw mstatus, %0" :: "r"(saved) : "memory");
    }
    return acc;
}

__attribute__((noinline))
static uint64_t kernel_match_fsm(const uint8_t *buf) {
    uint64_t acc = 0;
    for (size_t i = 0; i < 2048; i++) {
        uint64_t v;
        switch (buf[i] & 7u) {
            case 0: v = 3; break;
            case 1: v = 7; break;
            case 2: v = 11; break;
            case 3: v = 13; break;
            case 4: v = 17; break;
            case 5: v = 19; break;
            case 6: v = 23; break;
            default: v = 29; break;
        }
        acc += v;
    }
    return acc;
}

__attribute__((noinline))
static uint64_t kernel_dma_volatile(uintptr_t buf_addr) {
    volatile struct DmaDesc *ring = (volatile struct DmaDesc *)&DMA_RING[0];
    ring[0].addr = (uint64_t)buf_addr;
    ring[0].len = 1024;
    ring[0].flags = 1;
    volatile uint8_t *rx = (volatile uint8_t *)buf_addr;
    uint64_t acc = 0;
    for (size_t i = 0; i < 1024; i++) acc += rx[i];
    return acc + ring[0].len;
}

__attribute__((noinline))
static uint64_t kernel_buf_zero_512(void) {
    uint64_t acc = 0;
    for (uint64_t r = 0; r < 16; r++) {
        uint64_t words[64];
        for (size_t w = 0; w < 64; w++) words[w] = 0;
        uint8_t *buf = (uint8_t *)words;
        buf[0] = (uint8_t)r;
        buf[511] = (uint8_t)(r + 1);
        __asm__ volatile("/* %0 */" :: "r"(buf) : "memory");
        acc += (uint64_t)buf[0] + (uint64_t)buf[255] + (uint64_t)buf[511];
    }
    return acc;
}

__attribute__((noinline))
static uint64_t kernel_buf_copy_256(void) {
    uint64_t acc = 0;
    for (uint64_t r = 0; r < 16; r++) {
        COPY_SRC[0] = (uint8_t)r;
        uint64_t dst_w[32];
        const uint64_t *src_w = (const uint64_t *)COPY_SRC;
        for (size_t w = 0; w < 32; w++) dst_w[w] = src_w[w];
        uint8_t *cp = (uint8_t *)dst_w;
        __asm__ volatile("/* %0 */" :: "r"(cp) : "memory");
        acc += (uint64_t)cp[0] + (uint64_t)cp[128] + (uint64_t)cp[255];
    }
    return acc;
}

__attribute__((noinline))
static uint64_t kernel_struct_zero_512(void) {
    uint64_t acc = 0;
    for (uint64_t r = 0; r < 16; r++) {
        struct Packet p;
        p.hdr = r;
        uint64_t *w = (uint64_t *)p.payload;
        for (size_t i = 0; i < 64; i++) w[i] = 0;
        p.payload[0] = (uint8_t)r;
        p.payload[511] = (uint8_t)(r + 1);
        __asm__ volatile("/* %0 */" :: "r"(p.payload) : "memory");
        acc += p.hdr + (uint64_t)p.payload[0] + (uint64_t)p.payload[511];
    }
    return acc;
}

void kmain(void) {
    uint64_t boot_insts = rdinstret();
    report("boot_naked_start", boot_insts, 1);

    for (size_t i = 0; i < 4096; i++) BUF[i] = (uint8_t)((i * 37 + 13) & 0xff);

    uint64_t t0 = rdinstret();
    uint64_t c1 = kernel_crc32(BUF, 4096);
    uint64_t t1 = rdinstret();
    report("crc32_4k", t1 - t0, c1);

    uint64_t t2 = rdinstret();
    uint64_t c2 = kernel_ring_atomic();
    uint64_t t3 = rdinstret();
    report("ring_1k_atomic", t3 - t2, c2);

    uint64_t t4 = rdinstret();
    uint64_t c3 = kernel_ring_critical();
    uint64_t t5 = rdinstret();
    report("ring_1k_critical", t5 - t4, c3);

    uint64_t t6 = rdinstret();
    uint64_t c4 = kernel_match_fsm(BUF);
    uint64_t t7 = rdinstret();
    report("fsm_switch_2k", t7 - t6, c4);

    uint64_t t8 = rdinstret();
    uint64_t c5 = kernel_dma_volatile((uintptr_t)&BUF[0]);
    uint64_t t9 = rdinstret();
    report("dma_volatile_1k", t9 - t8, c5);

    uint64_t t10 = rdinstret();
    uint64_t c6 = kernel_buf_zero_512();
    uint64_t t11 = rdinstret();
    report("buf_zero_512_x16", t11 - t10, c6);

    uint64_t t12 = rdinstret();
    uint64_t c7 = kernel_buf_copy_256();
    uint64_t t13 = rdinstret();
    report("buf_copy_256_x16", t13 - t12, c7);

    uint64_t t14 = rdinstret();
    uint64_t c8 = kernel_struct_zero_512();
    uint64_t t15 = rdinstret();
    report("struct_zero_512_x16", t15 - t14, c8);

    *(volatile uint32_t *)0x00100000ULL = 0x5555u;
    for (;;) __asm__ volatile("wfi");
}

__attribute__((naked, noreturn, section(".text.entry")))
void _start(void) {
    __asm__ volatile("la sp, __stack_top; tail kmain");
}
"#;

    // Build & run Mantle runtime benchmark
    let m_path = work_dir.join("rt_mantle.mantle");
    fs::write(&m_path, mantle_bench_src).unwrap();
    let m_built = build_file(
        &m_path,
        &CompileOptions {
            board: rv.clone(),
            opt: OptLevel::O2,
            build_dir: work_dir.join("rt_m_build"),
            ..CompileOptions::default()
        },
    )
    .expect("Mantle runtime bench build failed");
    let m_stdout = run_qemu_icount(&rv, &m_built.elf_path);
    let m_rows = parse_metric_lines(&m_stdout);

    // Build & run C runtime benchmark
    let _ = build_c_equivalent(work_dir, "rt_c", c_bench_src, &rv, OptLevel::O2, "_start");
    let c_elf = work_dir.join("c_rt_c_O2/rt_c.elf");
    let c_stdout = run_qemu_icount(&rv, &c_elf);
    let c_rows = parse_metric_lines(&c_stdout);

    let find = |rows: &[(String, u64, u64)], name: &str| -> (u64, u64) {
        rows.iter()
            .find(|(n, _, _)| n == name)
            .map(|(_, i, c)| (*i, *c))
            .unwrap_or_else(|| panic!("missing benchmark metric '{name}'"))
    };

    let pairs = [
        ("CRC32 4 KiB (checked math)", "crc32_4k_checked", "crc32_4k"),
        (
            "CRC32 4 KiB (wrapping `+%=`)",
            "crc32_4k_wrapping",
            "crc32_4k",
        ),
        (
            "Ring buffer 1k (`AtomicUsize`)",
            "ring_1k_atomic",
            "ring_1k_atomic",
        ),
        (
            "Ring buffer 1k (`critical` IRQ mask)",
            "ring_1k_critical",
            "ring_1k_critical",
        ),
        (
            "FSM `match`/`switch` 2 KiB",
            "fsm_switch_2k",
            "fsm_switch_2k",
        ),
        (
            "Volatile DMA ring + 1 KiB slice",
            "dma_volatile_1k",
            "dma_volatile_1k",
        ),
        (
            "Stack buffer zero-init `[0; 512]` (16x)",
            "buf_zero_512_x16",
            "buf_zero_512_x16",
        ),
        (
            "Array copy `[u8; 256]` (16x)",
            "buf_copy_256_x16",
            "buf_copy_256_x16",
        ),
        (
            "Struct embedded `[0; 512]` (16x)",
            "struct_zero_512_x16",
            "struct_zero_512_x16",
        ),
    ];

    for (label, m_key, c_key) in pairs {
        let (mi, mchk) = find(&m_rows, m_key);
        let (ci, cchk) = find(&c_rows, c_key);
        assert_eq!(
            mchk, cchk,
            "checksum mismatch on {label}: Mantle={mchk}, C={cchk}"
        );
        let ratio = mi as f64 / ci.max(1) as f64;
        println!("| {label} | {mi} | {ci} | **{ratio:.2}x** | ok (`{mchk}`) |");
    }

    // Boot overhead row (auto __mantle_reset zeroing ~4.2 KiB .bss vs naked _start skipping .bss)
    let (m_boot, _) = find(&m_rows, "boot_auto_reset");
    let (c_boot, _) = find(&c_rows, "boot_naked_start");
    println!(
        "| Boot to `kmain` (auto `.bss` zero vs. raw `_start`) | {m_boot} | {c_boot} | — | — |"
    );
    println!();
}
