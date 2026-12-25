use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use mantle::driver::{CompileOptions, OptLevel, build_file};
use mantle::layout::BoardProfile;
use mantle::qemu;

fn temp_build_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mantle_test_{}_{}", name, std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn e2e_hello_uart_boots_in_qemu_o2_and_oz() {
    let example = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/hello_uart.mantle");

    for (label, opt) in [("o2", OptLevel::O2), ("oz", OptLevel::Oz)] {
        let dir = temp_build_dir(label);
        let opts = CompileOptions {
            board: BoardProfile::riscv64_qemu_virt(),
            opt,
            build_dir: dir.clone(),
            ..CompileOptions::default()
        };

        let built = build_file(&example, &opts).expect("build failed");
        assert_eq!(built.entry_addr, 0x8000_0000);

        let res = qemu::run_captured(&opts.board, &built.elf_path, Duration::from_secs(10))
            .expect("qemu run failed");
        assert_eq!(
            res.exit_code, 0,
            "QEMU exited with {}: stderr={}",
            res.exit_code, res.stderr
        );
        assert_eq!(res.stdout, "hello from mantle\n");

        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn e2e_arithmetic_control_flow_and_decimal_uart() {
    let dir = temp_build_dir("arith");
    let src_path = dir.join("arith.mantle");
    fs::write(
        &src_path,
        r#"
const LIMIT: u64 = 10;

mmio Uart0 at 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

mmio Power at 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

@no_fp
fn uart_putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

@no_fp
fn uart_puts(s: []const u8) {
    for b in s {
        uart_putc(b);
    }
}

@no_fp
fn put_two_digits(v: u64) {
    let tens: u8 = ((v / 10) as u8) + 48;
    let ones: u8 = ((v % 10) as u8) + 48;
    uart_putc(tens);
    uart_putc(ones);
}

@no_fp
fn sum_up_to(n: u64) -> u64 {
    let mut i: u64 = 1;
    let mut acc: u64 = 0;
    while i <= n {
        if i != 5 {
            acc += i;
        }
        i += 1;
    }
    return acc;
}

@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain" : : : "noreturn");
}

@no_fp
fn kmain() -> ! {
    // 1+2+3+4+6+7+8+9+10 = 50
    let s: u64 = sum_up_to(LIMIT);
    uart_puts("sum=");
    put_two_digits(s);
    uart_putc('\n');
    Power.finisher = 0x5555;
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();

    let opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("build"),
        ..CompileOptions::default()
    };

    let built = build_file(&src_path, &opts).expect("build failed");
    let res = qemu::run_captured(&opts.board, &built.elf_path, Duration::from_secs(10))
        .expect("qemu run failed");
    assert_eq!(res.exit_code, 0, "stderr={}", res.stderr);
    assert_eq!(res.stdout, "sum=50\n");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_structs_enums_and_arrays_in_qemu() {
    let dir = temp_build_dir("aggregates");
    let src_path = dir.join("aggregates.mantle");
    fs::write(
        &src_path,
        r#"
mmio Uart0 at 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

mmio Power at 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

enum Mode: u8 {
    Off = 0,
    Active = 3,
}

@packed
struct Frame {
    kind: u8,
    mode: Mode,
}

fn uart_putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

fn uart_puts(s: []const u8) {
    for b in s {
        uart_putc(b);
    }
}

@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain" : : : "noreturn");
}

fn kmain() -> ! {
    let mut f = Frame { kind: 'P', mode: Mode::Off };
    f.mode = Mode::Active;

    let mut scratch: [u8; 64] = [0; 64];
    scratch[0] = f.kind;
    scratch[1] = (f.mode as u8) + 48;

    let prefix: [u8; 3] = ['o', 'k', ':'];
    for ch in prefix {
        uart_putc(ch);
    }
    uart_putc(scratch[0]);
    uart_putc(scratch[1]);
    uart_putc('\n');

    Power.finisher = 0x5555;
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();

    let opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("build"),
        ..CompileOptions::default()
    };

    let built = build_file(&src_path, &opts).expect("build failed");
    let res = qemu::run_captured(&opts.board, &built.elf_path, Duration::from_secs(10))
        .expect("qemu run failed");
    assert_eq!(res.exit_code, 0, "stderr={}", res.stderr);
    assert_eq!(res.stdout, "ok:P3\n");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_stack_budget_enforced_from_stack_sizes() {
    use mantle::stack_audit::StackUsage;

    let dir = temp_build_dir("stack_budget");
    let src_path = dir.join("stack_budget.mantle");
    // Use -O0 so the 2048-byte array definitely stays allocated in the stack frame.
    fs::write(
        &src_path,
        r#"
mmio Uart0 at 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

mmio Power at 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

fn uart_putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

fn heavy() -> u8 {
    let mut big: [u8; 2048] = [0; 2048];
    big[1024] = 'S';
    return big[1024];
}

@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain" : : : "noreturn");
}

fn kmain() -> ! {
    uart_putc(heavy());
    uart_putc('\n');
    Power.finisher = 0x5555;
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();

    // 1. Tight 512-byte stack budget MUST fail post-link stack audit.
    let mut tight_board = BoardProfile::riscv64_qemu_virt();
    tight_board.stack_size = 512;
    let tight_opts = CompileOptions {
        board: tight_board,
        opt: OptLevel::O0,
        build_dir: dir.join("build_tight"),
        ..CompileOptions::default()
    };
    let err = build_file(&src_path, &tight_opts).expect_err("expected stack budget overflow");
    assert!(
        err.contains("stack budget exceeded"),
        "unexpected error: {err}"
    );
    assert!(err.contains("heavy"), "expected call trace in error: {err}");

    // 2. Generous 4096-byte budget MUST succeed, report >= 2048 B stack, and boot in QEMU.
    let mut ok_board = BoardProfile::riscv64_qemu_virt();
    ok_board.stack_size = 4096;
    let ok_opts = CompileOptions {
        board: ok_board,
        opt: OptLevel::O0,
        build_dir: dir.join("build_ok"),
        ..CompileOptions::default()
    };
    let built = build_file(&src_path, &ok_opts).expect("expected build to fit in 4096 B stack");
    match built.audit.stack {
        StackUsage::Bounded { max_bytes, .. } => {
            assert!(
                max_bytes >= 2048,
                "expected at least 2048 B stack usage, got {max_bytes}"
            );
        }
        other => panic!("expected bounded stack usage, got {other:?}"),
    }

    let res = qemu::run_captured(&ok_opts.board, &built.elf_path, Duration::from_secs(10))
        .expect("qemu run failed");
    assert_eq!(res.exit_code, 0);
    assert_eq!(res.stdout, "S\n");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_mantle_toml_multifile_project() {
    use mantle::project::load_manifest;

    let dir = temp_build_dir("multifile");
    let src_dir = dir.join("src");
    let drivers_dir = src_dir.join("drivers");
    fs::create_dir_all(&drivers_dir).unwrap();

    fs::write(
        dir.join("mantle.toml"),
        r#"
[package]
name = "multi_demo"
entry = "src/main.mantle"

[target]
board = "riscv64-qemu-virt"
opt = "z"

[memory]
ram = { origin = 0x8000_0000, length = "64M" }
stack = "32K"
"#,
    )
    .unwrap();

    fs::write(
        drivers_dir.join("uart.mantle"),
        r#"
mmio Uart0 at 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

fn uart_putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

fn uart_puts(s: []const u8) {
    for b in s {
        uart_putc(b);
    }
}
"#,
    )
    .unwrap();

    fs::write(
        src_dir.join("main.mantle"),
        r#"
import "drivers/uart.mantle";

mmio Power at 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain" : : : "noreturn");
}

fn kmain() -> ! {
    uart_puts("multi-file ok\n");
    Power.finisher = 0x5555;
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();

    let manifest = load_manifest(&dir.join("mantle.toml")).expect("manifest load failed");
    assert_eq!(manifest.name, "multi_demo");
    assert_eq!(manifest.board.stack_size, 32 * 1024);
    assert_eq!(manifest.board.ram_length, 64 * 1024 * 1024);
    assert_eq!(manifest.opt, OptLevel::Oz);

    let opts = manifest.to_compile_options();
    let built = build_file(&manifest.entry, &opts).expect("multi-file build failed");
    let res = qemu::run_captured(&opts.board, &built.elf_path, Duration::from_secs(10))
        .expect("qemu run failed");
    assert_eq!(res.exit_code, 0, "stderr={}", res.stderr);
    assert_eq!(res.stdout, "multi-file ok\n");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_format_bin_and_hex() {
    use mantle::objfmt::OutputFormat;

    let example = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/hello_uart.mantle");
    let dir = temp_build_dir("formats");

    let bin_opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        format: OutputFormat::Bin,
        build_dir: dir.join("bin_build"),
        ..CompileOptions::default()
    };
    let bin_out = build_file(&example, &bin_opts).expect("bin build failed");
    assert!(bin_out.artifact_path.ends_with("hello_uart.bin"));
    let bin_bytes = fs::read(&bin_out.artifact_path).unwrap();
    assert!(bin_bytes.len() >= 72);
    assert!(
        bin_bytes
            .windows(b"hello from mantle\n".len())
            .any(|w| w == b"hello from mantle\n"),
        "expected string payload in flat .bin image"
    );

    let hex_opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        format: OutputFormat::Hex,
        build_dir: dir.join("hex_build"),
        ..CompileOptions::default()
    };
    let hex_out = build_file(&example, &hex_opts).expect("hex build failed");
    assert!(hex_out.artifact_path.ends_with("hello_uart.hex"));
    let hex_text = fs::read_to_string(&hex_out.artifact_path).unwrap();
    assert!(hex_text.starts_with(":0200000480007A\n"));
    assert!(hex_text.contains(":040000058000000077\n"));
    assert!(hex_text.ends_with(":00000001FF\n"));
    // Verify checksum of every Intel HEX record
    for line in hex_text.lines() {
        let raw = line.strip_prefix(':').expect("missing ':' prefix");
        let bytes: Vec<u8> = (0..raw.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&raw[i..i + 2], 16).unwrap())
            .collect();
        let sum: u8 = bytes.iter().fold(0u8, |a, &b| a.wrapping_add(b));
        assert_eq!(sum, 0, "invalid Intel HEX checksum on line: {line}");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_namespaced_imports_in_qemu() {
    let dir = temp_build_dir("namespaced");
    let drivers_dir = dir.join("drivers");
    fs::create_dir_all(&drivers_dir).unwrap();

    fs::write(
        drivers_dir.join("uart.mantle"),
        r#"
mmio Uart0 at 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

const TAG: u8 = 'A';

enum Mode: u8 {
    Slow = 0,
    Fast = 1,
}

fn putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

fn puts(s: []const u8) {
    for b in s {
        putc(b);
    }
}
"#,
    )
    .unwrap();

    // Second module also defines `puts` and `TAG` — must NOT collide!
    fs::write(
        drivers_dir.join("alt.mantle"),
        r#"
import uart from "uart.mantle";

const TAG: u8 = 'B';

fn puts(s: []const u8) {
    uart.puts(s);
}
"#,
    )
    .unwrap();

    let main_path = dir.join("main.mantle");
    fs::write(
        &main_path,
        r#"
import uart from "drivers/uart.mantle";
import alt from "drivers/alt.mantle";

mmio Power at 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain" : : : "noreturn");
}

fn kmain() -> ! {
    let m: uart.Mode = uart.Mode::Fast;
    alt.puts("ns:");
    uart.putc(uart.TAG);
    uart.putc(alt.TAG);
    if m == uart.Mode::Fast {
        uart.putc('\n');
    }
    Power.finisher = 0x5555;
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();

    let opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("build"),
        ..CompileOptions::default()
    };

    let built = build_file(&main_path, &opts).expect("namespaced build failed");
    let res = qemu::run_captured(&opts.board, &built.elf_path, Duration::from_secs(10))
        .expect("qemu run failed");
    assert_eq!(res.exit_code, 0, "stderr={}", res.stderr);
    assert_eq!(res.stdout, "ns:AB\n");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_wait_timeout_executes_in_qemu() {
    let dir = temp_build_dir("wait_timeout");
    let src_path = dir.join("wait_timeout.mantle");
    fs::write(
        &src_path,
        r#"
mmio Uart0 at 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 {
        data_ready: bit 0,
        tx_empty: bit 5,
    },
}

mmio Power at 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

fn uart_putc(c: u8) {
    wait Uart0.lsr.tx_empty or 1000 {
        return;
    }
    Uart0.thr = c;
}

fn uart_puts(s: []const u8) {
    for b in s {
        uart_putc(b);
    }
}

fn rx_poll_times_out() -> bool {
    wait Uart0.lsr.data_ready or 8 {
        return true;
    }
    return false;
}

@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain" : : : "noreturn");
}

fn kmain() -> ! {
    if rx_poll_times_out() {
        uart_puts("timeout=ok\n");
    } else {
        uart_puts("timeout=bad\n");
    }
    Power.finisher = 0x5555;
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();

    let opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("build"),
        ..CompileOptions::default()
    };

    let built = build_file(&src_path, &opts).expect("wait_timeout build failed");
    let res = qemu::run_captured(&opts.board, &built.elf_path, Duration::from_secs(10))
        .expect("qemu run failed");
    assert_eq!(res.exit_code, 0, "stderr={}", res.stderr);
    assert_eq!(res.stdout, "timeout=ok\n");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_cross_target_aarch64_and_cortex_m4_build() {
    use mantle::objfmt::OutputFormat;

    let dir = temp_build_dir("cross_targets");

    // 1. AArch64 QEMU virt ELF64 + .bin
    let aarch64_src = dir.join("aarch64_app.mantle");
    fs::write(
        &aarch64_src,
        r#"
mmio Pl011 at 0x0900_0000 {
    dr: wo u32 @ 0x00,
    fr: ro u32 @ 0x18 { tx_full: bit 5 },
}

fn putc(c: u8) {
    wait !Pl011.fr.tx_full;
    Pl011.dr = c as u32;
}

@entry
fn _start() -> ! {
    putc('A');
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();
    let aarch64_opts = CompileOptions {
        board: BoardProfile::aarch64_qemu_virt(),
        opt: OptLevel::O2,
        format: OutputFormat::Bin,
        build_dir: dir.join("build_aarch64"),
        ..CompileOptions::default()
    };
    let a64 = build_file(&aarch64_src, &aarch64_opts).expect("aarch64 build failed");
    assert_eq!(a64.entry_addr, 0x4000_0000);
    assert!(a64.artifact_bytes > 0);

    // 2. ARM Cortex-M4 (thumbv7em-none-eabi) ELF32 + .hex + .stack_sizes audit
    let cm4_src = dir.join("cm4_app.mantle");
    fs::write(
        &cm4_src,
        r#"
mmio Gpio at 0x4002_0000 {
    odr: rw u32 @ 0x14 { led: bit 5 },
}

@irq
fn systick_isr() {
    Gpio.odr.led = true;
}

@entry
fn _start() -> ! {
    Gpio.odr.led = true;
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();
    let cm4_opts = CompileOptions {
        board: BoardProfile::arm_cortex_m4(),
        opt: OptLevel::Oz,
        format: OutputFormat::Hex,
        build_dir: dir.join("build_cm4"),
        ..CompileOptions::default()
    };
    let cm4 = build_file(&cm4_src, &cm4_opts).expect("cortex-m4 build failed");
    // Entry address on Thumb has LSB=1 (0x0800_0001)
    assert_eq!(cm4.entry_addr & !1, 0x0800_0000);
    let hex = fs::read_to_string(&cm4.artifact_path).unwrap();
    assert!(hex.starts_with(":020000040800F2\n"));
    assert!(hex.ends_with(":00000001FF\n"));

    let _ = fs::remove_dir_all(&dir);
}
