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

mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

mmio Power @ 0x0010_0000 {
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
    asm("la sp, __stack_top; tail kmain", options(noreturn));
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
mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

mmio Power @ 0x0010_0000 {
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

pub fn uart_puts(s: []const u8) {
    for b in s {
        uart_putc(b);
    }
}

@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain", options(noreturn));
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
mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

mmio Power @ 0x0010_0000 {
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
    asm("la sp, __stack_top; tail kmain", options(noreturn));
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
mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

fn uart_putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

pub fn uart_puts(s: []const u8) {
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

mmio Power @ 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain", options(noreturn));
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
mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

pub const TAG: u8 = 'A';

pub enum Mode: u8 {
    Slow = 0,
    Fast = 1,
}

pub fn putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

pub fn puts(s: []const u8) {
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

pub const TAG: u8 = 'B';

pub fn puts(s: []const u8) {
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

mmio Power @ 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain", options(noreturn));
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
mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 {
        data_ready: bit 0,
        tx_empty: bit 5,
    },
}

mmio Power @ 0x0010_0000 {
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
    asm("la sp, __stack_top; tail kmain", options(noreturn));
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
mmio Pl011 @ 0x0900_0000 {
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
mmio Gpio @ 0x4002_0000 {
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
    // 16-entry `.vectors` (64 B = 0x40) starts at 0x0800_0000; `__mantle_reset` follows at 0x0800_0040 (Thumb LSB=1).
    assert_eq!(cm4.entry_addr & !1, 0x0800_0040);
    assert_eq!(cm4.entry_addr & 1, 1);
    let hex = fs::read_to_string(&cm4.artifact_path).unwrap();
    assert!(hex.starts_with(":020000040800F2\n"));
    assert!(hex.ends_with(":00000001FF\n"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_static_pointers_match_slice_and_named_asm_in_qemu() {
    let dir = temp_build_dir("core_primitives");
    let src_path = dir.join("primitives.mantle");
    fs::write(
        &src_path,
        r#"
mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

mmio Power @ 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

enum Tag: u8 {
    Digit,
    Lower,
    Other,
}

struct RingBuf {
    len: usize,
    buf: [u8; 32],
}

static DIGITS: [u8; 10] = ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9'];
static mut SEED: u64 = 10;
static mut RING: RingBuf = RingBuf { len: 0, buf: [0; 32] };

fn putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

fn puts(s: []const u8) {
    for b in s {
        putc(b);
    }
}

@allow(recursion; max_depth = 20)
fn put_dec(n: u64) {
    if n >= 10 {
        put_dec(n / 10);
    }
    putc(DIGITS[(n % 10) as usize]);
}

fn ring_push(r: *RingBuf, c: u8) {
    r.buf[r.len] = c;
    r.len += 1;
}

fn classify(c: u8) -> Tag {
    return match c {
        '0'..='9' => Tag::Digit,
        'a'..='z' => Tag::Lower,
        _ => Tag::Other,
    };
}

fn tag_char(t: Tag) -> u8 {
    return match t {
        Tag::Digit => 'D',
        Tag::Lower => 'L',
        Tag::Other => 'O',
    };
}

fn bucket(v: u64) -> u64 {
    return match v {
        0 => 0,
        1..=5 => 1,
        100..=500 => {
            let bonus: u64 = 42;
            bonus
        }
        _ => 99,
    };
}

@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain", options(noreturn));
}

fn kmain() -> ! {
    // 1. Static mut + pointer driver + auto-deref + sub-slicing
    let r: *RingBuf = &mut RING;
    ring_push(r, 'o');
    ring_push(r, 'k');
    ring_push(r, ':');
    let msg: []const u8 = RING.buf[0..RING.len];
    puts(msg);

    // 2. Pointer deref + ptr <-> usize round-trip
    let p_seed: *u64 = &mut SEED;
    let addr: usize = p_seed as usize;
    let p_back: *u64 = addr as *u64;
    *p_back += 5;
    put_dec(SEED);
    putc(' ');

    // 3. Exhaustive match (enum + ranges + large range)
    putc(tag_char(classify('7')));
    putc(tag_char(classify('m')));
    putc(tag_char(classify('!')));
    putc(' ');
    put_dec(bucket(250));
    putc(' ');

    // 4. Named inline asm: out(reg) CSR read, in(reg)+in(imm)+lateout(reg), inout(reg)+clobber("memory")
    let mut hart: u64 = 99;
    asm("csrr {h}, mhartid", h = out(reg) hart);
    let mut sum: u64 = 0;
    asm("addi {dst}, {src}, {k}", dst = lateout(reg) sum, src = in(reg) SEED, k = in(imm) 7);
    asm("addi {x}, {x}, {k}", x = inout(reg) sum, k = in(imm) 3, clobber("memory"));
    put_dec(hart);
    putc('/');
    put_dec(sum);
    putc('\n');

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

    let built = build_file(&src_path, &opts).expect("core_primitives build failed");
    let res = qemu::run_captured(&opts.board, &built.elf_path, Duration::from_secs(10))
        .expect("qemu run failed");
    assert_eq!(res.exit_code, 0, "stderr={}", res.stderr);
    assert_eq!(res.stdout, "ok:15 DLO 42 0/25\n");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_cortex_m4_statics_ptrs_and_match_build() {
    let dir = temp_build_dir("cm4_primitives");
    let src_path = dir.join("cm4_prim.mantle");
    fs::write(
        &src_path,
        r#"
enum State: u8 { Idle, Active }

static mut STATE: State = State::Idle;
static mut BUF: [u8; 16] = [0; 16];

@entry
fn _start() -> ! {
    let p: *State = &mut STATE;
    let addr: usize = p as usize;
    let p2: *State = addr as *State;
    *p2 = State::Active;
    let s: []u8 = BUF[0..4];
    s[0] = match STATE {
        State::Idle => 0,
        State::Active => 1,
    };
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();

    let opts = CompileOptions {
        board: BoardProfile::arm_cortex_m4(),
        opt: OptLevel::Oz,
        build_dir: dir.join("build"),
        ..CompileOptions::default()
    };

    let built = build_file(&src_path, &opts).expect("cm4 primitives build failed");
    assert!(built.audit.text_bytes > 0);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_overflow_trap_wrapping_and_saturating_in_qemu() {
    let dir = temp_build_dir("checked_math");
    let src_path = dir.join("checked_math.mantle");
    fs::write(
        &src_path,
        r#"
mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

mmio Power @ 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

static mut VAL_U8: u8 = 255;

@irq_safe
fn putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

@irq_safe
fn puts(s: []const u8) {
    for b in s {
        putc(b);
    }
}

@irq
fn trap_handler() {
    let mut cause: u64 = 0;
    asm("csrr {c}, mcause", c = out(reg) cause);
    if cause == 2 {
        puts("trap=ok\n");
    } else {
        puts("trap=bad\n");
    }
    Power.finisher = 0x5555;
    loop {
        asm("wfi");
    }
}

@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain", options(noreturn));
}

fn kmain() -> ! {
    // 1. Wrapping arithmetic (+%, -%, *%, +%=, -%=, *%=)
    let mut w: u8 = 255;
    w +%= 2; // 1
    w -%= 3; // 254
    w *%= 2; // 252
    let w2: u8 = (0 as u8) -% 1; // 255
    if w == 252 && w2 == 255 {
        puts("wrap=ok ");
    } else {
        puts("wrap=fail ");
    }

    // 2. Saturating arithmetic (+|, -|, *|, +|=, -|=, *|=)
    let mut su: u8 = 250;
    su +|= 20; // 255
    let su2: u8 = (3 as u8) -| 10; // 0
    let su3: u8 = (100 as u8) *| 5; // 255
    let mut si: i8 = -100;
    si -|= 50; // -128
    let si2: i8 = (-20 as i8) *| 10; // -128
    let si3: i8 = (20 as i8) *| 10; // 127
    if su == 255 && su2 == 0 && su3 == 255 && si == -128 && si2 == -128 && si3 == 127 {
        puts("sat=ok ");
    } else {
        puts("sat=fail ");
    }

    // 3. Install trap_handler in mtvec and trigger a checked u8 overflow (`255 + 1`)
    asm("la t0, trap_handler; csrw mtvec, t0", clobber("t0"));
    let boom: u8 = VAL_U8 + 1;
    // Should never reach here!
    putc(boom);
    Power.finisher = 0x3333;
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

    let built = build_file(&src_path, &opts).expect("checked_math build failed");
    let res = qemu::run_captured(&opts.board, &built.elf_path, Duration::from_secs(10))
        .expect("qemu run failed");
    assert_eq!(res.exit_code, 0, "stderr={}", res.stderr);
    assert_eq!(res.stdout, "wrap=ok sat=ok trap=ok\n");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_live_clint_timer_irq_atomics_and_critical_in_qemu() {
    let dir = temp_build_dir("irq_atomics_critical");
    let src_path = dir.join("irq_demo.mantle");
    fs::write(
        &src_path,
        r#"
mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

mmio Power @ 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

mmio Clint @ 0x0200_0000 {
    mtimecmp: rw u64 @ 0x4000,
    mtime:    ro u64 @ 0xBFF8,
}

struct Ring {
    len: usize,
    buf: [u8; 8],
}

static TICKS: AtomicU64 = 0;
static DONE: AtomicBool = false;
static FLAGS: AtomicU32 = 0;
static mut RING: Ring = Ring { len: 0, buf: [0; 8] };

fn putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

fn puts(s: []const u8) {
    for b in s {
        putc(b);
    }
}

@allow(recursion; max_depth = 20)
fn put_dec(n: u64) {
    if n >= 10 {
        put_dec(n / 10);
    }
    putc(('0' as u64 + (n % 10)) as u8);
}

@irq
fn timer_isr() {
    let prev: u64 = TICKS.add(1);
    let idx: usize = RING.len;
    if idx < 8 {
        RING.buf[idx] = ('a' as u64 + prev) as u8;
        RING.len = idx + 1;
    }
    if prev + 1 >= 3 {
        // Silence further timer IRQs and notify main loop
        Clint.mtimecmp = 0xFFFF_FFFF_FFFF_FFFF;
        DONE.store(true);
    } else {
        Clint.mtimecmp = Clint.mtime +% 2000;
    }
}

fn read_ring_len_early() -> usize {
    critical {
        if RING.len == 0 {
            return 0;
        }
        return RING.len;
    }
}

@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain", options(noreturn));
}

fn kmain() -> ! {
    // Wire timer_isr to mtvec, schedule first CLINT timer tick, enable MTIE (bit 7) + MIE (bit 3)
    asm("la t0, timer_isr; csrw mtvec, t0", clobber("t0"));
    Clint.mtimecmp = Clint.mtime +% 2000;
    asm("csrsi mie, 0; li t0, 0x80; csrs mie, t0; csrsi mstatus, 8", clobber("t0"));

    // Spin lock-free on AtomicBool until 3 hardware timer interrupts have fired!
    wait DONE.load();

    let count: u64 = TICKS.load();
    let rlen: usize = read_ring_len_early();

    // Verify mstatus.MIE is still enabled after early-return `critical { ... }`
    let mut mstatus_after: u64 = 0;
    asm("csrr {m}, mstatus", m = out(reg) mstatus_after);
    let mie_restored: u64 = ((mstatus_after & 8) != 0) as u64;

    // Copy RING bytes out inside `critical`
    let mut snap: [u8; 8] = [0; 8];
    critical {
        let mut i: usize = 0;
        while i < rlen {
            snap[i] = RING.buf[i];
            i += 1;
        }
    }

    // Exercise cas, swap, sub, or, and
    let cas_ok: u64 = TICKS.cas(3, 10) as u64;
    let old_swap: u64 = TICKS.swap(42);
    let _ = TICKS.sub(2);
    let _ = FLAGS.or(0x05);
    let _ = FLAGS.and(0x03);

    puts("irq=");
    put_dec(count);
    puts(" mie=");
    put_dec(mie_restored);
    puts(" ring=");
    puts(snap[0..rlen]);
    puts(" cas=");
    put_dec(cas_ok);
    puts(" old=");
    put_dec(old_swap);
    puts(" cur=");
    put_dec(TICKS.load());
    puts(" fl=");
    put_dec(FLAGS.load() as u64);
    putc('\n');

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

    let built = build_file(&src_path, &opts).expect("irq_atomics_critical build failed");
    let res = qemu::run_captured(&opts.board, &built.elf_path, Duration::from_secs(10))
        .expect("qemu run failed");
    assert_eq!(res.exit_code, 0, "stderr={}", res.stderr);
    assert_eq!(
        res.stdout,
        "irq=3 mie=1 ring=abc cas=1 old=10 cur=40 fl=1\n"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_cortex_m4_atomics_and_critical_build() {
    let dir = temp_build_dir("cm4_atomics_critical");
    let src_path = dir.join("cm4_sync.mantle");
    fs::write(
        &src_path,
        r#"
static TICKS: AtomicU32 = 0;
static READY: AtomicBool = false;
static mut LOG: u32 = 0;

@irq
fn isr_a() {
    let _ = TICKS.add(1);
    critical { LOG +%= 1; }
    READY.store(true);
}

@irq
fn isr_b() {
    critical { LOG +%= 2; }
}

@entry
fn _start() -> ! {
    wait READY.load();
    let _ = TICKS.cas(1, 2);
    let mut snap: u32 = 0;
    critical { snap = LOG; }
    let _ = snap;
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();

    let opts = CompileOptions {
        board: BoardProfile::arm_cortex_m4(),
        opt: OptLevel::Oz,
        build_dir: dir.join("build"),
        ..CompileOptions::default()
    };

    let built = build_file(&src_path, &opts).expect("cm4 atomics/critical build failed");
    assert!(built.audit.text_bytes > 0);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_parameterized_mmio_and_plic_register_arrays_in_qemu() {
    let dir = temp_build_dir("param_mmio_arrays");
    let src_path = dir.join("param_mmio.mantle");
    fs::write(
        &src_path,
        r#"
mmio Uart {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

mmio Power @ 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

mmio Plic @ 0x0C00_0000 {
    priority: rw [u32; 1024] @ 0x0000,
    enable:   rw [u32; 32]   @ 0x2000,
}

const Uart0: Uart = Uart @ 0x1000_0000;
static mut BAD_IDX: usize = 1024;
static mut DYN_UART_ADDR: usize = 0x1000_0000;

@irq_safe
fn putc(u: Uart, c: u8) {
    wait u.lsr.tx_empty;
    u.thr = c;
}

@irq_safe
fn puts(u: Uart, s: []const u8) {
    for b in s {
        putc(u, b);
    }
}

@allow(recursion; max_depth = 20)
fn put_dec(u: Uart, n: u64) {
    if n >= 10 {
        put_dec(u, n / 10);
    }
    putc(u, ('0' as u64 + (n % 10)) as u8);
}

@irq
fn trap_handler() {
    let mut cause: u64 = 0;
    asm("csrr {c}, mcause", c = out(reg) cause);
    if cause == 2 {
        puts(Uart0, "oob=trapped\n");
    } else {
        puts(Uart0, "oob=wrong\n");
    }
    Power.finisher = 0x5555;
    loop {
        asm("wfi");
    }
}

@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain", options(noreturn));
}

fn kmain() -> ! {
    // 1. Reusable driver via compile-time const handle
    puts(Uart0, "uart=ok ");

    // 2. Reusable driver via runtime-discovered handle (`Uart @ dyn_addr`)
    let dyn_u: Uart = Uart @ DYN_UART_ADDR;
    puts(dyn_u, "dyn=ok ");

    // 3. Real QEMU virt PLIC register array write & dynamic indexed read
    let idx: usize = 10;
    Plic.priority[idx] = 5;
    let read_back: u32 = Plic.priority[idx];
    puts(Uart0, "plic=");
    put_dec(Uart0, read_back as u64);
    putc(Uart0, '/');
    put_dec(Uart0, Plic.priority.len as u64);
    putc(Uart0, ' ');

    // 4. Prove dynamic out-of-bounds MMIO array index traps via `@llvm.trap()`
    asm("la t0, trap_handler; csrw mtvec, t0", clobber("t0"));
    Plic.priority[BAD_IDX] = 1;

    // Should never reach here!
    Power.finisher = 0x3333;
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

    let built = build_file(&src_path, &opts).expect("param_mmio build failed");
    let res = qemu::run_captured(&opts.board, &built.elf_path, Duration::from_secs(10))
        .expect("qemu run failed");
    assert_eq!(res.exit_code, 0, "stderr={}", res.stderr);
    assert_eq!(res.stdout, "uart=ok dyn=ok plic=5/1024 oob=trapped\n");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_preemptive_irq_stack_budget_and_priorities() {
    use mantle::stack_audit::StackUsage;

    let dir = temp_build_dir("preemptive_stack");

    // 1. Single-priority main + @irq preemption:
    //    `kmain` uses ~512 B, `timer_isr` uses ~512 B.
    //    Each individually fits in 768 B, but preemptively they need > 1024 B!
    let src1 = dir.join("single_prio.mantle");
    fs::write(
        &src1,
        r#"
mmio Dev @ 0x1000_0000 {
    out: wo u8 @ 0x00,
}

@irq
fn timer_isr() {
    let mut isr_buf: [u8; 512] = [1; 512];
    Dev.out = isr_buf[0];
}

@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain", options(noreturn));
}

fn kmain() -> ! {
    let mut main_buf: [u8; 512] = [2; 512];
    Dev.out = main_buf[0];
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();

    // Budget 768 B MUST FAIL with preemptive breakdown!
    let mut tight_board = BoardProfile::riscv64_qemu_virt();
    tight_board.stack_size = 768;
    let tight_opts = CompileOptions {
        board: tight_board,
        opt: OptLevel::O0,
        build_dir: dir.join("build_tight"),
        ..CompileOptions::default()
    };
    let err = build_file(&src1, &tight_opts)
        .expect_err("expected preemptive main + @irq stack budget failure");
    assert!(
        err.contains("worst-case preemptive stack requires"),
        "unexpected error: {err}"
    );
    assert!(err.contains("main path"), "missing main path: {err}");
    assert!(
        err.contains("+ @irq [priority 0]"),
        "missing @irq layer: {err}"
    );

    // Budget 2048 B passes and reports main_bytes + 1 irq_layer
    let mut roomy_board = BoardProfile::riscv64_qemu_virt();
    roomy_board.stack_size = 2048;
    let roomy_opts = CompileOptions {
        board: roomy_board,
        opt: OptLevel::O0,
        build_dir: dir.join("build_roomy"),
        ..CompileOptions::default()
    };
    let ok1 = build_file(&src1, &roomy_opts).expect("expected roomy build to succeed");
    match ok1.audit.stack {
        StackUsage::Bounded {
            max_bytes,
            main_bytes,
            irq_layers,
            ..
        } => {
            assert!(main_bytes >= 512, "main_bytes={main_bytes}");
            assert_eq!(irq_layers.len(), 1);
            assert!(irq_layers[0].total_bytes >= 512);
            assert_eq!(max_bytes, main_bytes + irq_layers[0].total_bytes);
        }
        other => panic!("expected bounded stack usage, got {other:?}"),
    }

    // 2. Multi-priority nested ISRs:
    //    priority 1: hi_isr (~400 B)
    //    priority 2: lo_big (~400 B) and lo_small (~128 B) -> same priority takes max!
    //    main (~256 B)
    //    Total should be main + hi_isr + max(lo_big, lo_small) (~1056+ B), NOT + lo_small!
    let src2 = dir.join("multi_prio.mantle");
    fs::write(
        &src2,
        r#"
mmio Dev @ 0x1000_0000 { out: wo u8 @ 0x00 }

@irq(priority = 1)
fn hi_isr() {
    let mut b: [u8; 400] = [1; 400];
    Dev.out = b[0];
}

@irq(priority = 2)
fn lo_big() {
    let mut b: [u8; 400] = [2; 400];
    Dev.out = b[0];
}

@irq(priority = 2)
fn lo_small() {
    let mut b: [u8; 128] = [3; 128];
    Dev.out = b[0];
}

@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain", options(noreturn));
}

fn kmain() -> ! {
    let mut b: [u8; 256] = [4; 256];
    Dev.out = b[0];
    loop { asm("wfi"); }
}
"#,
    )
    .unwrap();

    let mut nested_tight = BoardProfile::riscv64_qemu_virt();
    nested_tight.stack_size = 900;
    let err2 = build_file(
        &src2,
        &CompileOptions {
            board: nested_tight,
            opt: OptLevel::O0,
            build_dir: dir.join("build_nested_tight"),
            ..CompileOptions::default()
        },
    )
    .expect_err("expected multi-priority nested stack budget failure");
    assert!(err2.contains("+ @irq [priority 1]"), "err2={err2}");
    assert!(err2.contains("+ @irq [priority 2]"), "err2={err2}");

    let mut nested_ok = BoardProfile::riscv64_qemu_virt();
    nested_ok.stack_size = 4096;
    let ok2 = build_file(
        &src2,
        &CompileOptions {
            board: nested_ok,
            opt: OptLevel::O0,
            build_dir: dir.join("build_nested_ok"),
            ..CompileOptions::default()
        },
    )
    .expect("expected nested_ok build to pass");
    match ok2.audit.stack {
        StackUsage::Bounded {
            max_bytes,
            main_bytes,
            irq_layers,
            ..
        } => {
            assert_eq!(irq_layers.len(), 2);
            assert_eq!(irq_layers[0].priority, 1);
            assert_eq!(irq_layers[1].priority, 2);
            // Priority 2 picked lo_big (not lo_small + lo_big)
            assert_eq!(irq_layers[1].chain[0].0, "lo_big");
            assert_eq!(
                max_bytes,
                main_bytes + irq_layers[0].total_bytes + irq_layers[1].total_bytes
            );
        }
        other => panic!("expected bounded, got {other:?}"),
    }

    // 3. ARM Cortex-M4 includes 36 B hardware exception frame per priority layer!
    let src3 = dir.join("cm4_hw_frame.mantle");
    fs::write(
        &src3,
        r#"
mmio Gpio @ 0x4002_0000 { odr: rw u32 @ 0x14 { led: bit 5 } }

@irq(priority = 1)
fn systick_isr() {
    Gpio.odr.led = true;
}

@entry
fn _start() -> ! {
    Gpio.odr.led = true;
    loop { asm("wfi"); }
}
"#,
    )
    .unwrap();
    let cm4_built = build_file(
        &src3,
        &CompileOptions {
            board: BoardProfile::arm_cortex_m4(),
            opt: OptLevel::Oz,
            build_dir: dir.join("build_cm4_hw"),
            ..CompileOptions::default()
        },
    )
    .expect("cm4 hw frame build failed");
    match cm4_built.audit.stack {
        StackUsage::Bounded { irq_layers, .. } => {
            assert_eq!(irq_layers.len(), 1);
            assert_eq!(irq_layers[0].hw_frame_bytes, 36);
            assert_eq!(irq_layers[0].total_bytes, irq_layers[0].call_bytes + 36);
        }
        other => panic!("expected bounded, got {other:?}"),
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_turnkey_auto_reset_non_naked_entry_in_qemu() {
    use mantle::qemu::run_captured;
    let dir = temp_build_dir("turnkey_rv_boot");
    let src = dir.join("boot.mantle");
    fs::write(
        &src,
        r#"
mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

mmio Power @ 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

static mut BSS_ARR: [u64; 8] = [0; 8];
static mut DATA_MAGIC: u32 = 0xCAFE_BABE;

fn putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

fn puts(s: []const u8) {
    for b in s {
        putc(b);
    }
}

fn check_state() -> bool {
    let mut sum: u64 = 0;
    let mut i: usize = 0;
    while i < 8 {
        sum += BSS_ARR[i];
        i += 1;
    }
    return sum == 0 && DATA_MAGIC == 0xCAFE_BABE;
}

// No @naked _start assembly! Mantle emits __mantle_reset to init SP, zero .bss, and jump to kmain.
@entry
fn kmain() -> ! {
    if check_state() {
        DATA_MAGIC = 42;
        BSS_ARR[3] = 99;
        if DATA_MAGIC == 42 && BSS_ARR[3] == 99 {
            puts("AUTO_RESET_OK\n");
        }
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
    let built = build_file(&src, &opts).expect("turnkey riscv build failed");
    assert_eq!(built.entry_addr, 0x8000_0000);
    let res =
        run_captured(&opts.board, &built.elf_path, Duration::from_secs(5)).expect("qemu failed");
    assert_eq!(res.exit_code, 0);
    assert_eq!(res.stdout, "AUTO_RESET_OK\n");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_cortex_m4_vector_table_bin_and_aarch64_turnkey_boot() {
    use mantle::objfmt::OutputFormat;
    use mantle::stack_audit::StackUsage;
    use std::collections::HashMap;

    fn read_elf32_symtab(elf: &[u8]) -> HashMap<String, u32> {
        let u16le = |off: usize| u16::from_le_bytes([elf[off], elf[off + 1]]);
        let u32le =
            |off: usize| u32::from_le_bytes([elf[off], elf[off + 1], elf[off + 2], elf[off + 3]]);
        let e_shoff = u32le(32) as usize;
        let e_shentsize = u16le(46) as usize;
        let e_shnum = u16le(48) as usize;
        let mut syms = HashMap::new();
        for i in 0..e_shnum {
            let sh = e_shoff + i * e_shentsize;
            if u32le(sh + 4) == 2 {
                // SHT_SYMTAB
                let sh_off = u32le(sh + 16) as usize;
                let sh_size = u32le(sh + 20) as usize;
                let strtab_idx = u32le(sh + 24) as usize;
                let entsize = u32le(sh + 36) as usize;
                let str_sh = e_shoff + strtab_idx * e_shentsize;
                let str_off = u32le(str_sh + 16) as usize;
                let str_size = u32le(str_sh + 20) as usize;
                let strtab = &elf[str_off..str_off + str_size];
                for s in 0..(sh_size / entsize) {
                    let e = sh_off + s * entsize;
                    let name_off = u32le(e) as usize;
                    let val = u32le(e + 4);
                    if name_off > 0 && name_off < strtab.len() {
                        let end = strtab[name_off..]
                            .iter()
                            .position(|&b| b == 0)
                            .map(|p| name_off + p)
                            .unwrap_or(strtab.len());
                        if let Ok(name) = std::str::from_utf8(&strtab[name_off..end]) {
                            syms.insert(name.to_owned(), val);
                        }
                    }
                }
            }
        }
        syms
    }

    let dir = temp_build_dir("cm4_vectors_and_aa64");

    // 1. Cortex-M4 (arm-cortex-m4-qemu, Flash @ 0x0000_0000, RAM @ 0x2000_0000)
    let cm4_src = dir.join("cm4_vec.mantle");
    fs::write(
        &cm4_src,
        r#"
mmio Uart @ 0x4000_4000 {
    data: rw u32 @ 0x00,
    state: ro u32 @ 0x04 { tx_full: bit 0 },
}

static TICKS: AtomicU32 = 0;
static mut INIT_DATA: u32 = 0x1234_5678;
static mut BSS_BUF: [u32; 4] = [0; 4];

@irq(vector = "systick", priority = 1)
fn my_systick() {
    let _ = TICKS.add(1);
}

@irq(vector = "irq0", priority = 2)
fn my_uart_rx() {
    let _ = Uart.data;
}

@irq(vector = 18, priority = 2)
fn my_timer() {
    Uart.data = 0x41;
}

@entry
fn kmain() -> ! {
    BSS_BUF[0] = INIT_DATA;
    wait TICKS.load() > 0;
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();

    let cm4_opts = CompileOptions {
        board: BoardProfile::arm_cortex_m4_qemu(),
        opt: OptLevel::Oz,
        format: OutputFormat::Bin,
        build_dir: dir.join("build_cm4"),
        ..CompileOptions::default()
    };
    let cm4 = build_file(&cm4_src, &cm4_opts).expect("arm-cortex-m4-qemu build failed");
    let elf_bytes = fs::read(&cm4.elf_path).unwrap();
    let bin_bytes = fs::read(&cm4.artifact_path).unwrap();
    let syms = read_elf32_symtab(&elf_bytes);

    let stack_top = *syms.get("__stack_top").expect("missing __stack_top");
    let reset_addr = *syms.get("__mantle_reset").expect("missing __mantle_reset");
    let default_irq = *syms
        .get("__mantle_default_irq")
        .expect("missing __mantle_default_irq");
    let systick_addr = *syms.get("my_systick").expect("missing my_systick");
    let uart_rx_addr = *syms.get("my_uart_rx").expect("missing my_uart_rx");
    let timer_addr = *syms.get("my_timer").expect("missing my_timer");

    // 19 vector entries = 76 bytes at offset 0 of the flat Flash image
    assert!(bin_bytes.len() >= 19 * 4);
    let vec_word = |slot: usize| -> u32 {
        let off = slot * 4;
        u32::from_le_bytes([
            bin_bytes[off],
            bin_bytes[off + 1],
            bin_bytes[off + 2],
            bin_bytes[off + 3],
        ])
    };

    assert_eq!(vec_word(0), stack_top);
    assert!(
        (0x2000_0000..0x2040_0000).contains(&stack_top) && stack_top.is_multiple_of(16),
        "unexpected __stack_top: 0x{stack_top:08x}"
    );
    assert_eq!(vec_word(1), reset_addr | 1);
    assert_eq!(cm4.entry_addr as u32, reset_addr | 1);
    for slot in 2..=14 {
        assert_eq!(
            vec_word(slot),
            default_irq | 1,
            "slot {slot} should point to __mantle_default_irq"
        );
    }
    assert_eq!(vec_word(15), systick_addr | 1);
    assert_eq!(vec_word(16), uart_rx_addr | 1);
    assert_eq!(vec_word(17), default_irq | 1);
    assert_eq!(vec_word(18), timer_addr | 1);

    // Preemptive stack audit must include priority 1 (systick) + priority 2 (max(uart_rx, timer)) with 36 B HW frames
    match cm4.audit.stack {
        StackUsage::Bounded { irq_layers, .. } => {
            assert_eq!(irq_layers.len(), 2);
            assert_eq!(irq_layers[0].priority, 1);
            assert_eq!(irq_layers[0].hw_frame_bytes, 36);
            assert_eq!(irq_layers[1].priority, 2);
            assert_eq!(irq_layers[1].hw_frame_bytes, 36);
        }
        other => panic!("expected bounded stack usage, got {other:?}"),
    }

    // 2. AArch64 turnkey non-naked @entry build
    let aa64_src = dir.join("aa64_boot.mantle");
    fs::write(
        &aa64_src,
        r#"
mmio Pl011 @ 0x0900_0000 {
    dr: wo u32 @ 0x00,
    fr: ro u32 @ 0x18 { txff: bit 5 },
}

static mut BSS_SLOT: u64 = 0;
static mut DATA_SLOT: u64 = 0xDEAD_BEEF;

@entry
fn kmain() -> ! {
    BSS_SLOT = DATA_SLOT;
    wait !Pl011.fr.txff;
    Pl011.dr = 0x41;
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();

    let aa64_opts = CompileOptions {
        board: BoardProfile::aarch64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("build_aa64"),
        ..CompileOptions::default()
    };
    let aa64 = build_file(&aa64_src, &aa64_opts).expect("aarch64 turnkey build failed");
    assert_eq!(aa64.entry_addr, 0x4000_0000);
    assert!(aa64.audit.text_bytes > 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_mantle_test_dwarf_debug_and_size_report() {
    use mantle::driver::test_file;
    use mantle::stack_audit::format_size_report;

    let dir = temp_build_dir("test_dwarf_size");

    // 1. Live `mantle test` in QEMU: verifies passing tests, failing assert_eq with file:line,
    //    hardware trap recovery (overflow), AND continuation to subsequent tests in ONE boot!
    let test_src = dir.join("unit.mantle");
    fs::write(
        &test_src,
        r#"
static mut COUNTER: u32 = 10;

fn double(x: u32) -> u32 {
    return x * 2;
}

@test
fn test_passes_math() {
    assert(double(21) == 42);
    assert_eq(COUNTER, 10);
    COUNTER += 5;
    assert_eq(COUNTER, 15);
}

@test
fn test_fails_assert_eq() {
    assert_eq(double(3), 99);
}

@test
fn test_catches_overflow_trap() {
    let mut a: u8 = 250;
    let b: u8 = 20;
    let _ = a + b;
}

@test
fn test_runs_after_failures() {
    assert_eq(100 - 58, 42);
}

// Normal firmware @entry coexists with @test in the same file
@entry
fn kmain() -> ! {
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();

    let report = test_file(
        &test_src,
        &CompileOptions {
            board: BoardProfile::riscv64_qemu_virt(),
            opt: OptLevel::O2,
            build_dir: dir.join("build_test"),
            ..CompileOptions::default()
        },
    )
    .expect("mantle test execution failed");

    assert_eq!(report.cases.len(), 4, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.passed, 2, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 2, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.cases[0].name, "test_passes_math");
    assert!(report.cases[0].passed);
    assert_eq!(report.cases[1].name, "test_fails_assert_eq");
    assert!(!report.cases[1].passed);
    assert!(
        report.cases[1]
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("unit.mantle:18"),
        "expected unit.mantle:18 in {:?}",
        report.cases[1].detail
    );
    assert_eq!(report.cases[2].name, "test_catches_overflow_trap");
    assert!(!report.cases[2].passed);
    assert!(
        report.cases[2]
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("hardware trap"),
        "expected hardware trap in {:?}",
        report.cases[2].detail
    );
    assert_eq!(report.cases[3].name, "test_runs_after_failures");
    assert!(report.cases[3].passed);

    // 2. DWARF debug info (`--debug`) emits real .debug_info and .debug_line sections in ELF
    let dbg_built = build_file(
        &test_src,
        &CompileOptions {
            board: BoardProfile::riscv64_qemu_virt(),
            opt: OptLevel::O0,
            debug_info: true,
            build_dir: dir.join("build_dbg"),
            ..CompileOptions::default()
        },
    )
    .expect("debug build failed");
    let elf_bytes = fs::read(&dbg_built.elf_path).unwrap();
    assert!(
        elf_bytes
            .windows(b".debug_info".len())
            .any(|w| w == b".debug_info"),
        "expected .debug_info section in ELF"
    );
    assert!(
        elf_bytes
            .windows(b".debug_line".len())
            .any(|w| w == b".debug_line"),
        "expected .debug_line section in ELF"
    );

    // 3. `mantle size` report contains Sections, Memory Regions (FLASH+RAM), and Stack Call-Graph Tree
    let cm4_opts = CompileOptions {
        board: BoardProfile::arm_cortex_m4(),
        opt: OptLevel::Oz,
        build_dir: dir.join("build_size_cm4"),
        ..CompileOptions::default()
    };
    let cm4_built = build_file(&test_src, &cm4_opts).expect("cm4 size build failed");
    let size_txt = format_size_report(&cm4_opts.board, &cm4_built.audit);
    assert!(size_txt.contains("Sections:"), "{size_txt}");
    assert!(size_txt.contains(".text"), "{size_txt}");
    assert!(size_txt.contains("FLASH (0x08000000):"), "{size_txt}");
    assert!(size_txt.contains("RAM   (0x20000000):"), "{size_txt}");
    assert!(
        size_txt.contains("Stack Call-Graph Tree (.stack_sizes):"),
        "{size_txt}"
    );
    assert!(size_txt.contains("kmain ("), "{size_txt}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_extern_linker_symbols_and_volatile_dma_in_qemu() {
    use mantle::driver::test_file;

    let dir = temp_build_dir("dma_linker_syms");
    let src = dir.join("dma.mantle");
    fs::write(
        &src,
        r#"
extern static __text_start: u8;
extern static __bss_start: u8;
extern static __bss_end: u8;
extern static __stack_bottom: u8;
extern static __stack_top: u8;

struct DmaDesc {
    addr: u64,
    len: u32,
    flags: u32,
}

static mut DMA_RING: [DmaDesc; 2] = [DmaDesc { addr: 0, len: 0, flags: 0 }; 2];
static mut DMA_BUF: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];

fn desc_done(d: *const volatile DmaDesc) -> bool {
    return d.flags == 0x8000_0001;
}

@test
fn test_linker_symbols_runtime_layout() {
    let text = &__text_start as usize;
    let bss_start = &__bss_start as usize;
    let bss_end = &__bss_end as usize;
    let sp_bot = &__stack_bottom as usize;
    let sp_top = &__stack_top as usize;

    assert_eq(text, 0x8000_0000);
    assert(bss_end >= bss_start);
    assert_eq(sp_top - sp_bot, 65536);
}

@test
fn test_volatile_dma_ring_and_slice() {
    let buf_addr: usize = &mut DMA_BUF[0] as usize;
    let ring: *volatile DmaDesc = &mut DMA_RING[0] as *volatile DmaDesc;

    ring[0].addr = buf_addr as u64;
    ring[0].len = 8;
    ring[0].flags = 0x8000_0001;

    wait ring[0].flags != 0;
    wait desc_done(&ring[0]);

    let rx: []volatile u8 = (buf_addr as *volatile u8)[0..8];
    rx[0] = 10;
    let mut sum: u32 = 0;
    for b in rx {
        sum += b as u32;
    }
    // 10 + 2 + 3 + 4 + 5 + 6 + 7 + 8 = 45
    assert_eq(sum, 45);
    assert_eq(ring[0].len, 8);
}
"#,
    )
    .unwrap();

    let report = test_file(
        &src,
        &CompileOptions {
            board: BoardProfile::riscv64_qemu_virt(),
            opt: OptLevel::O2,
            build_dir: dir.join("build"),
            ..CompileOptions::default()
        },
    )
    .expect("dma/linker symbol test failed");

    assert_eq!(report.passed, 2, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);

    // Also verify extern static __stack_top coexists cleanly with Cortex-M4 .vectors
    let cm4_src = dir.join("cm4_extern.mantle");
    fs::write(
        &cm4_src,
        r#"
extern static __stack_top: u8;
@entry
fn kmain() -> ! {
    let _ = &__stack_top as usize;
    loop { asm("wfi"); }
}
"#,
    )
    .unwrap();
    let cm4 = build_file(
        &cm4_src,
        &CompileOptions {
            board: BoardProfile::arm_cortex_m4(),
            opt: OptLevel::Oz,
            build_dir: dir.join("build_cm4"),
            ..CompileOptions::default()
        },
    )
    .expect("cm4 extern __stack_top build failed");
    assert!(cm4.audit.text_bytes > 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_reference_examples_build_test_and_boot() {
    use mantle::driver::test_file;
    use mantle::objfmt::OutputFormat;
    use mantle::qemu::run_captured;
    use mantle::stack_audit::StackUsage;
    use std::path::Path;

    let dir = temp_build_dir("ref_examples");

    // 1. examples/timer_scheduler.mantle: boots in QEMU + passes `mantle test`
    let sched_path = Path::new("examples/timer_scheduler.mantle");
    let sched_opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("sched"),
        ..CompileOptions::default()
    };
    let sched_built = build_file(sched_path, &sched_opts).expect("timer_scheduler build failed");
    let sched_run = run_captured(
        &sched_opts.board,
        &sched_built.elf_path,
        Duration::from_secs(5),
    )
    .expect("timer_scheduler qemu failed");
    assert_eq!(sched_run.exit_code, 0);
    assert!(
        sched_run.stdout.contains("mantle timer scheduler boot\n")
            && sched_run.stdout.contains("scheduler complete\n"),
        "unexpected stdout: {}",
        sched_run.stdout
    );
    let sched_test = test_file(sched_path, &sched_opts).expect("timer_scheduler test failed");
    assert_eq!(sched_test.passed, 1);
    assert_eq!(sched_test.failed, 0);

    // 2. examples/uart_shell.mantle: boots in QEMU + passes `mantle test`
    let shell_path = Path::new("examples/uart_shell.mantle");
    let shell_opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("shell"),
        ..CompileOptions::default()
    };
    let shell_built = build_file(shell_path, &shell_opts).expect("uart_shell build failed");
    let shell_run = run_captured(
        &shell_opts.board,
        &shell_built.elf_path,
        Duration::from_secs(5),
    )
    .expect("uart_shell qemu failed");
    assert_eq!(shell_run.exit_code, 0);
    assert!(
        shell_run
            .stdout
            .contains("commands: [h]elp [i]nfo [q]uit\n")
            && shell_run.stdout.contains("0x0000000080000000")
            && shell_run.stdout.contains("bye!\n"),
        "unexpected stdout: {}",
        shell_run.stdout
    );
    let shell_test = test_file(shell_path, &shell_opts).expect("uart_shell test failed");
    assert_eq!(shell_test.passed, 1);
    assert_eq!(shell_test.failed, 0);

    // 3. examples/cortex_m4_blinky.mantle: builds for arm-cortex-m4 (.hex) & arm-cortex-m4-qemu (.bin)
    let cm4_path = Path::new("examples/cortex_m4_blinky.mantle");
    let cm4_built = build_file(
        cm4_path,
        &CompileOptions {
            board: BoardProfile::arm_cortex_m4(),
            opt: OptLevel::Oz,
            format: OutputFormat::Hex,
            build_dir: dir.join("cm4_hex"),
            ..CompileOptions::default()
        },
    )
    .expect("cortex_m4_blinky hex build failed");
    match cm4_built.audit.stack {
        StackUsage::Bounded { irq_layers, .. } => {
            assert_eq!(irq_layers.len(), 2);
            assert_eq!(irq_layers[0].hw_frame_bytes, 36);
            assert_eq!(irq_layers[1].hw_frame_bytes, 36);
        }
        other => panic!("expected bounded cm4 stack, got {other:?}"),
    }
    let cm4_qemu_built = build_file(
        cm4_path,
        &CompileOptions {
            board: BoardProfile::arm_cortex_m4_qemu(),
            opt: OptLevel::Oz,
            format: OutputFormat::Bin,
            build_dir: dir.join("cm4_bin"),
            ..CompileOptions::default()
        },
    )
    .expect("cortex_m4_blinky qemu bin build failed");
    assert!(cm4_qemu_built.artifact_bytes >= 17 * 4);

    // 4. examples/aarch64_uart.mantle: builds cleanly at 0x4000_0000
    let aa64_built = build_file(
        Path::new("examples/aarch64_uart.mantle"),
        &CompileOptions {
            board: BoardProfile::aarch64_qemu_virt(),
            opt: OptLevel::O2,
            build_dir: dir.join("aa64"),
            ..CompileOptions::default()
        },
    )
    .expect("aarch64_uart build failed");
    assert_eq!(aa64_built.entry_addr, 0x4000_0000);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_tier1_bounds_shift_traps_ram_overflow_and_multiarch_test_link() {
    use mantle::ast::Ast;
    use mantle::codegen_llvm::emit_test_llvm_ir;
    use mantle::diag::{Diagnostics, FileMap};
    use mantle::driver::test_file;
    use mantle::intern::Interner;
    use mantle::lexer::lex_with_offset;
    use mantle::mir::lower;
    use mantle::parser::parse_into;
    use mantle::sema::check;
    use mantle::stack_audit::{audit_elf64, format_size_report};
    use std::process::Command;

    let dir = temp_build_dir("tier1_safety");

    // 1. Live QEMU test run verifying array/slice bounds traps, shift traps, signed const eval,
    //    and clean `mret` trap recovery across multiple consecutive trapping tests.
    let test_src_path = dir.join("tier1_tests.mantle");
    fs::write(
        &test_src_path,
        r#"
const NEG_DIV: i32 = -10 / 3;
const NEG_REM: i32 = -10 % 3;
const NEG_SHR: i32 = -8 >> 1;

static mut IDX_VAL: usize = 4;
static mut SHIFT_VAL: u32 = 32;
static mut BUF: [u8; 4] = [10, 20, 30, 40];

@test
fn test_signed_const_and_valid_ops() {
    assert_eq(NEG_DIV, -3);
    assert_eq(NEG_REM, -1);
    assert_eq(NEG_SHR, -4);
    let s: []u8 = BUF[0..4];
    assert_eq(s[3], 40);
    let x: u32 = 1;
    let sh: u32 = 5;
    assert_eq(x << sh, 32);
}

@test
fn test_array_oob_traps() {
    let i: usize = IDX_VAL;
    let _ = BUF[i];
}

@test
fn test_slice_oob_traps() {
    let s: []u8 = BUF[0..2];
    let i: usize = IDX_VAL;
    s[i] = 99;
}

@test
fn test_shift_oob_traps() {
    let sh: u32 = SHIFT_VAL;
    let x: u32 = 1;
    let _ = x << sh;
}

@test
fn test_after_multiple_traps_still_passes() {
    let mut local: [u8; 3] = [7, 8, 9];
    let i: usize = 2;
    assert_eq(local[i], 9);
}
"#,
    )
    .unwrap();

    let opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("build_tests"),
        ..CompileOptions::default()
    };
    let report = test_file(&test_src_path, &opts).expect("tier1 mantle test run failed");
    assert_eq!(report.cases.len(), 5, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.passed, 2, "cases: {:?}", report.cases);
    assert_eq!(report.failed, 3, "cases: {:?}", report.cases);
    assert!(report.cases[0].passed);
    assert!(!report.cases[1].passed);
    assert!(
        report.cases[1]
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("hardware trap")
    );
    assert!(!report.cases[2].passed);
    assert!(
        report.cases[2]
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("hardware trap")
    );
    assert!(!report.cases[3].passed);
    assert!(
        report.cases[3]
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("hardware trap")
    );
    assert!(
        report.cases[4].passed,
        "test after multiple mret traps should pass cleanly"
    );

    // 2. Linker enforces `.stack (NOLOAD) > RAM` overflow statically
    let small_ram_path = dir.join("ram_overflow.mantle");
    fs::write(
        &small_ram_path,
        r#"
@section(".dma")
static mut DMA_RING: [u8; 256] = [0; 256];

@entry
fn kmain() -> ! {
    DMA_RING[0] = 1;
    loop { asm("wfi"); }
}
"#,
    )
    .unwrap();

    let mut tiny_board = BoardProfile::arm_cortex_m4();
    tiny_board.ram_length = 4 * 1024; // 4 KiB RAM
    tiny_board.stack_size = 8 * 1024; // 8 KiB stack > 4 KiB RAM!
    let overflow_err = build_file(
        &small_ram_path,
        &CompileOptions {
            board: tiny_board,
            opt: OptLevel::Oz,
            build_dir: dir.join("build_overflow"),
            ..CompileOptions::default()
        },
    )
    .expect_err("expected ld.lld to reject .stack overflowing RAM");
    assert!(
        overflow_err.contains("ld.lld linking failed") || overflow_err.contains("RAM"),
        "unexpected overflow error: {overflow_err}"
    );

    // 3. `mantle size` accounts for custom `@section(".dma")` without double-counting `.stack`
    let ok_board = BoardProfile::riscv64_qemu_virt();
    let built_dma = build_file(
        &small_ram_path,
        &CompileOptions {
            board: ok_board.clone(),
            opt: OptLevel::O2,
            build_dir: dir.join("build_dma_size"),
            ..CompileOptions::default()
        },
    )
    .expect("dma size build failed");
    let size_txt = format_size_report(&ok_board, &built_dma.audit);
    assert!(
        size_txt.contains(".dma") && size_txt.contains("+ other 256 B"),
        "expected custom .dma section in size report:\n{size_txt}"
    );

    // 4. Cross-compile, link, and ELF-audit `@test` harness for AArch64 and ARM Cortex-M4
    let multi_test_src = r#"
@test
fn t_ok() {
    let a: u32 = 2;
    assert_eq(a + 3, 5);
}
"#;
    for board in [
        BoardProfile::aarch64_qemu_virt(),
        BoardProfile::arm_cortex_m4_qemu(),
    ] {
        let mut files = FileMap::new();
        let mut diags = Diagnostics::new();
        let mut interner = Interner::new();
        let mut ast = Ast::new();
        let base = files.add_file("multi.mantle", multi_test_src.to_owned());
        let toks = lex_with_offset(multi_test_src, base, &mut diags);
        parse_into(
            multi_test_src,
            base,
            mantle::ast::ModuleId(0),
            &toks,
            &mut interner,
            &mut ast,
            &mut diags,
        );
        let checked = check(&mut ast, &interner, board.ptr_bits, &mut diags);
        assert!(!diags.has_errors());
        let mir = lower(&ast, &checked, &interner);
        let ir = emit_test_llvm_ir(
            &mir,
            &board.target_triple,
            board.ptr_bits,
            board.flash_origin.is_some(),
            None,
            &files,
        );
        let sub = dir.join(format!("test_link_{}", board.name));
        fs::create_dir_all(&sub).unwrap();
        let ll = sub.join("t.ll");
        let obj = sub.join("t.o");
        let ld = sub.join("t.ld");
        let elf = sub.join("t.elf");
        fs::write(&ll, &ir).unwrap();
        fs::write(&ld, board.generate_linker_script("__mantle_reset")).unwrap();

        let mut clang = Command::new("clang");
        clang.arg(format!("--target={}", board.target_triple));
        if let Some(ref mcpu) = board.mcpu {
            clang.arg(format!("-mcpu={mcpu}"));
        }
        let c_out = clang
            .args([
                "-O2",
                "-ffreestanding",
                "-fno-builtin",
                "-nostdlib",
                "-ffunction-sections",
                "-fdata-sections",
                "-fstack-size-section",
                "-Wno-override-module",
                "-c",
            ])
            .arg(&ll)
            .arg("-o")
            .arg(&obj)
            .output()
            .expect("clang failed to launch");
        assert!(
            c_out.status.success(),
            "clang failed for {}:\n{}",
            board.name,
            String::from_utf8_lossy(&c_out.stderr)
        );
        let l_out = Command::new("ld.lld")
            .arg("-T")
            .arg(&ld)
            .arg("--gc-sections")
            .arg("-o")
            .arg(&elf)
            .arg(&obj)
            .output()
            .expect("ld.lld failed to launch");
        assert!(
            l_out.status.success(),
            "ld.lld failed for {}:\n{}",
            board.name,
            String::from_utf8_lossy(&l_out.stderr)
        );
        let elf_bytes = fs::read(&elf).unwrap();
        let audit = audit_elf64(&elf_bytes, &mir, board.stack_size, board.irq_hw_frame_bytes)
            .unwrap_or_else(|e| panic!("audit failed for {}: {e}", board.name));
        assert!(audit.text_bytes > 0);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_tier2_language_features_in_qemu() {
    use mantle::driver::test_file_filtered;

    let dir = temp_build_dir("tier2_lang_features");
    let src_path = dir.join("tier2_suite.mantle");
    fs::write(
        &src_path,
        r#"
const RING_LEN: usize = 2 * 4;

type Byte = u8;

@align(64)
struct CacheLine {
    tag: u32,
    buf: [Byte; 12],
}

@align(64)
static mut ALIGNED_LINE: CacheLine = CacheLine { tag: 0xAA, buf: [0; 12] };

static_assert(size_of(CacheLine) == 64);
static_assert(align_of(CacheLine) == 64);
static_assert(offset_of(CacheLine, tag) == 0);
static_assert(offset_of(CacheLine, buf) == 4);

struct Point {
    x: u16,
    y: u16,
}

enum Msg {
    None,
    Byte(u8),
    Pt(Point),
}

struct Acc {
    total: u32,
}

impl Acc {
    fn new(init: u32) -> Self {
        return Acc { total: init };
    }

    fn add(&mut self, v: u32) {
        self.total +%= v;
    }

    fn value(&self) -> u32 {
        return self.total;
    }

    fn finish(self) -> u32 {
        return self.total;
    }
}

@bitfield(u32)
struct DmaFlags {
    valid: bit 0,
    irq: bit 1,
    prio: bits 4..=7,
    len: bits 16..=31,
}

static mut DMA_SLOT: DmaFlags = DmaFlags { valid: true, prio: 3, len: 64 };
static mut DEFER_TRACE: u32 = 0;

fn run_defer_early(early: bool) -> u32 {
    DEFER_TRACE = 0;
    defer {
        DEFER_TRACE = DEFER_TRACE * 10 + 1;
    }
    defer {
        DEFER_TRACE = DEFER_TRACE * 10 + 2;
    }
    if early {
        defer DEFER_TRACE = DEFER_TRACE * 10 + 3;
        return 77;
    }
    return 88;
}

@test
fn test_layout_align_and_const_arrays() {
    let addr: usize = (&ALIGNED_LINE as *const CacheLine) as usize;
    assert_eq(addr % 64, 0);
    let arr: [u32; RING_LEN] = [5; RING_LEN];
    assert_eq(arr.len, 8);
    assert_eq(arr[7], 5);
}

@test
fn test_range_for_if_expr_and_defer() {
    let mut sum: u32 = 0;
    for i in 0..5 {
        sum +%= i as u32;
    }
    assert_eq(sum, 10);

    // Inclusive u8 full-range loop (0..=255) must not wrap/infinite-loop!
    let mut count: u32 = 0;
    let lo: u8 = 0;
    let hi: u8 = 255;
    for _b in lo..=hi {
        count +%= 1;
    }
    assert_eq(count, 256);

    let pick: u32 = if count == 256 { 42 } else { 0 };
    assert_eq(pick, 42);

    assert_eq(run_defer_early(true), 77);
    assert_eq(DEFER_TRACE, 321);
    assert_eq(run_defer_early(false), 88);
    assert_eq(DEFER_TRACE, 21);
}

@test
fn test_tagged_enum_and_impl_methods() {
    let mut acc = Acc::new(10);
    let m1 = Msg::None;
    let m2 = Msg::Byte(7);
    let m3 = Msg::Pt(Point { x: 20, y: 30 });

    let v1: u32 = match m1 {
        Msg::None => 1,
        Msg::Byte(b) => b as u32,
        Msg::Pt(p) => (p.x as u32) + (p.y as u32),
    };
    let v2: u32 = match m2 {
        Msg::None => 0,
        Msg::Byte(b) => b as u32,
        Msg::Pt(p) => (p.x as u32) + (p.y as u32),
    };
    let v3: u32 = match m3 {
        Msg::None => 0,
        Msg::Byte(b) => b as u32,
        Msg::Pt(p) => (p.x as u32) + (p.y as u32),
    };
    acc.add(v1 + v2 + v3);
    assert_eq(acc.value(), 68);
    assert_eq(acc.finish(), 68);
}

@test
fn test_bitfield_and_hw_intrinsics() {
    let p: *volatile DmaFlags = &mut DMA_SLOT as *volatile DmaFlags;
    assert(p.valid);
    assert_eq(p.prio, 3);
    assert_eq(p.len, 64);
    p.irq = true;
    p.prio = 11;
    p.len = 512;
    assert(p.irq);
    assert_eq(p.prio, 11);
    assert_eq(p.len, 512);

    let x: u32 = 0x1234_5678;
    assert_eq(bswap(x), 0x7856_3412);
    assert_eq(clz(0x0001_0000 as u32), 15);
    assert_eq(ctz(0x0001_0000 as u32), 16);
    assert_eq(popcnt(0xF0F0_0F0F as u32), 16);
    assert_eq(rotl(0x8000_0001 as u32, 1), 0x0000_0003);
    assert_eq(rotr(0x8000_0001 as u32, 1), 0xC000_0000);
    assert_eq(bitrev(0x8000_0000 as u32), 1);
    fence();
    dmb();
    dsb();
    isb();
}

@test(should_trap)
fn test_expected_overflow_trap() {
    let x: u8 = 250;
    let y: u8 = 10;
    let _z = x + y;
}

@test(should_trap)
fn test_unexpected_no_trap_fails() {
    let x: u32 = 1 + 1;
    assert_eq(x, 2);
}
"#,
    )
    .unwrap();

    let opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("build_all"),
        ..CompileOptions::default()
    };
    let report = test_file_filtered(&src_path, &opts, None).expect("tier2 test run failed");
    assert_eq!(report.cases.len(), 6, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.passed, 5, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 1, "stdout:\n{}", report.raw_stdout);
    assert!(report.cases[0].passed);
    assert!(report.cases[1].passed);
    assert!(report.cases[2].passed);
    assert!(report.cases[3].passed);
    assert!(report.cases[4].passed);
    assert!(!report.cases[5].passed);
    assert!(
        report.cases[5]
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("without trapping")
    );

    // Verify `--filter` runs only matching tests
    let filtered = test_file_filtered(
        &src_path,
        &CompileOptions {
            board: BoardProfile::riscv64_qemu_virt(),
            opt: OptLevel::O2,
            build_dir: dir.join("build_filtered"),
            ..CompileOptions::default()
        },
        Some("bitfield"),
    )
    .expect("filtered test run failed");
    assert_eq!(filtered.cases.len(), 1);
    assert_eq!(filtered.cases[0].name, "test_bitfield_and_hw_intrinsics");
    assert_eq!(filtered.passed, 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_tier2_extern_c_ffi_and_extra_objects_in_qemu() {
    use mantle::driver::test_file;
    use std::process::Command;

    let dir = temp_build_dir("tier2_ffi_extra_obj");
    let c_path = dir.join("helper.c");
    let obj_path = dir.join("helper.o");
    fs::write(
        &c_path,
        r#"
#include <stdint.h>
uint32_t c_mix_words(uint32_t a, uint32_t b) {
    return (a * 3u) ^ (b + 7u);
}
"#,
    )
    .unwrap();

    let c_out = Command::new("clang")
        .args([
            "--target=riscv64-unknown-none-elf",
            "-march=rv64imac",
            "-mabi=lp64",
            "-mcmodel=medany",
            "-O2",
            "-ffreestanding",
            "-fno-builtin",
            "-nostdlib",
            "-fstack-size-section",
            "-c",
        ])
        .arg(&c_path)
        .arg("-o")
        .arg(&obj_path)
        .output()
        .expect("clang failed for helper.c");
    assert!(
        c_out.status.success(),
        "clang C compile failed:\n{}",
        String::from_utf8_lossy(&c_out.stderr)
    );

    let src_path = dir.join("ffi_test.mantle");
    fs::write(
        &src_path,
        r#"
extern "C" fn c_mix_words(a: u32, b: u32) -> u32;

@test
fn test_c_ffi_call() {
    // (10 * 3) ^ (5 + 7) = 30 ^ 12 = 18
    assert_eq(c_mix_words(10, 5), 18);
}
"#,
    )
    .unwrap();

    let opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("build"),
        extra_objects: vec![obj_path],
        ..CompileOptions::default()
    };
    let report = test_file(&src_path, &opts).expect("FFI test run failed");
    assert_eq!(report.passed, 1, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_tier2_hardware_fp_riscv64_qemu_and_cortex_m4f_cross_build() {
    let dir = temp_build_dir("tier2_hw_fp");

    // 1. Live QEMU execution on riscv64-qemu-virt-fp (enables mstatus.FS in __mantle_reset)
    let rv_src = dir.join("fp_rv.mantle");
    fs::write(
        &rv_src,
        r#"
mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

mmio Power @ 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

static SCALE: f32 = 2.5;
static BIAS: f64 = -0.5;

fn putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

@entry
fn main() -> ! {
    let a: f32 = 4.0;
    let b: f32 = a * SCALE + 1.5; // 11.5
    let c: f64 = (b as f64) + BIAS; // 11.0
    let d: f64 = (-c) / -2.0; // 5.5
    let mut ok: bool = true;
    if d < 5.4 || d > 5.6 {
        ok = false;
    }
    let scaled: u32 = (d * 10.0) as u32; // 55
    if ok && scaled == 55 {
        putc('F');
        putc('P');
        putc('=');
        putc('5');
        putc('5');
        putc('\n');
    } else {
        putc('E');
        putc('R');
        putc('R');
        putc('\n');
    }
    Power.finisher = 0x5555;
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();

    let rv_opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt_fp(),
        opt: OptLevel::O2,
        build_dir: dir.join("build_rv_fp"),
        ..CompileOptions::default()
    };
    let built_rv = build_file(&rv_src, &rv_opts).expect("riscv64-qemu-virt-fp build failed");
    let res = qemu::run_captured(&rv_opts.board, &built_rv.elf_path, Duration::from_secs(10))
        .expect("qemu fp run failed");
    assert_eq!(res.exit_code, 0, "stderr={}", res.stderr);
    assert_eq!(res.stdout, "FP=55\n");

    // 2. Cross-compile, link, and zero-softfloat-libcall ELF-audit on arm-cortex-m4f
    let cm4f_src = dir.join("fp_cm4f.mantle");
    fs::write(
        &cm4f_src,
        r#"
static mut OUT: f32 = 0.0;

fn pid_step(err: f32, kp: f32) -> f32 {
    let mut y: f32 = err * kp;
    y += 0.25;
    return -y;
}

@entry
fn main() -> ! {
    OUT = pid_step(3.5, 2.0);
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();

    let cm4f_opts = CompileOptions {
        board: BoardProfile::arm_cortex_m4f(),
        opt: OptLevel::O2,
        build_dir: dir.join("build_cm4f"),
        ..CompileOptions::default()
    };
    let built_cm4f = build_file(&cm4f_src, &cm4f_opts).expect("arm-cortex-m4f build failed");
    assert!(built_cm4f.audit.text_bytes > 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_extern_symbol_linker_addrs_in_qemu_and_cortex_m4() {
    use mantle::driver::test_file;

    let dir = temp_build_dir("extern_symbol_e2e");

    // 1. Live QEMU riscv64-qemu-virt test verifying exact link-time section addresses
    let rv_src = dir.join("sym_rv.mantle");
    fs::write(
        &rv_src,
        r#"
extern symbol __text_start;
extern symbol __text_end;
extern symbol __bss_start;
extern symbol __bss_end;
extern symbol __stack_bottom;
extern symbol __stack_top;

static mut SCRATCH: [u64; 8] = [0; 8];

@test
fn test_extern_symbol_addresses() {
    assert_eq(__text_start, 0x8000_0000);
    assert(__text_end > __text_start);
    assert(__bss_end >= __bss_start + 64);
    assert_eq(__stack_top - __stack_bottom, 64 * 1024);
    let bss_addr: usize = (&SCRATCH[0] as *const u64) as usize;
    assert(bss_addr >= __bss_start && bss_addr < __bss_end);
}
"#,
    )
    .unwrap();

    let rv_opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("build_rv"),
        ..CompileOptions::default()
    };
    let report = test_file(&rv_src, &rv_opts).expect("extern symbol QEMU test failed");
    assert_eq!(report.passed, 1, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0);

    // 2. Cross-compile, link, and audit on 32-bit Flash board arm-cortex-m4 using __data_load
    let cm4_src = dir.join("sym_cm4.mantle");
    fs::write(
        &cm4_src,
        r#"
extern symbol __data_load;
extern symbol __data_start;
extern symbol __data_end;
extern symbol __stack_top;

static mut SAVED: usize = 1;

@entry
fn main() -> ! {
    SAVED = __data_load + (__data_end - __data_start) + __stack_top;
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();

    let cm4_opts = CompileOptions {
        board: BoardProfile::arm_cortex_m4(),
        opt: OptLevel::O2,
        build_dir: dir.join("build_cm4"),
        ..CompileOptions::default()
    };
    let built = build_file(&cm4_src, &cm4_opts).expect("cm4 extern symbol build failed");
    assert!(built.audit.text_bytes > 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_tier3_new_targets_aarch64_irq_vectors_and_custom_target_build() {
    use mantle::stack_audit::StackUsage;

    let dir = temp_build_dir("tier3_targets");

    // 1. Cross-compile, link, and ELF-audit all 4 new board profiles:
    //    riscv32-esp32c3, arm-cortex-m0+, arm-cortex-m33, x86_64-freestanding
    let mcu_src = r#"
static mut ACC: u32 = 1;

fn mix(x: u32) -> u32 {
    return (x *% 3) ^ (x >> 1);
}

@entry
fn kmain() -> ! {
    critical {
        ACC = mix(ACC +% 5);
    }
    fence();
    loop {
        asm("nop");
    }
}
"#;
    let mcu_path = dir.join("mcu.mantle");
    fs::write(&mcu_path, mcu_src).unwrap();
    for bname in [
        "riscv32-esp32c3",
        "arm-cortex-m0+",
        "arm-cortex-m33",
        "x86_64-freestanding",
    ] {
        let board = BoardProfile::from_name(bname).unwrap();
        let opts = CompileOptions {
            board,
            opt: OptLevel::O2,
            build_dir: dir.join(format!("build_{bname}")),
            ..CompileOptions::default()
        };
        let built = build_file(&mcu_path, &opts)
            .unwrap_or_else(|e| panic!("build failed for board '{bname}':\n{e}"));
        assert!(built.audit.text_bytes > 0, "empty .text for {bname}");
    }

    // 2. Full AArch64 `@irq` VBAR_EL1 vector table + eret context-save cross-compile & preemptive stack audit
    let aa64_src = dir.join("aa64_vectors.mantle");
    fs::write(
        &aa64_src,
        r#"
static TICKS: AtomicU64 = 0;

@irq(vector = "irq")
fn timer_irq() {
    let _ = TICKS.add(1);
}

@irq(vector = "sync")
fn sync_fault() {
    let _ = TICKS.add(100);
}

@entry
fn kmain() -> ! {
    wait TICKS.load() > 0;
    loop {
        asm("wfi");
    }
}
"#,
    )
    .unwrap();
    let aa64_opts = CompileOptions {
        board: BoardProfile::aarch64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("build_aa64_irq"),
        ..CompileOptions::default()
    };
    let built_aa64 = build_file(&aa64_src, &aa64_opts).expect("aarch64 @irq vector build failed");
    assert!(built_aa64.audit.text_bytes > 0);
    if let StackUsage::Bounded { irq_layers, .. } = &built_aa64.audit.stack {
        assert!(!irq_layers.is_empty());
        assert_eq!(irq_layers[0].hw_frame_bytes, 208);
    } else {
        panic!("expected bounded stack on aarch64 irq");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_tier3_cli_scaffold_clean_disasm_size_json_and_lsp_stack_hints() {
    use mantle::driver::disasm_elf;
    use mantle::lsp::{JsonVal, LspServer, parse_json};
    use mantle::project::{clean_project, load_manifest, scaffold_project};
    use mantle::stack_audit::format_size_json;

    let dir = temp_build_dir("tier3_cli_ergonomics");
    let proj_dir = dir.join("hello_proj");

    // 1. `mantle new` / `scaffold_project`
    scaffold_project(&proj_dir, "hello_proj", &BoardProfile::riscv64_qemu_virt())
        .expect("scaffold failed");
    // Refuses to overwrite an existing mantle.toml
    assert!(scaffold_project(&proj_dir, "hello_proj", &BoardProfile::riscv64_qemu_virt()).is_err());

    // 2. Load manifest, build, and boot in QEMU!
    let manifest = load_manifest(&proj_dir.join("mantle.toml")).expect("load scaffold manifest");
    let opts = manifest.to_compile_options();
    let built = build_file(&manifest.entry, &opts).expect("build scaffolded project");
    let res = qemu::run_captured(&opts.board, &built.elf_path, Duration::from_secs(10))
        .expect("qemu run scaffolded project");
    assert_eq!(res.exit_code, 0);
    assert_eq!(res.stdout, "hello from mantle\n");

    // 3. `mantle size --json` emits valid JSON with board, ram, sections, frame_sizes, stack
    let json_str = format_size_json(&opts.board, &built.audit);
    let parsed = parse_json(&json_str).expect("size --json must be valid JSON");
    assert_eq!(
        parsed.get("board"),
        Some(&JsonVal::Str("riscv64-qemu-virt".into()))
    );
    assert!(
        parsed
            .get("text_bytes")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            > 0
    );
    assert_eq!(
        parsed.get("stack").and_then(|s| s.get("bounded")),
        Some(&JsonVal::Bool(true))
    );

    // 4. `mantle disasm` disassembles the linked ELF via llvm-objdump / objdump
    let asm_txt = disasm_elf(&built.elf_path, false).expect("disasm_elf failed");
    assert!(
        asm_txt.contains("kmain"),
        "missing kmain in disasm:\n{asm_txt}"
    );
    assert!(
        asm_txt.contains("auipc") && asm_txt.contains("wfi"),
        "missing RISC-V instructions in disasm:\n{asm_txt}"
    );

    // 5. LSP inlay hints pick up `.stack_sizes` from the built `.mantle/build/*.elf`!
    let mut server = LspServer::default();
    let main_uri = format!("file://{}", manifest.entry.display());
    let main_src = fs::read_to_string(&manifest.entry).unwrap();
    let open_msg = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("method".into(), JsonVal::Str("textDocument/didOpen".into())),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![
                    ("uri".into(), JsonVal::Str(main_uri.clone())),
                    ("languageId".into(), JsonVal::Str("mantle".into())),
                    ("version".into(), JsonVal::Num(1)),
                    ("text".into(), JsonVal::Str(main_src)),
                ]),
            )]),
        ),
    ]);
    let _ = server.handle_message(&open_msg);
    let hint_req = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("id".into(), JsonVal::Num(1)),
        (
            "method".into(),
            JsonVal::Str("textDocument/inlayHint".into()),
        ),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![("uri".into(), JsonVal::Str(main_uri))]),
            )]),
        ),
    ]);
    let (hres, _) = server.handle_message(&hint_req);
    let hints_json = hres[0].serialize();
    assert!(
        hints_json.contains("/* stack:"),
        "expected .stack_sizes inlay hints from built ELF:\n{hints_json}"
    );

    // 6. `mantle clean` removes `.mantle/` build cache
    assert!(proj_dir.join(".mantle").exists());
    clean_project(Some(&proj_dir)).expect("clean failed");
    assert!(!proj_dir.join(".mantle").exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_perf_optimizations_runtime_correctness_and_safety() {
    use mantle::driver::{check_file_frontend_only, test_file_filtered};

    let dir = temp_build_dir("perf_opts_e2e");

    // 1. Word-width `[val; N]`, aligned + unaligned array copies, bounded static ring + critical,
    //    unrolled `__mantle_reset` `.bss` zeroing, AND `--debug` + `!range` combined in QEMU!
    let src_path = dir.join("perf_runtime.mantle");
    fs::write(
        &src_path,
        r#"
mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}
mmio Power @ 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

static RING_HEAD: AtomicUsize = 0;
static mut CRIT_IDX: usize = 0;
static mut RING_BUF: [u8; 64] = [0; 64];
static mut BSS_LARGE: [u8; 4104] = [0; 4104]; // > 32 B and non-multiple of 32 B
static mut SRC_BYTES: [u8; 67] = [0x33; 67];

fn putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

fn puts(s: []const u8) {
    for b in s { putc(b); }
}

fn check_word_ops(dyn_u: u8, dyn_s: i8) -> bool {
    // Zero-init, non-zero const repeat, dynamic u8, dynamic negative i8, bool repeat
    let z: [u8; 512] = [0; 512];
    let p: [u8; 67] = [0x5A; 67];
    let du: [u8; 35] = [dyn_u; 35];
    let ds: [i8; 19] = [dyn_s; 19];
    let bf: [bool; 17] = [true; 17];
    let mut i: usize = 0;
    while i < 512 {
        if z[i] != 0 { return false; }
        i +%= 1;
    }
    i = 0;
    while i < 67 {
        if p[i] != 0x5A { return false; }
        i +%= 1;
    }
    i = 0;
    while i < 35 {
        if du[i] != dyn_u { return false; }
        i +%= 1;
    }
    i = 0;
    while i < 19 {
        if ds[i] != dyn_s { return false; }
        i +%= 1;
    }
    i = 0;
    while i < 17 {
        if !bf[i] { return false; }
        i +%= 1;
    }

    // Direct aligned static -> local copy (67 bytes = 8 words + 3-byte tail)
    SRC_BYTES[0] = 0x11;
    SRC_BYTES[66] = 0x99;
    let cp: [u8; 67] = SRC_BYTES;
    if cp[0] != 0x11 || cp[1] != 0x33 || cp[65] != 0x33 || cp[66] != 0x99 {
        return false;
    }

    // Deliberately unaligned pointer copy (offset +1 into buffer -> tests runtime alignment fallback!)
    let mut raw: [u8; 48] = [0; 48];
    i = 0;
    while i < 48 {
        raw[i] = (i +% 10) as u8;
        i +%= 1;
    }
    let unaligned_ptr: *const [u8; 40] = ((&raw[0] as usize) +% 1) as *const [u8; 40];
    let unaligned_cp: [u8; 40] = *unaligned_ptr;
    i = 0;
    while i < 40 {
        if unaligned_cp[i] != ((i +% 11) as u8) { return false; }
        i +%= 1;
    }
    return true;
}

@entry
fn kmain() -> ! {
    // Verify 4x-unrolled __mantle_reset zeroed all 4104 bytes of .bss (including tail)
    let mut bss_ok: bool = true;
    let mut k: usize = 0;
    while k < 4104 {
        if BSS_LARGE[k] != 0 { bss_ok = false; }
        k +%= 1;
    }

    // Exercise bounded AtomicUsize + critical ring buffer + nested critical
    let mut sum: u64 = 0;
    let mut n: u64 = 0;
    while n < 128 {
        let h: usize = RING_HEAD.load();
        RING_BUF[h] = (n & 0xff) as u8;
        RING_HEAD.store((h +% 1) & 63);
        critical {
            critical {
                sum +%= RING_BUF[CRIT_IDX] as u64;
                CRIT_IDX = (CRIT_IDX +% 1) & 63;
            }
        }
        n +%= 1;
    }

    let ops_ok: bool = check_word_ops(0xA5, -3);
    if bss_ok && ops_ok && sum == 8128 {
        puts("PERF_OK\n");
    } else {
        puts("PERF_FAIL\n");
    }
    Power.finisher = 0x5555;
    loop { asm("wfi"); }
}
"#,
    )
    .unwrap();

    // Build with `--debug` + `--opt 2` (verifies `!dbg` + `!range` coexist cleanly) and run in QEMU
    let rv_opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        debug_info: true,
        build_dir: dir.join("build_rv_dbg"),
        ..CompileOptions::default()
    };
    assert!(check_file_frontend_only(&src_path, &rv_opts).is_ok());
    let built = build_file(&src_path, &rv_opts).expect("perf_runtime build failed");
    let res = qemu::run_captured(&rv_opts.board, &built.elf_path, Duration::from_secs(10))
        .expect("qemu run perf_runtime failed");
    assert_eq!(res.exit_code, 0);
    assert_eq!(res.stdout, "PERF_OK\n");

    // 2. Cross-compile & ELF-audit word-width array ops across strict-alignment & Flash boards
    //    (guarantees zero hidden `memset`/`memcpy`/`__aeabi_memcpy*` symbols!)
    for (bname, opt) in [
        ("arm-cortex-m4", OptLevel::Oz),
        ("aarch64-qemu-virt", OptLevel::O2),
        ("riscv32-esp32c3", OptLevel::O2),
    ] {
        let opts = CompileOptions {
            board: BoardProfile::from_name(bname).unwrap(),
            opt,
            build_dir: dir.join(format!("build_{bname}")),
            ..CompileOptions::default()
        };
        let b = build_file(&src_path, &opts)
            .unwrap_or_else(|e| panic!("word-width cross-build failed on {bname}:\n{e}"));
        assert!(b.audit.text_bytes > 0);
    }

    // Strict-alignment ARMv6-M (Cortex-M0+, no hardware atomics): verify word-width init/copy
    // + runtime unaligned pointer fallback compiles cleanly with zero runtime library calls.
    let m0_path = dir.join("m0_word_ops.mantle");
    fs::write(
        &m0_path,
        r#"
static mut SRC: [u8; 67] = [0x33; 67];
static mut BSS: [u8; 512] = [0; 512];

@entry
fn kmain() -> ! {
    let z: [u8; 67] = [0; 67];
    let p: [u8; 35] = [0x5A; 35];
    let cp: [u8; 67] = SRC;
    let unaligned_ptr: *const [u8; 40] = ((&cp[0] as usize) +% 1) as *const [u8; 40];
    let ucp: [u8; 40] = *unaligned_ptr;
    BSS[0] = z[0] +% p[0] +% ucp[0];
    loop { asm("wfi"); }
}
"#,
    )
    .unwrap();
    for (label, opt) in [("m0_o2", OptLevel::O2), ("m0_oz", OptLevel::Oz)] {
        let opts = CompileOptions {
            board: BoardProfile::arm_cortex_m0plus(),
            opt,
            build_dir: dir.join(format!("build_{label}")),
            ..CompileOptions::default()
        };
        let b = build_file(&m0_path, &opts)
            .unwrap_or_else(|e| panic!("strict-alignment Cortex-M0+ build failed ({label}):\n{e}"));
        assert!(b.audit.text_bytes > 0);
    }

    // 3. Safety regression: escaped/unbounded static MUST still trap on OOB in `mantle test`!
    //    Also tests `mantle test` incremental build cache hit & filter invalidation!
    let trap_path = dir.join("bounds_safety.mantle");
    fs::write(
        &trap_path,
        r#"
static mut ESCAPED_IDX: usize = 0;
static mut SMALL_BUF: [u8; 8] = [0; 8];

@test
fn test_in_bounds_ok() {
    SMALL_BUF[7] = 42;
    assert_eq(SMALL_BUF[7], 42);
}

@test(should_trap)
fn test_escaped_static_oob_still_traps() {
    let p: *usize = &mut ESCAPED_IDX;
    *p = 10;
    let _ = SMALL_BUF[ESCAPED_IDX];
}
"#,
    )
    .unwrap();
    let test_opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("build_test_cache"),
        ..CompileOptions::default()
    };
    let rep1 = test_file_filtered(&trap_path, &test_opts, None).expect("first test run failed");
    assert_eq!(rep1.passed, 2);
    assert_eq!(rep1.failed, 0);
    let elf_p = test_opts.build_dir.join("bounds_safety_test.elf");
    let hash_p = test_opts.build_dir.join("bounds_safety_test.mantle.hash");
    assert!(hash_p.is_file(), "expected test incremental hash cache");
    let mtime1 = fs::metadata(&elf_p).unwrap().modified().unwrap();

    // Second identical run must hit cache (ELF mtime unchanged!)
    let rep2 = test_file_filtered(&trap_path, &test_opts, None).expect("cached test run failed");
    assert_eq!(rep2.passed, 2);
    assert_eq!(rep2.failed, 0);
    let mtime2 = fs::metadata(&elf_p).unwrap().modified().unwrap();
    assert_eq!(mtime1, mtime2, "expected cached test ELF not to be rebuilt");

    // Different `--filter` invalidates cache and runs only the matching test
    let rep3 = test_file_filtered(&trap_path, &test_opts, Some("in_bounds"))
        .expect("filtered test run failed");
    assert_eq!(rep3.passed, 1);
    assert_eq!(rep3.failed, 0);

    // 4. Layout regression: RV64 `hello_uart` `.text` is no longer bloated to 2048 B,
    //    while AArch64 `@irq` `__mantle_aarch64_vectors` stays 2048-byte aligned!
    let hello_built = build_file(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/hello_uart.mantle"),
        &CompileOptions {
            board: BoardProfile::riscv64_qemu_virt(),
            opt: OptLevel::O2,
            build_dir: dir.join("build_hello_sz"),
            ..CompileOptions::default()
        },
    )
    .expect("hello_uart build failed");
    assert!(
        hello_built.audit.text_bytes <= 128,
        "RV64 hello_uart .text unexpectedly bloated to {} B",
        hello_built.audit.text_bytes
    );

    let aa64_path = dir.join("aa64_align.mantle");
    fs::write(
        &aa64_path,
        r#"
static TICKS: AtomicU64 = 0;
@irq(vector = "irq")
fn on_irq() { let _ = TICKS.add(1); }
@entry
fn kmain() -> ! { wait TICKS.load() > 0; loop { asm("wfi"); } }
"#,
    )
    .unwrap();
    let aa64_built = build_file(
        &aa64_path,
        &CompileOptions {
            board: BoardProfile::aarch64_qemu_virt(),
            opt: OptLevel::O2,
            build_dir: dir.join("build_aa64_align"),
            ..CompileOptions::default()
        },
    )
    .expect("aa64 align build failed");
    let elf_bytes = fs::read(&aa64_built.elf_path).unwrap();
    let vec_addr = find_elf64_symbol_addr(&elf_bytes, "__mantle_aarch64_vectors")
        .expect("__mantle_aarch64_vectors missing from AArch64 ELF");
    assert_eq!(
        vec_addr % 2048,
        0,
        "AArch64 VBAR_EL1 vector table at 0x{vec_addr:x} is not 2048-byte aligned"
    );

    // 5. Code-size & stack-size regressions (noreturn `-> !`, compact reset, closed-world elision)
    let blinky_built = build_file(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/cortex_m4_blinky.mantle"),
        &CompileOptions {
            board: BoardProfile::arm_cortex_m4(),
            opt: OptLevel::Oz,
            build_dir: dir.join("build_blinky_sz"),
            ..CompileOptions::default()
        },
    )
    .expect("cortex_m4_blinky Oz build failed");
    assert!(
        blinky_built.audit.text_bytes <= 260,
        "cortex_m4_blinky Oz .text regressed to {} B",
        blinky_built.audit.text_bytes
    );
    match blinky_built.audit.stack {
        mantle::stack_audit::StackUsage::Bounded { main_bytes, .. } => assert_eq!(
            main_bytes, 0,
            "noreturn kmain on Cortex-M4 should use 0 B main stack"
        ),
        other => panic!("expected bounded stack, got {other:?}"),
    }

    let aa64_uart_built = build_file(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/aarch64_uart.mantle"),
        &CompileOptions {
            board: BoardProfile::aarch64_qemu_virt(),
            opt: OptLevel::O2,
            build_dir: dir.join("build_aa64_uart_sz"),
            ..CompileOptions::default()
        },
    )
    .expect("aarch64_uart O2 build failed");
    assert!(
        aa64_uart_built.audit.text_bytes <= 184,
        "aarch64_uart O2 .text regressed to {} B",
        aa64_uart_built.audit.text_bytes
    );

    // 6. Cache-key isolation regression: `-o custom.elf` must NOT poison default `.mantle/build/{stem}.elf`
    let shared_bdir = dir.join("shared_cache");
    let custom_out = dir.join("custom_hello.elf");
    let hello_src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/hello_uart.mantle");
    let b_custom = build_file(
        &hello_src,
        &CompileOptions {
            board: BoardProfile::riscv64_qemu_virt(),
            opt: OptLevel::O2,
            output: Some(custom_out.clone()),
            build_dir: shared_bdir.clone(),
            ..CompileOptions::default()
        },
    )
    .expect("custom -o build failed");
    assert_eq!(b_custom.elf_path, custom_out);
    let default_elf = shared_bdir.join("hello_uart.elf");
    fs::write(&default_elf, b"stale_placeholder").unwrap();
    let b_default = build_file(
        &hello_src,
        &CompileOptions {
            board: BoardProfile::riscv64_qemu_virt(),
            opt: OptLevel::O2,
            output: None,
            build_dir: shared_bdir.clone(),
            ..CompileOptions::default()
        },
    )
    .expect("default build after -o must rebuild instead of reading stale placeholder");
    assert_eq!(b_default.elf_path, default_elf);
    assert!(b_default.audit.text_bytes <= 128);

    // 7. Pass-2 runtime correctness & safety in QEMU + Cortex-M0+ strict alignment:
    //    - Embedded `[0; 512]` / `[val; 35]` inside aligned struct (word-width) & `@packed` struct (byte-safe)
    //    - Pointer-based `[val; 40]` with deliberately unaligned +1 pointer (runtime fallback!)
    //    - Unrolled small tagged-enum copy + safe constant div/rem + expanded SSA `CheckedArith` & `critical`
    let p2_path = dir.join("pass2_rt.mantle");
    fs::write(
        &p2_path,
        r#"
mmio Uart0 @ 0x1000_0000 { thr: wo u8 @ 0x00, lsr: ro u8 @ 0x05 { tx_empty: bit 5 } }
mmio Power @ 0x0010_0000 { finisher: wo u32 @ 0x00 }

struct Packet { hdr: u64, payload: [u8; 67] }
@packed
struct PackedPkt { tag: u8, payload: [u8; 19] }
enum Ev { None, Val(u32), Pair(u32) }

static mut SRC_PKT: Packet = Packet { hdr: 99, payload: [0x44; 67] };
static mut CRIT_SUM: u32 = 0;

fn unused_dead_fn(a: u32) -> u32 { return a + 1; }
fn putc(c: u8) { wait Uart0.lsr.tx_empty; Uart0.thr = c; }
fn puts(s: []const u8) { for b in s { putc(b); } }

fn check_pass2(seed: u8, div_in: u32) -> bool {
    // Embedded aligned struct repeat init + copy
    let p: Packet = Packet { hdr: 7, payload: [seed; 67] };
    if p.hdr != 7 || p.payload[0] != seed || p.payload[66] != seed { return false; }
    let cp: Packet = SRC_PKT;
    if cp.hdr != 99 || cp.payload[0] != 0x44 || cp.payload[66] != 0x44 { return false; }

    // @packed struct embedded repeat init (must stay byte-safe)
    let pp: PackedPkt = PackedPkt { tag: 3, payload: [0x77; 19] };
    if pp.tag != 3 || pp.payload[0] != 0x77 || pp.payload[18] != 0x77 { return false; }

    // Unaligned pointer-based ArrayRepeat (>= 4 words -> exercises runtime alignment fallback!)
    let mut raw: [u8; 48] = [0xEE; 48];
    let uptr: *mut [u8; 40] = ((&mut raw[0] as usize) +% 1) as *mut [u8; 40];
    *uptr = [0x3C; 40];
    if raw[0] != 0xEE || raw[1] != 0x3C || raw[40] != 0x3C || raw[41] != 0xEE { return false; }

    // Small tagged-enum copy + constant div/rem + checked add with SSA params
    let e1: Ev = Ev::Val(div_in);
    let e2: Ev = e1;
    let q: u32 = match e2 {
        Ev::None => 0,
        Ev::Val(v) => (v / 10) + (v % 10),
        Ev::Pair(v) => v,
    };
    if q != 17 { return false; } // 125 / 10 + 125 % 10 = 12 + 5 = 17

    critical {
        CRIT_SUM = CRIT_SUM + q;
    }
    return CRIT_SUM == 17;
}

@entry
fn kmain() -> ! {
    if check_pass2(0x5A, 125) {
        puts("PASS2_OK\n");
    } else {
        puts("PASS2_FAIL\n");
    }
    Power.finisher = 0x5555;
    loop { asm("wfi"); }
}
"#,
    )
    .unwrap();
    let p2_rv_opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        debug_info: true,
        build_dir: dir.join("build_p2_rv"),
        ..CompileOptions::default()
    };
    let p2_built = build_file(&p2_path, &p2_rv_opts).expect("pass2_rt RV64 build failed");
    let p2_res = qemu::run_captured(
        &p2_rv_opts.board,
        &p2_built.elf_path,
        Duration::from_secs(10),
    )
    .expect("pass2_rt QEMU run failed");
    assert_eq!(p2_res.exit_code, 0);
    assert_eq!(p2_res.stdout, "PASS2_OK\n");

    // Verify Cortex-M0+ strict-alignment cross-build of pointer/struct ArrayRepeat (zero runtime calls)
    let p2_m0_built = build_file(
        &p2_path,
        &CompileOptions {
            board: BoardProfile::arm_cortex_m0plus(),
            opt: OptLevel::Oz,
            build_dir: dir.join("build_p2_m0"),
            ..CompileOptions::default()
        },
    )
    .expect("pass2_rt Cortex-M0+ build failed");
    assert!(p2_m0_built.audit.text_bytes > 0);

    // Verify signed `INT_MIN / -1` still traps in `mantle test`!
    let sdiv_path = dir.join("sdiv_trap.mantle");
    fs::write(
        &sdiv_path,
        r#"
fn do_div(a: i64, b: i64) -> i64 { return a / b; }
@test
fn test_const_div_ok() {
    let x: i64 = -42;
    assert_eq(x / 7, -6);
}
@test(should_trap)
fn test_signed_min_div_neg1_traps() {
    let min_val: i64 = (-9223372036854775807 as i64) -% 1;
    let _ = do_div(min_val, -1);
}
@test(should_trap)
fn test_const_signed_min_div_neg1_traps() {
    let min_val: i64 = (-9223372036854775807 as i64) -% 1;
    let _ = min_val / -1;
}
"#,
    )
    .unwrap();
    let sdiv_rep = test_file_filtered(
        &sdiv_path,
        &CompileOptions {
            board: BoardProfile::riscv64_qemu_virt(),
            opt: OptLevel::O2,
            build_dir: dir.join("build_sdiv_test"),
            ..CompileOptions::default()
        },
        None,
    )
    .expect("sdiv trap test failed");
    assert_eq!(sdiv_rep.passed, 3);
    assert_eq!(sdiv_rep.failed, 0);

    let _ = fs::remove_dir_all(&dir);
}

fn find_elf64_symbol_addr(data: &[u8], target_name: &str) -> Option<u64> {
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
    let e_shoff = r64(40) as usize;
    let e_shentsize = r16(58) as usize;
    let e_shnum = r16(60) as usize;
    for i in 0..e_shnum {
        let sh = e_shoff + i * e_shentsize;
        if r32(sh + 4) != 2 {
            continue; // SHT_SYMTAB
        }
        let sh_off = r64(sh + 24) as usize;
        let sh_size = r64(sh + 32) as usize;
        let str_idx = r32(sh + 40) as usize;
        let entsize = r64(sh + 56) as usize;
        let str_sh = e_shoff + str_idx * e_shentsize;
        let str_off = r64(str_sh + 24) as usize;
        let str_size = r64(str_sh + 32) as usize;
        let strtab = &data[str_off..str_off + str_size];
        for s in 0..(sh_size / entsize) {
            let sym = sh_off + s * entsize;
            let name_off = r32(sym) as usize;
            let end = strtab[name_off..]
                .iter()
                .position(|&b| b == 0)
                .map(|p| name_off + p)
                .unwrap_or(strtab.len());
            if &strtab[name_off..end] == target_name.as_bytes() {
                return Some(r64(sym + 8));
            }
        }
    }
    None
}

#[test]
fn e2e_transparent_and_endian_structs_in_qemu() {
    use mantle::driver::test_file;
    let dir = temp_build_dir("transparent_endian_e2e");
    let src = dir.join("main.mantle");
    fs::write(
        &src,
        r#"
@transparent
struct PhysAddr {
    raw: u64,
}

@transparent
struct PageAddr {
    inner: PhysAddr,
}

impl PhysAddr {
    fn add_off(&self, off: u64) -> PhysAddr {
        return PhysAddr { raw: self.raw + off };
    }
}

enum EtherType: u16 {
    Ipv4 = 0x0800,
    Arp = 0x0806,
}

@packed
@big_endian
struct InnerBe {
    magic: u16,
}

@packed
@big_endian
struct NetPacket {
    ver: u8,
    ethertype: EtherType,
    len: u16,
    seq: u32,
    ts: u64,
    inner: InnerBe,
    ports: [u16; 4],
}

@packed
@little_endian
struct LePacket {
    tag: u8,
    val: u32,
}

@big_endian
@bitfield(u16)
struct TcpFlags {
    fin: bit 0,
    syn: bit 1,
    data_off: bits 12..=15,
}

static STATIC_ADDR: PhysAddr = PhysAddr { raw: 0x8000_1000 };
static STATIC_NET: NetPacket = NetPacket {
    ver: 0x45,
    ethertype: EtherType::Ipv4,
    len: 0x1234,
    seq: 0x0102_0304,
    ts: 0x0102_0304_0506_0708,
    inner: InnerBe { magic: 0xBEEF },
    ports: [0x0050, 0x01BB, 0x1F90, 0x270F],
};
static STATIC_FLAGS: TcpFlags = TcpFlags { fin: true, syn: true, data_off: 5 };

fn bump_addr(p: PageAddr) -> PhysAddr {
    return p.inner.add_off(0x20);
}

@test
fn test_transparent_wrapper() {
    assert_eq(size_of(PhysAddr), 8);
    assert_eq(align_of(PhysAddr), 8);
    assert_eq(size_of(PageAddr), 8);
    assert_eq(STATIC_ADDR.raw, 0x8000_1000);
    let p = PageAddr { inner: STATIC_ADDR };
    let out = bump_addr(p);
    assert_eq(out.raw, 0x8000_1020);
}

@test
fn test_big_endian_static_and_raw_bytes() {
    assert_eq(size_of(NetPacket), 27);
    assert_eq(align_of(NetPacket), 1);

    // Logical reads return host values
    assert_eq(STATIC_NET.ver, 0x45);
    assert_eq(STATIC_NET.ethertype as u16, 0x0800);
    assert_eq(STATIC_NET.len, 0x1234);
    assert_eq(STATIC_NET.seq, 0x0102_0304);
    assert_eq(STATIC_NET.ts, 0x0102_0304_0506_0708);
    assert_eq(STATIC_NET.inner.magic, 0xBEEF);
    assert_eq(STATIC_NET.ports[0], 0x0050);
    assert_eq(STATIC_NET.ports[1], 0x01BB);
    assert_eq(STATIC_NET.ports[2], 0x1F90);
    assert_eq(STATIC_NET.ports[3], 0x270F);

    // Raw memory bytes must be in exact big-endian wire order
    let raw: *const u8 = (&STATIC_NET) as *const u8;
    assert_eq(raw[0], 0x45);
    assert_eq(raw[1], 0x08);
    assert_eq(raw[2], 0x00);
    assert_eq(raw[3], 0x12);
    assert_eq(raw[4], 0x34);
    assert_eq(raw[5], 0x01);
    assert_eq(raw[6], 0x02);
    assert_eq(raw[7], 0x03);
    assert_eq(raw[8], 0x04);
    assert_eq(raw[9], 0x01);
    assert_eq(raw[16], 0x08);
    assert_eq(raw[17], 0xBE);
    assert_eq(raw[18], 0xEF);
    assert_eq(raw[19], 0x00);
    assert_eq(raw[20], 0x50);
}

@test
fn test_big_endian_mutations_arrays_and_bitfields() {
    let mut pkt = STATIC_NET;
    pkt.len += 2;
    pkt.seq = 0xAABB_CCDD;
    pkt.inner.magic = 0xCAFE;

    let raw: *const u8 = (&pkt) as *const u8;
    assert_eq(raw[3], 0x12);
    assert_eq(raw[4], 0x36);
    assert_eq(raw[5], 0xAA);
    assert_eq(raw[6], 0xBB);
    assert_eq(raw[7], 0xCC);
    assert_eq(raw[8], 0xDD);
    assert_eq(raw[17], 0xCA);
    assert_eq(raw[18], 0xFE);

    // Array copy out of @big_endian struct into native array must swap every u16 element
    let native_ports: [u16; 4] = pkt.ports;
    assert_eq(native_ports[0], 0x0050);
    assert_eq(native_ports[1], 0x01BB);
    assert_eq(native_ports[2], 0x1F90);
    assert_eq(native_ports[3], 0x270F);

    // ArrayRepeat write into @big_endian struct must store BE bytes in memory
    pkt.ports = [0x1234; 4];
    assert_eq(pkt.ports[2], 0x1234);
    assert_eq(raw[19], 0x12);
    assert_eq(raw[20], 0x34);
    assert_eq(raw[25], 0x12);
    assert_eq(raw[26], 0x34);

    // @big_endian @bitfield(u16) static + runtime mutation
    assert(STATIC_FLAGS.fin);
    assert(STATIC_FLAGS.syn);
    assert_eq(STATIC_FLAGS.data_off, 5);
    assert_eq(STATIC_FLAGS.raw, 0x5003);
    let f_raw: *const u8 = (&STATIC_FLAGS) as *const u8;
    assert_eq(f_raw[0], 0x50);
    assert_eq(f_raw[1], 0x03);

    let mut f = STATIC_FLAGS;
    f.fin = false;
    f.data_off = 0xA;
    assert_eq(f.raw, 0xA002);
    let f_mut_raw: *const u8 = (&f) as *const u8;
    assert_eq(f_mut_raw[0], 0xA0);
    assert_eq(f_mut_raw[1], 0x02);

    // @little_endian stores native LE bytes on RISC-V
    let le = LePacket { tag: 7, val: 0x1122_3344 };
    assert_eq(le.val, 0x1122_3344);
    let le_raw: *const u8 = (&le) as *const u8;
    assert_eq(le_raw[0], 7);
    assert_eq(le_raw[1], 0x44);
    assert_eq(le_raw[2], 0x33);
    assert_eq(le_raw[3], 0x22);
    assert_eq(le_raw[4], 0x11);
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
    let report = test_file(&src, &opts).expect("transparent & endian QEMU tests failed");
    assert_eq!(report.passed, 3, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_phase1_generics_ring_option_result_in_qemu() {
    let dir = temp_build_dir("phase1_generics");
    let lib_path = dir.join("ring.mantle");
    fs::write(
        &lib_path,
        r#"pub enum Option<T> {
    None,
    Some(T),
}

impl<T> Option<T> {
    pub fn is_some(&self) -> bool {
        return match *self {
            Option::Some(_) => true,
            Option::None => false,
        };
    }
}

pub struct Ring<T, const N: usize> {
    buf: [T; N],
    head: usize,
    tail: usize,
    count: usize,
}

impl<T, const N: usize> Ring<T, N> {
    pub fn new(zero: T) -> Self {
        static_assert(N > 0 && (N & (N - 1)) == 0);
        return Ring {
            buf: [zero; N],
            head: 0,
            tail: 0,
            count: 0,
        };
    }

    pub fn push(&mut self, item: T) -> bool {
        if self.count >= N {
            return false;
        }
        self.buf[self.head] = item;
        self.head = (self.head +% 1) & (N - 1);
        self.count += 1;
        return true;
    }

    pub fn pop(&mut self) -> Option<T> {
        if self.count == 0 {
            return Option::None;
        }
        let item: T = self.buf[self.tail];
        self.tail = (self.tail +% 1) & (N - 1);
        self.count -= 1;
        return Option::Some(item);
    }

    pub fn capacity(&self) -> usize {
        return N;
    }
}

pub fn swap<T>(a: *T, b: *T) {
    let tmp: T = *a;
    *a = *b;
    *b = tmp;
}
"#,
    )
    .unwrap();

    let src = dir.join("generics_test.mantle");
    fs::write(
        &src,
        r#"import ring from "ring.mantle";

struct Desc {
    addr: u64,
    len: u16,
}

@test
fn test_generic_ring_u8_and_struct() {
    let mut bytes: ring.Ring<u8, 4> = ring.Ring::new(0);
    assert_eq(bytes.capacity(), 4);
    assert(bytes.push(10));
    assert(bytes.push(20));
    assert(bytes.push(30));
    assert(bytes.push(40));
    assert(!bytes.push(50));

    let first: ring.Option<u8> = bytes.pop();
    assert(first.is_some());
    let v: u8 = match first {
        ring.Option::Some(x) => x,
        ring.Option::None => 0,
    };
    assert_eq(v, 10);

    let mut q: ring.Ring<Desc, 2> = ring.Ring::new(Desc { addr: 0, len: 0 });
    assert(q.push(Desc { addr: 0x8000_1000, len: 512 }));
    let popped: ring.Option<Desc> = q.pop();
    let dlen: u16 = match popped {
        ring.Option::Some(d) => d.len,
        ring.Option::None => 0,
    };
    assert_eq(dlen, 512);
    let empty_opt: ring.Option<Desc> = q.pop();
    assert(!empty_opt.is_some());
}

@test
fn test_generic_swap_and_inferred_calls() {
    let mut a: u32 = 11;
    let mut b: u32 = 99;
    ring.swap(&mut a, &mut b);
    assert_eq(a, 99);
    assert_eq(b, 11);

    let mut x: u8 = 1;
    let mut y: u8 = 2;
    ring.swap::<u8>(&mut x, &mut y);
    assert_eq(x, 2);
    assert_eq(y, 1);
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
    let report =
        mantle::driver::test_file(&src, &opts).expect("Phase 1 generics QEMU tests failed");
    assert_eq!(report.passed, 2, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_phase1_maybe_uninit_ring_and_zeroed_in_qemu() {
    let dir = temp_build_dir("phase1_maybe_uninit");
    let src = dir.join("mu_test.mantle");
    fs::write(
        &src,
        r#"struct Packet {
    addr: u64,
    len: u16,
}

struct Slab<T, const N: usize> {
    slots: [MaybeUninit<T>; N],
    used: usize,
}

impl<T, const N: usize> Slab<T, N> {
    fn new() -> Self {
        return Slab {
            slots: [MaybeUninit::uninit(); N],
            used: 0,
        };
    }

    fn alloc(&mut self, val: T) -> usize {
        let idx: usize = self.used;
        self.slots[idx].write(val);
        self.used += 1;
        return idx;
    }

    fn get(&self, idx: usize) -> T {
        return self.slots[idx].assume_init();
    }

    fn get_mut_ptr(&mut self, idx: usize) -> *T {
        return self.slots[idx].as_mut_ptr();
    }
}

static mut GLOBAL_SLAB: Slab<Packet, 4> = Slab {
    slots: [MaybeUninit::uninit(); 4],
    used: 0,
};

@test
fn test_maybe_uninit_slab_and_ptrs() {
    static_assert(size_of(MaybeUninit<Packet>) == size_of(Packet));
    static_assert(align_of(MaybeUninit<Packet>) == align_of(Packet));

    let mut slab: Slab<Packet, 4> = Slab::new();
    let i0: usize = slab.alloc(Packet { addr: 0x8000_0000, len: 128 });
    let i1: usize = slab.alloc(Packet { addr: 0x8000_1000, len: 256 });
    let p1: *Packet = slab.get_mut_ptr(i1);
    p1.len = 512;

    assert_eq(slab.get(i0).len, 128);
    assert_eq(slab.get(i1).len, 512);

    let z: MaybeUninit<Packet> = MaybeUninit::zeroed();
    let zp: *const Packet = z.as_ptr();
    assert_eq(zp.addr, 0);
    assert_eq(zp.len, 0);

    let gi: usize = GLOBAL_SLAB.alloc(Packet { addr: 0xDEAD_BEEF, len: 42 });
    assert_eq(GLOBAL_SLAB.get(gi).addr, 0xDEAD_BEEF);
    assert_eq(GLOBAL_SLAB.get(gi).len, 42);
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
    let report =
        mantle::driver::test_file(&src, &opts).expect("Phase 1 MaybeUninit QEMU tests failed");
    assert_eq!(report.passed, 1, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_phase1_try_operator_with_defer_and_critical_in_qemu() {
    let dir = temp_build_dir("phase1_try_op");
    let src = dir.join("try_test.mantle");
    fs::write(
        &src,
        r#"enum Option<T> {
    None,
    Some(T),
}

enum Result<T, E> {
    Ok(T),
    Err(E),
}

enum IoErr: u8 {
    Empty = 1,
    Overflow = 2,
}

static mut DEFER_COUNT: u32 = 0;

fn parse_nz(v: u32) -> Result<u32, IoErr> {
    if v == 0 {
        return Result::Err(IoErr::Empty);
    }
    if v > 100 {
        return Result::Err(IoErr::Overflow);
    }
    return Result::Ok(v * 2);
}

fn pipeline(a: u32, b: u32) -> Result<u32, IoErr> {
    defer {
        DEFER_COUNT += 1;
    }
    let x: u32 = parse_nz(a)?;
    let mut y: u32 = 0;
    critical {
        y = parse_nz(b)?;
    }
    return Result::Ok(x + y);
}

fn opt_double(x: Option<u32>) -> Option<u32> {
    let v: u32 = x?;
    return Option::Some(v * 2);
}

@test
fn test_try_result_option_and_defer_cleanup() {
    DEFER_COUNT = 0;
    let r_ok = pipeline(5, 7);
    let ok_val: u32 = match r_ok {
        Result::Ok(v) => v,
        Result::Err(_) => 0,
    };
    assert_eq(ok_val, 24);
    assert_eq(DEFER_COUNT, 1);

    // Early error inside critical block still runs defer and restores interrupts
    let r_err = pipeline(5, 0);
    let err_code: u8 = match r_err {
        Result::Ok(_) => 0,
        Result::Err(e) => e as u8,
    };
    assert_eq(err_code, IoErr::Empty as u8);
    assert_eq(DEFER_COUNT, 2);

    let o1 = opt_double(Option::Some(21));
    let o1_v: u32 = match o1 {
        Option::Some(v) => v,
        Option::None => 0,
    };
    assert_eq(o1_v, 42);

    let o2 = opt_double(Option::None);
    assert(match o2 {
        Option::None => true,
        Option::Some(_) => false,
    });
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
    let report =
        mantle::driver::test_file(&src, &opts).expect("Phase 1 ? operator QEMU tests failed");
    assert_eq!(report.passed, 1, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_phase2_atomic_orderings_cpu_relax_and_cache_in_qemu() {
    let dir = temp_build_dir("phase2_atomics_cache");
    let src = dir.join("sync_test.mantle");
    fs::write(
        &src,
        r#"static LOCK: AtomicBool = false;
static COUNTER: AtomicU32 = 0;
static mut DMA_BUF: [u8; 128] = [0; 128];

fn acquire() {
    while !LOCK.cas(false, true, Order::Acquire, Order::Relaxed) {
        cpu_relax();
    }
}

fn release() {
    LOCK.store(false, Order::Release);
}

@test
fn test_spinlock_orderings_and_cache_intrinsics() {
    acquire();
    let prev: u32 = COUNTER.add(5, Order::Relaxed);
    assert_eq(prev, 0);
    assert_eq(COUNTER.load(Order::SeqCst), 5);
    release();

    let addr: usize = (&DMA_BUF[0] as *const u8) as usize;
    DMA_BUF[0] = 0xAB;
    dcache_clean(addr, 128);
    dcache_invalidate(addr, 128);
    dcache_clean_invalidate(addr, 128);
    icache_invalidate(addr, 64);
    assert_eq(DMA_BUF[0], 0xAB);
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
    let report =
        mantle::driver::test_file(&src, &opts).expect("Phase 2 atomics/cache QEMU tests failed");
    assert_eq!(report.passed, 1, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_phase2_multi_region_dma_size_report_and_per_core_build() {
    let dir = temp_build_dir("phase2_regions_e2e");
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("mantle.toml"),
        r#"[package]
name = "dma_app"
entry = "src/main.mantle"

[target]
board = "riscv64-qemu-virt"
smp = true

[memory]
ram = { origin = 0x8000_0000, length = "64M" }
stack = "32K"

[memory.dma]
origin = 0x8400_0000
length = "4M"
noload = true
sections = [".dma"]
"#,
    )
    .unwrap();
    fs::write(
        dir.join("src/main.mantle"),
        r#"mmio Power @ 0x0010_0000 { finisher: wo u32 @ 0x00 }

extern symbol __dma_start;

@section(".dma")
static mut DMA_RING: [u8; 4096] = [0; 4096];

@per_core
static mut CORE_SCRATCH: u64 = 0;

@entry
fn main() -> ! {
    DMA_RING[0] = (__dma_start & 0xFF) as u8;
    CORE_SCRATCH = DMA_RING[0] as u64;
    Power.finisher = 0x5555;
    loop { asm("wfi"); }
}
"#,
    )
    .unwrap();

    let manifest = mantle::project::load_manifest(&dir.join("mantle.toml")).unwrap();
    let opts = manifest.to_compile_options();
    let built = mantle::driver::build_file(&manifest.entry, &opts).expect("multi-region build");
    let text_report = mantle::stack_audit::format_size_report(&opts.board, &built.audit);
    assert!(
        text_report.contains("DMA   (0x84000000)") && text_report.contains("4096"),
        "expected DMA region usage in size report:\n{text_report}"
    );
    let json_report = mantle::stack_audit::format_size_json(&opts.board, &built.audit);
    assert!(
        json_report.contains("\"regions\"") && json_report.contains("\"name\": \"dma\""),
        "expected regions array in JSON size report:\n{json_report}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_phase3_fn_ptr_vtables_stack_caps_and_task_budgets() {
    // 1. Live QEMU execution of driver vtables, dispatch tables, and effect-typed fn pointers
    let dir = temp_build_dir("phase3_fn_ptrs");
    let test_src = dir.join("vtable_test.mantle");
    fs::write(
        &test_src,
        r#"struct Ops {
    xf: @irq_safe fn(u32) -> u32,
}

@irq_safe
fn add_ten(x: u32) -> u32 { return x +% 10; }

@irq_safe
fn mul_three(x: u32) -> u32 { return x *% 3; }

static VTABLE: [Ops; 2] = [
    Ops { xf: add_ten },
    Ops { xf: mul_three },
];

fn apply_all(cb: @no_fp fn(u32) -> u32, x: u32) -> u32 {
    return cb(x);
}

@test
fn test_vtables_and_indirect_calls() {
    let v0: u32 = VTABLE[0].xf(5);
    assert_eq(v0, 15);
    let v1: u32 = VTABLE[1].xf(v0);
    assert_eq(v1, 45);
    let v2: u32 = apply_all(add_ten, v1);
    assert_eq(v2, 55);
}
"#,
    )
    .unwrap();
    let test_opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("build_test"),
        ..CompileOptions::default()
    };
    let report =
        mantle::driver::test_file(&test_src, &test_opts).expect("Phase 3 fn-ptr QEMU tests failed");
    assert_eq!(report.passed, 1, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);

    // 2. Multi-root `@task(stack = ...)` auditing: spawning a heavy task does NOT charge main,
    //    and each task is audited independently against its own declared budget.
    let task_ok_src = dir.join("task_ok.mantle");
    fs::write(
        &task_ok_src,
        r#"mmio Power @ 0x0010_0000 { finisher: wo u32 @ 0x00 }
static mut SINK: u8 = 0;

@task(stack = "2K")
fn heavy_worker() -> ! {
    let mut buf: [u8; 512] = [0; 512];
    let p: *volatile u8 = &mut buf[0] as *volatile u8;
    *p = 7;
    SINK = *p;
    loop { asm("wfi"); }
}

fn spawn(entry: fn() -> !) -> usize {
    return entry as usize;
}

@entry
fn main() -> ! {
    let _addr: usize = spawn(heavy_worker);
    Power.finisher = 0x5555;
    loop { asm("wfi"); }
}
"#,
    )
    .unwrap();
    let mut small_main_board = BoardProfile::riscv64_qemu_virt();
    small_main_board.stack_size = 256; // Main budget is 256 B (< 512 B task frame!) -> proves task isn't charged to main!
    let ok_opts = CompileOptions {
        board: small_main_board.clone(),
        opt: OptLevel::O0,
        build_dir: dir.join("build_task_ok"),
        ..CompileOptions::default()
    };
    let built = mantle::driver::build_file(&task_ok_src, &ok_opts)
        .expect("task should audit independently from small main stack budget");
    let size_txt = mantle::stack_audit::format_size_report(&ok_opts.board, &built.audit);
    assert!(
        size_txt.contains("@task 'heavy_worker'"),
        "expected @task root in size report:\n{size_txt}"
    );
    let size_json = mantle::stack_audit::format_size_json(&ok_opts.board, &built.audit);
    assert!(
        size_json.contains("\"tasks\"") && size_json.contains("\"heavy_worker\""),
        "expected tasks array in size JSON:\n{size_json}"
    );

    // 3. Task exceeding its own declared stack budget fails the build
    let task_bad_src = dir.join("task_bad.mantle");
    fs::write(
        &task_bad_src,
        r#"static mut SINK: u8 = 0;
@task(stack = 128)
fn tiny_task() -> ! {
    let mut buf: [u8; 512] = [0; 512];
    let p: *volatile u8 = &mut buf[0] as *volatile u8;
    *p = 1;
    SINK = *p;
    loop {}
}
@entry
fn main() -> ! { loop {} }
"#,
    )
    .unwrap();
    let bad_opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O0,
        build_dir: dir.join("build_task_bad"),
        ..CompileOptions::default()
    };
    let err = mantle::driver::build_file(&task_bad_src, &bad_opts)
        .expect_err("expected task stack budget failure");
    assert!(
        err.contains("task 'tiny_task' stack budget exceeded"),
        "unexpected error: {err}"
    );

    // 4. Function pointer `@stack(N)` cap violated fails post-link audit
    let cap_bad_src = dir.join("cap_bad.mantle");
    fs::write(
        &cap_bad_src,
        r#"fn big_cb(x: u32) -> u32 {
    let mut buf: [u8; 512] = [0; 512];
    let p: *volatile u8 = &mut buf[0] as *volatile u8;
    *p = x as u8;
    return *p as u32;
}
fn run(cb: @stack(128) fn(u32) -> u32) -> u32 { return cb(3); }
@entry
fn main() -> ! {
    let _ = run(big_cb);
    loop {}
}
"#,
    )
    .unwrap();
    let cap_opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O0,
        build_dir: dir.join("build_cap_bad"),
        ..CompileOptions::default()
    };
    let cap_err = mantle::driver::build_file(&cap_bad_src, &cap_opts)
        .expect_err("expected @stack(128) contract violation");
    assert!(
        cap_err.contains("function pointer '@stack(128)' contract violated"),
        "unexpected error: {cap_err}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_phase4_x86_64_pvh_unikernel_and_test_harness_build() {
    use mantle::codegen_llvm::{CodegenOptions, emit_test_llvm_ir_with_options};
    use mantle::diag::{Diagnostics, FileMap};
    use mantle::intern::Interner;
    use mantle::lexer::lex;
    use mantle::mir::lower;
    use mantle::parser::parse;
    use mantle::qemu::qemu_args_for_test;
    use mantle::sema::check_with_full_options;
    use mantle::stack_audit::audit_elf64;
    use std::process::Command;

    let dir = temp_build_dir("phase4_x86_64_pvh");
    let board = BoardProfile::from_name("x86_64-pvh").expect("x86_64-pvh board");
    assert!(board.pvh_boot);
    assert_eq!(board.irq_hw_frame_bytes, 160);

    // 1. Build flagship `examples/hello_unikernel.mantle` and verify PVH ELF note + IDT + audit
    let example = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/hello_unikernel.mantle");
    let opts = CompileOptions {
        board: board.clone(),
        opt: OptLevel::O2,
        build_dir: dir.join("build_hello"),
        ..CompileOptions::default()
    };
    let built = mantle::driver::build_file(&example, &opts).expect("x86_64-pvh build failed");
    let elf_bytes = fs::read(&built.elf_path).unwrap();
    // Verify ELF contains `Xen\0` note + XEN_ELFNOTE_PHYS32_ENTRY (18) + `.note.Xen` section
    assert!(
        built.audit.sections.iter().any(|s| s.name == ".note.Xen"),
        "expected .note.Xen section in x86_64-pvh ELF: {:?}",
        built.audit.sections
    );
    assert!(
        elf_bytes.windows(4).any(|w| w == b"Xen\0"),
        "expected Xen ELF note owner string in x86_64-pvh ELF"
    );
    let qargs = qemu_args_for_test(&board, &built.elf_path);
    assert!(
        qargs.iter().any(|a| a.contains("isa-debug-exit")),
        "expected isa-debug-exit in x86_64-pvh QEMU args: {qargs:?}"
    );

    // 2. Verify x86_64-pvh `@test` + `@test(should_trap)` harness compiles, links, and passes ELF audit
    let test_src = r#"
@test
fn test_add() {
    let x: u32 = 20 + 22;
    assert_eq(x, 42);
}

@test(should_trap)
fn test_overflow_traps() {
    let a: u8 = 250;
    let b: u8 = 20;
    let _c: u8 = a + b;
}
"#;
    let mut diags = Diagnostics::new();
    let tokens = lex(test_src, &mut diags);
    let mut interner = Interner::new();
    let mut ast = parse(test_src, &tokens, &mut interner, &mut diags);
    assert!(!diags.has_errors());
    let checked = check_with_full_options(&mut ast, &interner, 64, false, false, None, &mut diags);
    assert!(!diags.has_errors());
    let mir = lower(&ast, &checked, &interner);
    let mut fm = FileMap::new();
    fm.add_file("pvh_test.mantle", test_src.into());
    let ir = emit_test_llvm_ir_with_options(
        &mir,
        &board.target_triple,
        board.ptr_bits,
        false,
        CodegenOptions {
            pvh_boot: true,
            ..CodegenOptions::default()
        },
        None,
        &fm,
        None,
    );
    let ll = dir.join("pvh_test.ll");
    let obj = dir.join("pvh_test.o");
    let ld = dir.join("pvh_test.ld");
    let elf = dir.join("pvh_test.elf");
    fs::write(&ll, &ir).unwrap();
    fs::write(&ld, board.generate_linker_script("__mantle_reset")).unwrap();
    let mut cc = Command::new("clang");
    cc.args([
        "-target",
        &board.target_triple,
        "-O2",
        "-ffreestanding",
        "-fno-builtin",
        "-nostdlib",
        "-ffunction-sections",
        "-fdata-sections",
        "-fstack-size-section",
        "-Wno-override-module",
    ]);
    for fl in &board.extra_clang_flags {
        cc.arg(fl);
    }
    let c_out = cc.arg("-c").arg(&ll).arg("-o").arg(&obj).output().unwrap();
    assert!(
        c_out.status.success(),
        "clang x86_64-pvh test harness failed:\n{}",
        String::from_utf8_lossy(&c_out.stderr)
    );
    let l_out = Command::new("ld.lld")
        .args(["-T"])
        .arg(&ld)
        .args(["--gc-sections", "-o"])
        .arg(&elf)
        .arg(&obj)
        .output()
        .unwrap();
    assert!(
        l_out.status.success(),
        "ld.lld x86_64-pvh test harness failed:\n{}",
        String::from_utf8_lossy(&l_out.stderr)
    );
    let test_elf_bytes = fs::read(&elf).unwrap();
    let audit = audit_elf64(
        &test_elf_bytes,
        &mir,
        board.stack_size,
        board.irq_hw_frame_bytes,
    )
    .expect("x86_64-pvh test ELF audit failed");
    assert!(audit.text_bytes > 0);

    // 3. When `qemu-system-x86_64` is installed, live-boot hello_unikernel, verify live IDT
    //    `@irq(vector = 32)` + `iretq`, and run `mantle test --board x86_64-pvh` (incl. should_trap)!
    if Command::new(&board.qemu_bin)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        let boot_res =
            mantle::qemu::run_captured(&board, &built.elf_path, std::time::Duration::from_secs(5))
                .expect("live x86_64-pvh hello_unikernel QEMU boot failed");
        assert_eq!(boot_res.exit_code, 0, "stderr:\n{}", boot_res.stderr);
        assert!(
            boot_res
                .stdout
                .contains("hello from mantle x86_64-pvh unikernel"),
            "unexpected x86_64-pvh stdout:\n{}",
            boot_res.stdout
        );

        let pvh_test_path = dir.join("live_pvh_suite.mantle");
        fs::write(&pvh_test_path, test_src).unwrap();
        let test_opts = CompileOptions {
            board: board.clone(),
            opt: OptLevel::O2,
            build_dir: dir.join("build_pvh_suite"),
            ..CompileOptions::default()
        };
        let report = mantle::driver::test_file(&pvh_test_path, &test_opts)
            .expect("live x86_64-pvh mantle test failed");
        assert_eq!(report.passed, 2, "stdout:\n{}", report.raw_stdout);
        assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);

        // Live 256-entry IDT + 15-GPR iretq trampoline test via software `int $32`
        let irq_path = dir.join("live_pvh_irq.mantle");
        fs::write(
            &irq_path,
            r#"static IRQ_COUNT: AtomicU32 = 0;

fn outb(port: u16, val: u8) {
    asm("movw {p}, %dx; movb {v}, %al; outb %al, %dx", p = in(reg) port, v = in(reg) val, clobber("rax", "rdx"), options(nomem));
}

@irq(vector = 32)
fn vec32() {
    let _ = IRQ_COUNT.add(1, Order::SeqCst);
}

@entry
fn kmain() -> ! {
    asm("int $32");
    asm("int $32");
    asm("int $32");
    let n: u32 = IRQ_COUNT.load(Order::Acquire);
    outb(0x3F8, '0' +% (n as u8));
    outb(0x3F8, '\n');
    outb(0xF4, if n == 3 { 0 } else { 1 });
    loop { asm("hlt"); }
}
"#,
        )
        .unwrap();
        let irq_opts = CompileOptions {
            board: board.clone(),
            opt: OptLevel::O2,
            build_dir: dir.join("build_pvh_irq"),
            ..CompileOptions::default()
        };
        let irq_built =
            mantle::driver::build_file(&irq_path, &irq_opts).expect("x86_64-pvh IRQ build failed");
        let irq_res = mantle::qemu::run_captured(
            &board,
            &irq_built.elf_path,
            std::time::Duration::from_secs(5),
        )
        .expect("live x86_64-pvh IDT boot failed");
        assert_eq!(irq_res.exit_code, 0, "stdout:\n{}", irq_res.stdout);
        assert!(
            irq_res.stdout.contains('3'),
            "expected '3' from 3x int $32 IDT handler:\n{}",
            irq_res.stdout
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_phase4_packages_path_git_lockfile_and_pub_visibility() {
    use std::process::Command;

    let dir = temp_build_dir("phase4_packages");
    let pkg_math = dir.join("mathpkg");
    fs::create_dir_all(pkg_math.join("src")).unwrap();
    fs::write(
        pkg_math.join("src/ops.mantle"),
        r#"fn secret() -> u32 { return 7; }
pub fn add_secret(x: u32) -> u32 { return x +% secret(); }
"#,
    )
    .unwrap();

    // Create a local pinned git repository dependency
    let git_repo = dir.join("gitpkg");
    fs::create_dir_all(&git_repo).unwrap();
    fs::write(
        git_repo.join("util.mantle"),
        "pub fn triple(x: u32) -> u32 { return x *% 3; }\n",
    )
    .unwrap();
    assert!(
        Command::new("git")
            .current_dir(&git_repo)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(&git_repo)
            .args(["config", "user.email", "test@example.com"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(&git_repo)
            .args(["config", "user.name", "Test"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(&git_repo)
            .args(["add", "."])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(&git_repo)
            .args(["commit", "-q", "-m", "init"])
            .status()
            .unwrap()
            .success()
    );
    let rev_out = Command::new("git")
        .current_dir(&git_repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    let rev = String::from_utf8_lossy(&rev_out.stdout).trim().to_owned();

    let app = dir.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("mantle.toml"),
        format!(
            r#"[package]
name = "pkg_app"
entry = "src/main.mantle"

[target]
board = "riscv64-qemu-virt"

[dependencies]
math = {{ path = "../mathpkg" }}
util = {{ git = "{}", rev = "{rev}" }}
"#,
            git_repo.display()
        ),
    )
    .unwrap();
    fs::write(
        app.join("src/main.mantle"),
        r#"import ops from "math/ops.mantle";
import util from "util/util.mantle";

@test
fn test_package_imports() {
    let v: u32 = ops.add_secret(5);
    assert_eq(v, 12);
    assert_eq(util.triple(v), 36);
}
"#,
    )
    .unwrap();

    let manifest = mantle::project::load_manifest(&app.join("mantle.toml"))
        .expect("manifest with path + pinned git deps should load");
    let lock_txt = fs::read_to_string(app.join("mantle.lock")).expect("mantle.lock generated");
    assert!(
        lock_txt.contains("name = \"math\"")
            && lock_txt.contains("source = \"path:../mathpkg\"")
            && lock_txt.contains(&rev),
        "unexpected mantle.lock contents:\n{lock_txt}"
    );

    let opts = manifest.to_compile_options();
    let report =
        mantle::driver::test_file(&manifest.entry, &opts).expect("package import QEMU test failed");
    assert_eq!(report.passed, 1, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);

    // Private item in package must remain inaccessible (`E0085`)
    let bad_src = app.join("src/bad.mantle");
    fs::write(
        &bad_src,
        "import ops from \"math/ops.mantle\";\nfn bad() -> u32 { return ops.secret(); }\n",
    )
    .unwrap();
    let err = mantle::driver::check_file_with_options(&bad_src, &opts)
        .expect_err("private package fn must fail with E0085");
    assert!(err.contains("E0085"), "expected E0085, got:\n{err}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_phase4_core_library_suite_in_qemu_and_no_alloc_guard() {
    let core_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("core");
    let manifest = mantle::project::load_manifest(&core_dir.join("mantle.toml"))
        .expect("core/mantle.toml should load");
    let dir = temp_build_dir("phase4_core_suite");
    let mut opts = manifest.to_compile_options();
    opts.build_dir = dir.join("build");
    let report =
        mantle::driver::test_file(&manifest.entry, &opts).expect("core library QEMU tests failed");
    assert_eq!(report.passed, 2, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);

    // Verify `@no_alloc` caller cannot invoke `core/slab.mantle`'s `@alloc` `Slab::alloc` (`E0303`)
    let app = dir.join("no_alloc_check");
    fs::create_dir_all(&app).unwrap();
    fs::write(
        app.join("mantle.toml"),
        format!(
            r#"[package]
name = "check_no_alloc"
entry = "main.mantle"

[dependencies]
core = {{ path = "{}" }}
"#,
            core_dir.display()
        ),
    )
    .unwrap();
    fs::write(
        app.join("main.mantle"),
        r#"import slab from "core/slab.mantle";

@no_alloc
fn bad_path(s: *slab.Slab<u32, 4>) {
    let _ = s.alloc(1);
}
"#,
    )
    .unwrap();
    let app_manifest = mantle::project::load_manifest(&app.join("mantle.toml")).unwrap();
    let app_opts = app_manifest.to_compile_options();
    let err = mantle::driver::check_file_with_options(&app_manifest.entry, &app_opts)
        .expect_err("@no_alloc calling core Slab::alloc must fail with E0303");
    assert!(err.contains("E0303"), "expected E0303, got:\n{err}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_virtio_unikernel_live_disk_io_and_tests_in_qemu() {
    use std::process::Command;

    let uni_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/virtio_unikernel");
    let manifest = mantle::project::load_manifest(&uni_dir.join("mantle.toml"))
        .expect("virtio_unikernel manifest should load");
    let dir = temp_build_dir("virtio_unikernel_e2e");
    let mut opts = manifest.to_compile_options();
    opts.build_dir = dir.join("build");

    // 1. Co-located headless unit tests (RamDisk vtable, CRC32 corruption detection, SpinLock, Scheduler)
    let report =
        mantle::driver::test_file(&manifest.entry, &opts).expect("virtio_unikernel tests failed");
    assert_eq!(report.passed, 2, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);

    // 2. Build ELF & verify `.stack_sizes` + DMA region + independent `@task` roots
    let built =
        mantle::driver::build_file(&manifest.entry, &opts).expect("virtio_unikernel build failed");
    let size_txt = mantle::stack_audit::format_size_report(&opts.board, &built.audit);
    assert!(
        size_txt.contains("DMA   (0x84000000)")
            && size_txt.contains("telemetry_task")
            && size_txt.contains("scrub_task"),
        "expected DMA region and @task roots in size report:\n{size_txt}"
    );

    // 3. Boot live in QEMU with a real modern VirtIO-MMIO v2 virtual disk image and verify on-disk bytes!
    let disk_img = dir.join("vblk.img");
    fs::write(&disk_img, vec![0u8; 512 * 128]).unwrap();
    let out = Command::new(&opts.board.qemu_bin)
        .args([
            "-machine",
            "virt",
            "-bios",
            "none",
            "-nographic",
            "-serial",
            "stdio",
            "-monitor",
            "none",
            "-global",
            "virtio-mmio.force-legacy=false",
            "-drive",
            &format!("file={},format=raw,id=hd0,if=none", disk_img.display()),
            "-device",
            "virtio-blk-device,drive=hd0",
            "-kernel",
        ])
        .arg(&built.elf_path)
        .output()
        .expect("failed to run qemu-system-riscv64");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "virtio_unikernel QEMU exit failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("[virtio] blk_mmio_base=")
            && stdout.contains("[virtio] sectors=128")
            && stdout.contains("[kvlog] selftest_ok_score=6")
            && stdout.contains("all checks passed; shutting down cleanly"),
        "unexpected virtio_unikernel serial output:\n{stdout}"
    );

    // Verify sector 0 on host disk image actually contains our persisted MKV1 record!
    let disk_bytes = fs::read(&disk_img).unwrap();
    assert_eq!(&disk_bytes[0..4], b"MKV1");
    assert_eq!(&disk_bytes[16..25], b"boot.mode");
    assert_eq!(&disk_bytes[25..41], b"mantle-unikernel");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_version_flags_print_package_version() {
    let bin = env!("CARGO_BIN_EXE_mantle");
    let expected = format!("mantle {}\n", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-V", "version"] {
        let out = std::process::Command::new(bin)
            .arg(flag)
            .output()
            .expect("failed to execute mantle binary");
        assert!(
            out.status.success(),
            "`mantle {flag}` failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected);
    }
}

#[test]
fn e2e_virtio_net_example_tests_and_default_boot() {
    let dir = temp_build_dir("virtio_net_example");
    let manifest_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/virtio_net/mantle.toml");
    let manifest =
        mantle::project::load_manifest(&manifest_path).expect("load virtio_net manifest");

    let opts = CompileOptions {
        board: manifest.board.clone(),
        opt: manifest.opt,
        build_dir: dir.clone(),
        ..CompileOptions::default()
    };

    // 1. Run co-located RFC 1071 checksum `@test` functions in QEMU
    let report =
        mantle::driver::test_file(&manifest.entry, &opts).expect("virtio_net @test suite failed");
    assert_eq!(report.passed, 2, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);

    // 2. Build ELF & boot cleanly with the default QEMU runner (no NIC attached)
    let built = build_file(&manifest.entry, &opts).expect("virtio_net build failed");
    let res = qemu::run_captured(&opts.board, &built.elf_path, Duration::from_secs(10))
        .expect("virtio_net QEMU run failed");
    assert_eq!(
        res.exit_code, 0,
        "QEMU exited with {}: stderr={}",
        res.exit_code, res.stderr
    );
    assert!(
        res.stdout.contains("hello from mantle")
            && res.stdout.contains("52:54:00:12:34:56")
            && res
                .stdout
                .contains("No virtio-net device attached; exiting cleanly."),
        "unexpected virtio_net stdout:\n{}",
        res.stdout
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_bootloader_primitives_boot_args_pinned_asm_privilege_drop_and_tlb() {
    use mantle::layout::PrivilegeMode;

    let dir = temp_build_dir("bootloader_primitives");

    // 1. Live QEMU RISC-V test:
    //    - Non-naked `@entry fn kmain(hartid: usize, dtb: *const FdtHeader) -> !` with large `.bss`
    //      (verifies 4x-unrolled `t0..t6` reset loop preserves QEMU's live `a0=hartid`, `a1=dtb`)
    //    - Reads big-endian FDT magic `0xD00D_FEED` directly from QEMU's DTB pointer
    //    - Tests pinned `asm` (`in`, `inout`, `lateout`)
    //    - Configures PMP + `satp=0` + `mepc` + `mstatus.MPP=S`, calls `tlb_invalidate()`,
    //      and drops M-mode -> S-mode via `asm("mret", in("a0") ..., in("a1") ..., options(noreturn))`
    //    - Runs `s_entry` in actual RISC-V Supervisor mode, reads `sstatus`, calls `tlb_invalidate_addr`,
    //      prints verification banner, and exits cleanly.
    let rv_src = r#"
mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

mmio Power @ 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

@packed
@big_endian
struct FdtHeader {
    magic: u32,
    totalsize: u32,
}

// Large .bss forces the 4x-unrolled `__mantle_reset` zero loop to run.
static mut BIG_BSS: [u8; 512] = [0; 512];

fn putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

fn puts(s: []const u8) {
    for b in s {
        putc(b);
    }
}

@no_mangle
fn s_entry(hartid: usize, magic: usize) -> ! {
    // Verify we actually transitioned to S-mode and received exact pinned `a0`/`a1` args!
    let mut sstat: usize = 0;
    asm("csrr {s}, sstatus", s = out(reg) sstat);
    let _ = sstat;
    tlb_invalidate_addr(0x8000_0000);
    if hartid == 0 && magic == 0xCAFE_BABE {
        puts("S_MODE_HANDOFF_OK\n");
        Power.finisher = 0x5555;
    } else {
        puts("S_MODE_HANDOFF_FAIL\n");
        Power.finisher = 0x3333;
    }
    loop {
        cpu_wait();
    }
}

@entry
fn kmain(hartid: usize, dtb: *const FdtHeader) -> ! {
    // Verify .bss was zeroed without clobbering a0/a1
    if BIG_BSS[0] != 0 || BIG_BSS[511] != 0 {
        puts("BSS_FAIL\n");
        Power.finisher = 0x3333;
        loop { cpu_wait(); }
    }
    // Verify live QEMU boot args (hartid == 0 and valid FDT magic 0xD00DFEED)
    if hartid == 0 && dtb.magic == 0xD00D_FEED && dtb.totalsize > 64 {
        puts("BOOT_ARGS_OK\n");
    } else {
        puts("BOOT_ARGS_FAIL\n");
        Power.finisher = 0x3333;
        loop { cpu_wait(); }
    }

    // Exercise pinned `inout("t0")`, `in("t1")`, and `lateout("t2")`
    let mut acc: usize = 10;
    let delta: usize = 32;
    let mut copy_out: usize = 0;
    asm(
        "add t0, t0, t1; mv t2, t0",
        inout("t0") acc,
        in("t1") delta,
        lateout("t2") copy_out,
    );
    if acc == 42 && copy_out == 42 {
        puts("PINNED_ASM_OK\n");
    } else {
        puts("PINNED_ASM_FAIL\n");
        Power.finisher = 0x3333;
        loop { cpu_wait(); }
    }

    // Grant S-mode RWX access to all physical memory via PMP entry 0 (TOR mode)
    let pmp_top: usize = 0x3FFF_FFFF_FFFF_FFFF;
    let pmp_cfg: usize = 0x0F; // TOR + R + W + X
    let target_pc: usize = s_entry as usize;
    let mut mstat: usize = 0;
    asm("csrr {m}, mstatus", m = out(reg) mstat);
    // Clear MPP (bits 12:11) and MPIE (bit 7), then set MPP = 0b01 (Supervisor)
    mstat = (mstat & ~(0x1880 as usize)) | 0x0800;
    asm(
        "csrw pmpaddr0, {top}; csrw pmpcfg0, {cfg}; csrw satp, zero; csrw mepc, {epc}; csrw mstatus, {ms}",
        top = in(reg) pmp_top,
        cfg = in(reg) pmp_cfg,
        epc = in(reg) target_pc,
        ms = in(reg) mstat,
    );
    icache_invalidate(0, 0);
    tlb_invalidate();

    // Privilege-drop handoff with pinned ABI registers (zero register-clobber hazard!)
    let magic: usize = 0xCAFE_BABE;
    asm(
        "mret",
        in("a0") hartid,
        in("a1") magic,
        options(noreturn),
    );
}
"#;
    let rv_path = dir.join("rv_priv_drop.mantle");
    fs::write(&rv_path, rv_src).unwrap();
    let rv_opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("build_rv"),
        ..CompileOptions::default()
    };
    let rv_built = build_file(&rv_path, &rv_opts).expect("RISC-V priv-drop build failed");
    let rv_res = qemu::run_captured(&rv_opts.board, &rv_built.elf_path, Duration::from_secs(10))
        .expect("RISC-V priv-drop QEMU failed");
    assert_eq!(
        rv_res.exit_code, 0,
        "RISC-V priv-drop exited {}: stdout=\n{}\nstderr=\n{}",
        rv_res.exit_code, rv_res.stdout, rv_res.stderr
    );
    assert!(
        rv_res.stdout.contains("BOOT_ARGS_OK")
            && rv_res.stdout.contains("PINNED_ASM_OK")
            && rv_res.stdout.contains("S_MODE_HANDOFF_OK"),
        "unexpected RISC-V priv-drop output:\n{}",
        rv_res.stdout
    );

    // 2. Cross-target clang + ld.lld + ELF audit verification for Supervisor RISC-V,
    //    EL2 SMP AArch64, and boot-arg Cortex-M4
    let s_kern_src = r#"
static mut TICKS: u64 = 0;

@irq
fn s_timer_isr() {
    TICKS +%= 1;
}

fn sbi_ecall(eid: usize, fid: usize, arg0: usize) -> usize {
    let mut err: usize = 0;
    let mut val: usize = 0;
    asm(
        "ecall",
        in("a7") eid,
        in("a6") fid,
        in("a0") arg0,
        lateout("a0") err,
        lateout("a1") val,
    );
    return err +% val;
}

@entry
fn s_main(hartid: usize, dtb: *const u8) -> ! {
    let mut t: u64 = 0;
    critical {
        t = TICKS;
    }
    let _ = sbi_ecall(0x10, 0, hartid +% (dtb as usize) +% (t as usize));
    tlb_invalidate();
    tlb_invalidate_addr(0x8020_0000);
    loop {
        cpu_wait();
    }
}
"#;
    let s_path = dir.join("rv_supervisor.mantle");
    fs::write(&s_path, s_kern_src).unwrap();
    let mut rv_s_board = BoardProfile::riscv64_qemu_virt_fp();
    rv_s_board.privilege = PrivilegeMode::Supervisor;
    let s_opts = CompileOptions {
        board: rv_s_board,
        opt: OptLevel::O2,
        build_dir: dir.join("build_rv_s"),
        ..CompileOptions::default()
    };
    build_file(&s_path, &s_opts).expect("RISC-V supervisor clang/lld/audit failed");

    let aa64_el2_src = r#"
@irq(vector = "irq")
fn el2_irq() {}

fn smc_call(fid: usize, a1: usize) -> usize {
    let mut r0: usize = fid;
    let mut r1: usize = a1;
    asm(
        "hvc #0",
        inout("x0") r0,
        inout("x1") r1,
    );
    return r0 +% r1;
}

@entry
fn el2_boot(dtb: *const u8) -> ! {
    let _ = smc_call(0x8400_0000, dtb as usize);
    tlb_invalidate();
    tlb_invalidate_addr(0x4000_0000);
    loop {
        cpu_wait();
    }
}
"#;
    let aa64_path = dir.join("aa64_el2.mantle");
    fs::write(&aa64_path, aa64_el2_src).unwrap();
    let mut aa64_board = BoardProfile::aarch64_qemu_virt();
    aa64_board.privilege = PrivilegeMode::El2;
    aa64_board.smp = true;
    let aa64_opts = CompileOptions {
        board: aa64_board,
        opt: OptLevel::O2,
        build_dir: dir.join("build_aa64_el2"),
        ..CompileOptions::default()
    };
    build_file(&aa64_path, &aa64_opts).expect("AArch64 EL2 SMP clang/lld/audit failed");

    let cm4_src = r#"
static mut ARG_SUM: u32 = 0;

@entry
fn app_entry(a0: u32, a1: u32) -> ! {
    let mut out: u32 = a0;
    asm("add r0, r0, r1", inout("r0") out, in("r1") a1);
    ARG_SUM = out;
    tlb_invalidate();
    loop {
        cpu_wait();
    }
}
"#;
    let cm4_path = dir.join("cm4_boot_args.mantle");
    fs::write(&cm4_path, cm4_src).unwrap();
    let cm4_opts = CompileOptions {
        board: BoardProfile::arm_cortex_m4(),
        opt: OptLevel::O2,
        build_dir: dir.join("build_cm4"),
        ..CompileOptions::default()
    };
    build_file(&cm4_path, &cm4_opts).expect("Cortex-M4 boot-arg clang/lld/audit failed");

    // 3. Live QEMU x86_64-pvh boot-arg test:
    //    Verifies PVH `%ebx` (`hvm_start_info`) arrives cleanly in `@entry(info: *const HvmStartInfo)`
    //    with `info.magic == 0x336E_C578`, plus pinned x86_64 `asm` and `tlb_invalidate_addr`.
    let pvh_src = r#"
struct HvmStartInfo {
    magic: u32,
    version: u32,
}

static mut BIG_BSS: [u8; 256] = [0; 256];

fn outb(port: u16, val: u8) {
    asm("outb %al, %dx", in("dx") port, in("al") val);
}

fn inb(port: u16) -> u8 {
    let mut v: u8 = 0;
    asm("inb %dx, %al", in("dx") port, lateout("al") v);
    return v;
}

fn putc(c: u8) {
    while (inb(0x3FD) & 0x20) == 0 {
        cpu_relax();
    }
    outb(0x3F8, c);
}

fn puts(s: []const u8) {
    for b in s {
        putc(b);
    }
}

@entry
fn kmain(info: *const HvmStartInfo) -> ! {
    tlb_invalidate_addr(0x0010_0000);
    let mut sum: u64 = 15;
    let addend: u64 = 27;
    let mut out_rdx: u64 = 0;
    asm(
        "addq %rcx, %rax; movq %rax, %rdx",
        inout("rax") sum,
        in("rcx") addend,
        lateout("rdx") out_rdx,
    );
    if BIG_BSS[0] == 0 && info.magic == 0x336E_C578 && sum == 42 && out_rdx == 42 {
        puts("PVH_BOOT_ARGS_OK\n");
        outb(0xF4, 0);
    } else {
        puts("PVH_BOOT_ARGS_FAIL\n");
        outb(0xF4, 1);
    }
    loop {
        cpu_wait();
    }
}
"#;
    let pvh_path = dir.join("pvh_boot_args.mantle");
    fs::write(&pvh_path, pvh_src).unwrap();
    let pvh_opts = CompileOptions {
        board: BoardProfile::x86_64_pvh(),
        opt: OptLevel::O2,
        build_dir: dir.join("build_pvh"),
        ..CompileOptions::default()
    };
    let pvh_built = build_file(&pvh_path, &pvh_opts).expect("x86_64-pvh boot-arg build failed");
    let pvh_res = qemu::run_captured(
        &pvh_opts.board,
        &pvh_built.elf_path,
        Duration::from_secs(10),
    )
    .expect("x86_64-pvh QEMU run failed");
    assert_eq!(
        pvh_res.exit_code, 0,
        "x86_64-pvh exited {}: stdout=\n{}\nstderr=\n{}",
        pvh_res.exit_code, pvh_res.stdout, pvh_res.stderr
    );
    assert!(
        pvh_res.stdout.contains("PVH_BOOT_ARGS_OK"),
        "unexpected x86_64-pvh output:\n{}",
        pvh_res.stdout
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_two_stage_bootloader_example_live_virtio_disk_and_tests() {
    let dir = temp_build_dir("two_stage_bootloader");
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    // 1. Load Stage-1 bootloader manifest & run co-located @test suite (FDT, CRC-32, ELF64 overlap/BSS)
    let boot_manifest_path = root.join("examples/bootloader/mantle.toml");
    let boot_manifest =
        mantle::project::load_manifest(&boot_manifest_path).expect("load bootloader manifest");
    let boot_opts = CompileOptions {
        board: boot_manifest.board.clone(),
        opt: boot_manifest.opt,
        build_dir: dir.join("build_boot"),
        package_roots: boot_manifest.package_roots.clone(),
        ..CompileOptions::default()
    };
    let test_report = mantle::driver::test_file(&boot_manifest.entry, &boot_opts)
        .expect("bootloader @test suite failed");
    assert_eq!(test_report.passed, 6, "stdout:\n{}", test_report.raw_stdout);
    assert_eq!(test_report.failed, 0, "stdout:\n{}", test_report.raw_stdout);

    // 2. Build Stage-1 bootloader ELF & verify zero-disk standalone fallback boot (DTB + M->S + SBI)
    let boot_built = build_file(&boot_manifest.entry, &boot_opts).expect("build Stage-1 failed");
    let fallback_res = qemu::run_captured(
        &boot_opts.board,
        &boot_built.elf_path,
        Duration::from_secs(10),
    )
    .expect("Stage-1 standalone QEMU run failed");
    assert_eq!(
        fallback_res.exit_code, 0,
        "standalone bootloader exited {}: stdout=\n{}\nstderr=\n{}",
        fallback_res.exit_code, fallback_res.stdout, fallback_res.stderr
    );
    assert!(
        fallback_res
            .stdout
            .contains("[boot] FDT model=riscv-virtio,qemu")
            && fallback_res
                .stdout
                .contains("[s-demo] DTB + M->S + SBI ok (spec=0x0000000000020000)"),
        "unexpected standalone bootloader output:\n{}",
        fallback_res.stdout
    );

    // 3. Build separately compiled Stage-2 S-mode kernel payload (`privilege = "supervisor"`, 0x8020_0000)
    let payload_manifest_path = root.join("examples/bootloader/payload/mantle.toml");
    let payload_manifest =
        mantle::project::load_manifest(&payload_manifest_path).expect("load payload manifest");
    assert_eq!(
        payload_manifest.board.privilege,
        mantle::layout::PrivilegeMode::Supervisor
    );
    let payload_opts = CompileOptions {
        board: payload_manifest.board.clone(),
        opt: payload_manifest.opt,
        build_dir: dir.join("build_payload"),
        ..CompileOptions::default()
    };
    let payload_built =
        build_file(&payload_manifest.entry, &payload_opts).expect("build Stage-2 payload failed");
    assert_eq!(payload_built.entry_addr, 0x8020_0000);
    let payload_elf = fs::read(&payload_built.elf_path).unwrap();

    // Compute IEEE 802.3 CRC-32 over the Stage-2 ELF64 bytes
    let crc32_ieee = |bytes: &[u8]| -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in bytes {
            crc ^= b as u32;
            for _ in 0..8 {
                if (crc & 1) != 0 {
                    crc = (crc >> 1) ^ 0xEDB8_8320;
                } else {
                    crc >>= 1;
                }
            }
        }
        crc ^ 0xFFFF_FFFF
    };
    let payload_crc = crc32_ieee(&payload_elf);

    // Pack raw VirtIO disk image: sector 0 = 32-byte BootImageHeader ("MTBL"), sector 1.. = Stage-2 ELF64
    let total_bytes = (512 + payload_elf.len()).div_ceil(512) * 512;
    let mut disk = vec![0u8; total_bytes.max(65536)];
    disk[0..4].copy_from_slice(&0x4C42_544Du32.to_le_bytes()); // BOOT_MAGIC "MTBL"
    disk[4..8].copy_from_slice(&1u32.to_le_bytes()); // BOOT_VERSION = 1
    disk[8..12].copy_from_slice(&(payload_elf.len() as u32).to_le_bytes());
    disk[12..16].copy_from_slice(&payload_crc.to_le_bytes());
    disk[512..512 + payload_elf.len()].copy_from_slice(&payload_elf);
    let disk_img = dir.join("boot_disk.img");
    fs::write(&disk_img, &disk).unwrap();

    // 4. Live 2-stage QEMU boot: Stage-1 M-mode bootloader loads Stage-2 S-mode kernel off VirtIO-Blk!
    let drive_arg = format!("file={},format=raw,id=hd0,if=none", disk_img.display());
    let output = std::process::Command::new(&boot_opts.board.qemu_bin)
        .args([
            "-machine",
            "virt",
            "-bios",
            "none",
            "-nographic",
            "-serial",
            "stdio",
            "-monitor",
            "none",
            "-global",
            "virtio-mmio.force-legacy=false",
            "-drive",
            &drive_arg,
            "-device",
            "virtio-blk-device,drive=hd0",
            "-kernel",
            boot_built.elf_path.to_str().unwrap(),
        ])
        .output()
        .expect("failed to launch QEMU for 2-stage bootloader");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "2-stage bootloader QEMU failed ({:?}):\nstdout:\n{stdout}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("[boot] Mantle Stage-1 Bootloader (RISC-V M-mode)")
            && stdout.contains("[boot] FDT model=riscv-virtio,qemu")
            && stdout.contains("[boot] Stage-2 CRC-32 verified:")
            && stdout.contains("[boot] ELF64 loaded:")
            && stdout.contains("entry=0x0000000080200000")
            && stdout.contains("[boot] handing off M-mode -> S-mode via mret")
            && stdout.contains("[s-kernel] booted in RISC-V Supervisor mode at 0x80200000")
            && stdout.contains("[s-kernel] boot args ok: hart=0")
            && stdout.contains("[s-kernel] sstatus critical + sfence.vma ok")
            && stdout
                .contains("[s-kernel] SBI ok: spec=0x0000000000020000 echo=0x00000000486e0c22")
            && stdout.contains("[s-kernel] requesting clean shutdown via SBI SRST"),
        "unexpected 2-stage bootloader serial output:\n{stdout}"
    );

    // 5. Tamper check: flip 1 bit in the Stage-2 ELF on disk and verify Stage-1 rejects it cleanly!
    disk[512 + 16] ^= 0x01;
    let bad_disk_img = dir.join("bad_disk.img");
    fs::write(&bad_disk_img, &disk).unwrap();
    let bad_drive_arg = format!("file={},format=raw,id=hd0,if=none", bad_disk_img.display());
    let bad_out = std::process::Command::new(&boot_opts.board.qemu_bin)
        .args([
            "-machine",
            "virt",
            "-bios",
            "none",
            "-nographic",
            "-serial",
            "stdio",
            "-monitor",
            "none",
            "-global",
            "virtio-mmio.force-legacy=false",
            "-drive",
            &bad_drive_arg,
            "-device",
            "virtio-blk-device,drive=hd0",
            "-kernel",
            boot_built.elf_path.to_str().unwrap(),
        ])
        .output()
        .expect("failed to launch QEMU for tamper check");
    let bad_stdout = String::from_utf8_lossy(&bad_out.stdout);
    assert!(
        !bad_out.status.success(),
        "tampered image must exit non-zero (SiFive finisher 0x3333)"
    );
    assert!(
        bad_stdout.contains("[boot] ERROR loading Stage-2 image: CRC-32 mismatch")
            && !bad_stdout.contains("[s-kernel]"),
        "expected CRC-32 rejection without launching Stage-2:\n{bad_stdout}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_signed_enum_discriminants_and_const_match_dispatch() {
    let dir = temp_build_dir("signed_enum_const_match_e2e");
    fs::write(
        dir.join("abi.mantle"),
        r#"pub const OP_MEM_ALLOC: u16 = 0x0100;
pub const OP_MEM_FREE: u16 = 0x0101;
pub const OP_IO_LO: u16 = 0x0200;
pub const OP_IO_HI: u16 = 0x023F;

pub enum ErrorCode: i32 {
    Ok = 0,
    InvalidOp = -1,
    InvalidArg = -2,
    Fault = -128,
}
"#,
    )
    .unwrap();

    let src = dir.join("main_test.mantle");
    fs::write(
        &src,
        r#"import abi from "abi.mantle";

pub const OP_NOP: u16 = 0x0000;
const OP_MIN: u16 = 0x0010;
const OP_MAX: u16 = 0x0014;
const ERR_RANGE_LO: i32 = -50;
const ERR_RANGE_HI: i32 = -10;

enum SmallErr: i8 {
    Min = -128,
    AfterMin,
    NegOne = -1,
    Zero,
    Max = 127,
}

enum BigErr: i64 {
    Min = -9223372036854775808,
    AfterMin,
    NegOne = -1,
    Ok = 0,
}

static STATIC_ERR: abi.ErrorCode = abi.ErrorCode::InvalidArg;

fn widen_err(e: abi.ErrorCode) -> i64 {
    return e as i64;
}

fn widen_small(s: SmallErr) -> i64 {
    return s as i64;
}

fn classify_err(e: abi.ErrorCode) -> i32 {
    return match e {
        abi.ErrorCode::Ok => 100,
        abi.ErrorCode::InvalidOp => -10,
        abi.ErrorCode::InvalidArg => -20,
        abi.ErrorCode::Fault => -30,
    };
}

fn classify_err_wild(e: abi.ErrorCode) -> i32 {
    return match e {
        abi.ErrorCode::Ok => 0,
        abi.ErrorCode::InvalidOp => 1,
        _ => 9,
    };
}

fn dispatch_op(op: u16) -> i32 {
    return match op {
        OP_NOP => 0,
        abi.OP_MEM_ALLOC => 1,
        abi.OP_MEM_FREE => 2,
        OP_MIN..=OP_MAX => 3,
        0x0001..=OP_MIN => 4,
        abi.OP_IO_LO..=abi.OP_IO_HI => 5,
        _ => -1,
    };
}

fn classify_signed(code: i32) -> i32 {
    return match code {
        ERR_RANGE_LO..=ERR_RANGE_HI => -100,
        -9..=-1 => -10,
        0 => 0,
        _ => 1,
    };
}

@test
fn test_signed_enum_casts_comparisons_and_match() {
    // Sign-extension from i32 -> i64 and i8 -> i32/i64
    assert_eq(abi.ErrorCode::Ok as i32, 0);
    assert_eq(abi.ErrorCode::InvalidOp as i32, -1);
    assert_eq(abi.ErrorCode::InvalidArg as i32, -2);
    assert_eq(abi.ErrorCode::Fault as i32, -128);
    assert_eq(widen_err(abi.ErrorCode::InvalidOp), -1);
    assert_eq(widen_err(abi.ErrorCode::InvalidArg), -2);
    assert_eq(widen_err(abi.ErrorCode::Fault), -128);

    assert_eq(SmallErr::Min as i32, -128);
    assert_eq(SmallErr::AfterMin as i32, -127);
    assert_eq(SmallErr::NegOne as i32, -1);
    assert_eq(SmallErr::Zero as i32, 0);
    assert_eq(SmallErr::Max as i32, 127);
    assert_eq(widen_small(SmallErr::Min), -128);
    assert_eq(widen_small(SmallErr::NegOne), -1);

    // i64::MIN and auto-increment from i64::MIN
    assert_eq(BigErr::Min as i64, -9223372036854775808);
    assert_eq(BigErr::AfterMin as i64, -9223372036854775807);
    assert_eq(BigErr::NegOne as i64, -1);
    assert_eq(BigErr::Ok as i64, 0);

    // Equality/inequality and static init
    assert(STATIC_ERR == abi.ErrorCode::InvalidArg);
    assert(STATIC_ERR != abi.ErrorCode::Ok);
    assert(STATIC_ERR != abi.ErrorCode::InvalidOp);

    // Match dispatch (exhaustive and wildcard)
    assert_eq(classify_err(abi.ErrorCode::Ok), 100);
    assert_eq(classify_err(abi.ErrorCode::InvalidOp), -10);
    assert_eq(classify_err(abi.ErrorCode::InvalidArg), -20);
    assert_eq(classify_err(abi.ErrorCode::Fault), -30);
    assert_eq(classify_err_wild(abi.ErrorCode::Ok), 0);
    assert_eq(classify_err_wild(abi.ErrorCode::InvalidOp), 1);
    assert_eq(classify_err_wild(abi.ErrorCode::Fault), 9);

    let big_res: i32 = match BigErr::Min {
        BigErr::Min => -77,
        BigErr::AfterMin => -76,
        _ => 0,
    };
    assert_eq(big_res, -77);
}

@test
fn test_const_match_dispatch_and_ranges() {
    assert_eq(dispatch_op(0x0000), 0);
    assert_eq(dispatch_op(0x0100), 1);
    assert_eq(dispatch_op(0x0101), 2);
    // OP_MIN (0x10) hits `OP_MIN..=OP_MAX` (earlier arm), while 0x0005 hits `0x0001..=OP_MIN`
    assert_eq(dispatch_op(0x0010), 3);
    assert_eq(dispatch_op(0x0014), 3);
    assert_eq(dispatch_op(0x0001), 4);
    assert_eq(dispatch_op(0x000F), 4);
    // Large cross-module const range (64 values -> range check chain)
    assert_eq(dispatch_op(0x0200), 5);
    assert_eq(dispatch_op(0x0220), 5);
    assert_eq(dispatch_op(0x023F), 5);
    assert_eq(dispatch_op(0x0240), -1);

    // Signed negative const ranges (both large and small)
    assert_eq(classify_signed(-50), -100);
    assert_eq(classify_signed(-25), -100);
    assert_eq(classify_signed(-10), -100);
    assert_eq(classify_signed(-9), -10);
    assert_eq(classify_signed(-1), -10);
    assert_eq(classify_signed(0), 0);
    assert_eq(classify_signed(-51), 1);
    assert_eq(classify_signed(42), 1);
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
    let report = mantle::driver::test_file(&src, &opts)
        .expect("signed enum & const match QEMU tests failed");
    assert_eq!(report.passed, 2, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_match_large_range_partial_overlap_first_arm_wins_in_qemu() {
    let dir = temp_build_dir("match_overlap");
    let src = dir.join("main.mantle");
    fs::write(
        &src,
        r#"
fn classify_u32(x: u32) -> i32 {
    return match x {
        0..=100 => 1,
        95..=105 => 2,
        _ => 3,
    };
}

fn classify_i32(x: i32) -> i32 {
    return match x {
        -100..=0 => 1,
        -5..=5 => 2,
        _ => 3,
    };
}

fn classify_i8(x: i8) -> i32 {
    return match x {
        -100..=0 => 1,
        -5..=5 => 2,
        _ => 3,
    };
}

fn classify_i8_all_neg(x: i8) -> i32 {
    return match x {
        -100..=-10 => 1,
        -15..=-5 => 2,
        _ => 3,
    };
}

fn classify_isize(x: isize) -> i32 {
    return match x {
        -100..=0 => 1,
        -5..=5 => 2,
        _ => 3,
    };
}

fn classify_interleaved(x: u32) -> i32 {
    return match x {
        0..=5 => 1,
        0..=100 => 2,
        95..=105 => 3,
        _ => 4,
    };
}

@test
fn test_unsigned_partial_overlap_first_arm_wins() {
    assert_eq(classify_u32(0), 1);
    assert_eq(classify_u32(50), 1);
    assert_eq(classify_u32(94), 1);
    assert_eq(classify_u32(95), 1);
    assert_eq(classify_u32(98), 1);
    assert_eq(classify_u32(100), 1);
    assert_eq(classify_u32(101), 2);
    assert_eq(classify_u32(105), 2);
    assert_eq(classify_u32(106), 3);

    assert_eq(classify_interleaved(0), 1);
    assert_eq(classify_interleaved(5), 1);
    assert_eq(classify_interleaved(6), 2);
    assert_eq(classify_interleaved(95), 2);
    assert_eq(classify_interleaved(100), 2);
    assert_eq(classify_interleaved(101), 3);
    assert_eq(classify_interleaved(105), 3);
    assert_eq(classify_interleaved(106), 4);
}

@test
fn test_signed_partial_overlap_first_arm_wins() {
    assert_eq(classify_i32(-101), 3);
    assert_eq(classify_i32(-100), 1);
    assert_eq(classify_i32(-50), 1);
    assert_eq(classify_i32(-5), 1);
    assert_eq(classify_i32(-1), 1);
    assert_eq(classify_i32(0), 1);
    assert_eq(classify_i32(1), 2);
    assert_eq(classify_i32(5), 2);
    assert_eq(classify_i32(6), 3);

    assert_eq(classify_i8(-128), 3);
    assert_eq(classify_i8(-100), 1);
    assert_eq(classify_i8(-5), 1);
    assert_eq(classify_i8(0), 1);
    assert_eq(classify_i8(1), 2);
    assert_eq(classify_i8(5), 2);
    assert_eq(classify_i8(6), 3);
    assert_eq(classify_i8(127), 3);

    assert_eq(classify_i8_all_neg(-101), 3);
    assert_eq(classify_i8_all_neg(-100), 1);
    assert_eq(classify_i8_all_neg(-15), 1);
    assert_eq(classify_i8_all_neg(-10), 1);
    assert_eq(classify_i8_all_neg(-9), 2);
    assert_eq(classify_i8_all_neg(-5), 2);
    assert_eq(classify_i8_all_neg(-4), 3);

    assert_eq(classify_isize(-101), 3);
    assert_eq(classify_isize(-100), 1);
    assert_eq(classify_isize(-5), 1);
    assert_eq(classify_isize(0), 1);
    assert_eq(classify_isize(1), 2);
    assert_eq(classify_isize(5), 2);
    assert_eq(classify_isize(6), 3);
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
    let report = mantle::driver::test_file(&src, &opts)
        .expect("match range partial-overlap QEMU tests failed");
    assert_eq!(report.passed, 2, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_mir_field_method_calls_and_rvalue_field_chains() {
    let dir = temp_build_dir("mir_field_method_and_rvalue");
    let src = dir.join("field_methods.mantle");
    fs::write(
        &src,
        r#"
enum ErrorCode: u8 {
    Ok = 0,
    Denied = 1,
    Overflow = 2,
}

impl ErrorCode {
    fn is_ok(self) -> bool {
        return self == ErrorCode::Ok;
    }

    fn is_ok_ref(&self) -> bool {
        return *self == ErrorCode::Ok;
    }

    fn code_u32(self) -> u32 {
        return match self {
            ErrorCode::Ok => 0,
            ErrorCode::Denied => 1,
            ErrorCode::Overflow => 2,
        };
    }
}

enum Outcome {
    Empty,
    Ready(u32),
}

impl Outcome {
    fn unwrap_or(self, fallback: u32) -> u32 {
        return match self {
            Outcome::Empty => fallback,
            Outcome::Ready(v) => v,
        };
    }
}

@bitfield(u32)
struct Flags {
    enable: bit 0,
    level: bits 4..=7,
}

struct Inner {
    status: ErrorCode,
    val: u32,
}

impl Inner {
    fn sum_with(self, extra: u32) -> u32 {
        return self.val + extra + self.status.code_u32();
    }

    fn read_val(&self) -> u32 {
        return self.val;
    }

    fn bump(&mut self, delta: u32) {
        self.val +%= delta;
    }
}

struct DeriveResult {
    status: ErrorCode,
    inner: Inner,
    outcome: Outcome,
    label: []const u8,
}

struct Outer {
    inner: Inner,
    inner_ptr: *const Inner,
    arr: [Inner; 2],
    flags: Flags,
}

static STATIC_INNER: Inner = Inner {
    status: ErrorCode::Ok,
    val: 42,
};

fn make_res(ok: bool) -> DeriveResult {
    let st = if ok { ErrorCode::Ok } else { ErrorCode::Denied };
    let out = if ok { Outcome::Ready(99) } else { Outcome::Empty };
    return DeriveResult {
        status: st,
        inner: Inner { status: st, val: 15 },
        outcome: out,
        label: "mantle",
    };
}

fn make_outer(seed: u32) -> Outer {
    return Outer {
        inner: Inner { status: ErrorCode::Ok, val: seed },
        inner_ptr: &STATIC_INNER,
        arr: [
            Inner { status: ErrorCode::Denied, val: seed + 1 },
            Inner { status: ErrorCode::Ok, val: seed + 2 },
        ],
        flags: Flags { enable: true, level: 9 },
    };
}

fn pass_ptr(p: *const DeriveResult) -> *const DeriveResult {
    return p;
}

@test
fn test_field_method_calls_on_locals_and_pointers() {
    let mut res = make_res(true);
    let p: *const DeriveResult = &res;
    let mp: *DeriveResult = &mut res;

    assert(res.status.is_ok());
    assert(res.status.is_ok_ref());
    assert(p.status.is_ok());
    assert(p.status.is_ok_ref());
    assert((*p).status.is_ok());
    assert_eq(p.inner.read_val(), 15);
    assert_eq(res.inner.sum_with(5), 20);
    assert_eq(res.outcome.unwrap_or(0), 99);
    assert_eq(res.label.len, 6);

    res.inner.bump(10);
    assert_eq(res.inner.read_val(), 25);
    mp.inner.bump(7);
    assert_eq(p.inner.read_val(), 32);

    assert(pass_ptr(p).status.is_ok());
    assert(pass_ptr(p).status.is_ok_ref());
    assert_eq(pass_ptr(p).inner.read_val(), 32);
    let sub = pass_ptr(p).label[1..4];
    assert_eq(sub.len, 3);
    assert_eq(sub[0], 97);
    assert_eq(sub[1], 110);
    assert_eq(sub[2], 116);

    let bad = make_res(false);
    let bp: *const DeriveResult = &bad;
    assert(!bad.status.is_ok());
    assert(!bad.status.is_ok_ref());
    assert(!bp.status.is_ok());
    assert(!bp.status.is_ok_ref());
    assert_eq(bad.outcome.unwrap_or(7), 7);
}

@test
fn test_rvalue_field_access_and_chained_methods() {
    assert(make_res(true).status == ErrorCode::Ok);
    assert(make_res(false).status == ErrorCode::Denied);
    assert(make_res(true).status.is_ok());
    assert(!make_res(false).status.is_ok());
    assert_eq(make_res(true).outcome.unwrap_or(0), 99);
    assert_eq(make_res(false).outcome.unwrap_or(123), 123);
    assert_eq(make_res(true).label.len, 6);

    assert_eq(make_outer(100).inner.val, 100);
    assert(make_outer(100).inner.status.is_ok());
    assert_eq(make_outer(100).inner.sum_with(23), 123);
    assert(!make_outer(100).arr[0].status.is_ok());
    assert(make_outer(100).arr[1].status.is_ok());
    assert_eq(make_outer(100).arr[1].val, 102);

    let copied: Inner = make_outer(55).inner;
    assert_eq(copied.read_val(), 55);
    assert(copied.status.is_ok_ref());

    assert(make_outer(1).inner_ptr.status.is_ok());
    assert(make_outer(1).inner_ptr.status.is_ok_ref());
    assert_eq(make_outer(1).inner_ptr.read_val(), 42);
    assert(make_outer(1).flags.enable);
    assert_eq(make_outer(1).flags.level, 9);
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
    let report = mantle::driver::test_file(&src, &opts)
        .expect("MIR field method and rvalue QEMU tests failed");
    assert_eq!(report.passed, 2, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_exits_quietly_on_broken_pipe() {
    use std::process::{Command, Stdio};

    let bin = env!("CARGO_BIN_EXE_mantle");

    // Verify normal `--help` prints usage to stdout and succeeds.
    let help_out = Command::new(bin)
        .arg("--help")
        .output()
        .expect("failed to execute mantle --help");
    assert!(
        help_out.status.success(),
        "`mantle --help` failed: {}",
        String::from_utf8_lossy(&help_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&help_out.stdout).contains("USAGE:"),
        "expected USAGE on stdout:\n{}",
        String::from_utf8_lossy(&help_out.stdout)
    );

    let assert_broken_pipe_clean = |args: &[&str], expect_empty_stderr: bool| {
        let (reader, writer) = std::io::pipe().expect("failed to create OS pipe");
        // Close read end before spawn so the very first stdout write deterministically hits EPIPE.
        drop(reader);
        let child = Command::new(bin)
            .args(args)
            .stdout(Stdio::from(writer))
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn mantle binary");
        let out = child
            .wait_with_output()
            .expect("failed to wait for mantle binary");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "`mantle {}` failed on BrokenPipe with status {:?}, stderr:\n{stderr}",
            args.join(" "),
            out.status
        );
        assert!(
            !stderr.contains("panicked") && !stderr.contains("Broken pipe"),
            "`mantle {}` panicked on BrokenPipe, stderr:\n{stderr}",
            args.join(" ")
        );
        if expect_empty_stderr {
            assert!(
                stderr.is_empty(),
                "`mantle {}` printed unexpected stderr on BrokenPipe:\n{stderr}",
                args.join(" ")
            );
        }
    };

    assert_broken_pipe_clean(&["--help"], true);
    assert_broken_pipe_clean(&["--version"], true);

    // Prepare a small temp file for `size`, `size --json`, `check --emit-ll`, and `build --emit-ll`.
    let dir = temp_build_dir("cli_broken_pipe");
    let src = dir.join("app.mantle");
    fs::write(
        &src,
        r#"
@entry
fn kmain() -> ! {
    loop {}
}
"#,
    )
    .unwrap();
    let src_str = src.to_str().unwrap();

    assert_broken_pipe_clean(&["size", src_str], true);
    assert_broken_pipe_clean(&["size", "--json", src_str], true);
    assert_broken_pipe_clean(&["check", src_str, "--emit-ll"], true);
    assert_broken_pipe_clean(&["build", src_str, "--emit-ll"], false);

    // Failing `mantle test` must still exit 1 (not 0) when stdout hits BrokenPipe, without panicking.
    let failing_test_src = dir.join("failing_test.mantle");
    fs::write(
        &failing_test_src,
        r#"
@test
fn test_always_fails() {
    assert_eq(1, 2);
}
"#,
    )
    .unwrap();
    let (reader, writer) = std::io::pipe().expect("failed to create OS pipe");
    drop(reader);
    let child = Command::new(bin)
        .args(["test", failing_test_src.to_str().unwrap()])
        .stdout(Stdio::from(writer))
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn mantle test");
    let out = child
        .wait_with_output()
        .expect("failed to wait for mantle test");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(1),
        "expected exit code 1 for failing `mantle test` on BrokenPipe, got {:?}, stderr:\n{stderr}",
        out.status
    );
    assert!(
        !stderr.contains("panicked") && !stderr.contains("Broken pipe"),
        "failing `mantle test` panicked on BrokenPipe, stderr:\n{stderr}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_large_aggregate_sret_nrvo_and_aliasing_in_qemu() {
    let dir = temp_build_dir("e2e_large_agg_sret");
    let src_path = dir.join("agg_sret.mantle");
    let src = r#"
struct Node {
    kind: u8,
    split_dir: u8,
    flags: u16,
    parent: i32,
    left: i32,
    right: i32,
    window_id: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    ratio_num: u16,
    ratio_den: u16,
}

impl Node {
    fn empty() -> Node {
        return Node {
            kind: 1,
            split_dir: 2,
            flags: 3,
            parent: -1,
            left: -2,
            right: -3,
            window_id: 0,
            x: 10,
            y: 20,
            w: 800,
            h: 600,
            ratio_num: 1,
            ratio_den: 2,
        };
    }
}

struct Workspace {
    nodes: [Node; 32],
    root: i32,
    focused: i32,
    count: u32,
    active: bool,
}

impl Workspace {
    fn empty() -> Workspace {
        return Workspace {
            nodes: [Node::empty(); 32],
            root: -1,
            focused: -1,
            count: 0,
            active: false,
        };
    }
}

struct LayoutManager {
    workspaces: [Workspace; 9],
    current: u32,
    next_win: u32,
}

impl LayoutManager {
    fn new() -> LayoutManager {
        return LayoutManager {
            workspaces: [Workspace::empty(); 9],
            current: 0,
            next_win: 1,
        };
    }

    fn new_nrvo(cur: u32, seed_win: u32) -> LayoutManager {
        let mut lm = LayoutManager::new();
        lm.current = cur;
        lm.next_win = seed_win;
        lm.workspaces[cur as usize].active = true;
        lm.workspaces[cur as usize].nodes[17].window_id = seed_win + 100;
        return lm;
    }

    fn with_bumped(&self) -> LayoutManager {
        let mut out = LayoutManager::new();
        out.current = (self.current + 1) % 9;
        out.next_win = self.next_win + 10;
        out.workspaces[out.current as usize].nodes[0].window_id =
            self.workspaces[self.current as usize].nodes[17].window_id + 1;
        return out;
    }
}

struct BigPair {
    vals: [u64; 8],
    tag: u32,
}

impl BigPair {
    fn make(base: u64, tag: u32) -> BigPair {
        return BigPair {
            vals: [base, base + 1, base + 2, base + 3, base + 4, base + 5, base + 6, base + 7],
            tag: tag,
        };
    }

    fn checksum(&self) -> u64 {
        let mut s: u64 = self.tag as u64;
        for i in 0..8 {
            s += self.vals[i];
        }
        return s;
    }
}

@packed
struct PackedWrap {
    pad: u8,
    big: BigPair,
}

enum BigResult {
    Ok(BigPair),
    Err(u32),
}

fn try_big(ok: bool, seed: u64) -> BigResult {
    if ok {
        return BigResult::Ok(BigPair::make(seed, 5));
    }
    return BigResult::Err(99);
}

fn propagate_big(ok: bool, seed: u64) -> BigResult {
    let bp = try_big(ok, seed)?;
    return BigResult::Ok(BigPair::make(bp.vals[7], bp.tag + 1));
}

fn addr_taken_big(seed: u64) -> BigPair {
    return BigPair::make(seed, 42);
}

@test
fn test_large_nested_struct_sret_and_nrvo() {
    let lm = LayoutManager::new();
    assert_eq(lm.current, 0);
    assert_eq(lm.next_win, 1);
    assert_eq(lm.workspaces[0].root, -1);
    assert_eq(lm.workspaces[4].nodes[17].w, 800);
    assert_eq(lm.workspaces[4].nodes[17].h, 600);
    assert_eq(lm.workspaces[8].nodes[31].parent, -1);
    assert_eq(lm.workspaces[8].nodes[31].ratio_den, 2);

    let mut nrvo = LayoutManager::new_nrvo(3, 50);
    assert_eq(nrvo.current, 3);
    assert_eq(nrvo.next_win, 50);
    assert(nrvo.workspaces[3].active);
    assert(!nrvo.workspaces[2].active);
    assert_eq(nrvo.workspaces[3].nodes[17].window_id, 150);

    // Self-aliasing reassignment (`nrvo = nrvo.with_bumped()`) must not corrupt `self` while constructing result.
    nrvo = nrvo.with_bumped();
    assert_eq(nrvo.current, 4);
    assert_eq(nrvo.next_win, 60);
    assert_eq(nrvo.workspaces[4].nodes[0].window_id, 151);
}

@test
fn test_sret_if_match_try_packed_and_fn_ptr() {
    let picked = if true { BigPair::make(10, 1) } else { BigPair::make(0, 0) };
    assert_eq(picked.vals[0], 10);
    assert_eq(picked.vals[7], 17);
    assert_eq(picked.tag, 1);

    let ok_res = propagate_big(true, 100);
    let ok_sum: u64 = match ok_res {
        BigResult::Ok(bp) => bp.checksum(),
        BigResult::Err(_) => 0,
    };
    // bp.vals = [107..114], sum = 884, tag = 6 -> 890
    assert_eq(ok_sum, 890);

    let err_res = propagate_big(false, 100);
    let err_code: u32 = match err_res {
        BigResult::Ok(_) => 0,
        BigResult::Err(c) => c,
    };
    assert_eq(err_code, 99);

    let pw = PackedWrap { pad: 7, big: BigPair::make(20, 3) };
    assert_eq(pw.pad, 7);
    assert_eq(pw.big.vals[0], 20);
    assert_eq(pw.big.vals[7], 27);
    assert_eq(pw.big.tag, 3);

    // Address-taken function returning a large aggregate keeps indirect-call ABI compatibility.
    let fp: fn(u64) -> BigPair = addr_taken_big;
    let from_fp = fp(30);
    assert_eq(from_fp.vals[0], 30);
    assert_eq(from_fp.vals[7], 37);
    assert_eq(from_fp.tag, 42);
}
"#;
    fs::write(&src_path, src).unwrap();

    let opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("test_build"),
        ..CompileOptions::default()
    };
    let report =
        mantle::driver::test_file(&src_path, &opts).expect("QEMU test failed for large agg sret");
    assert_eq!(report.passed, 2, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);

    // Verify tiny `.stack_sizes`, compact `.text`, and zero banned runtime symbols on a standalone
    // binary across riscv64, x86_64, aarch64, and arm-cortex-m4.
    let bin_path = dir.join("agg_bin.mantle");
    let bin_src = format!(
        "{}\nmmio Uart @ 0x1000_0000 {{ thr: wo u8 @ 0x00, lsr: ro u8 @ 0x05 }}\n@entry fn kmain() -> ! {{\n    let lm = LayoutManager::new_nrvo(2, 7);\n    let i = (Uart.lsr as usize) & 7;\n    Uart.thr = (lm.workspaces[i].nodes[17].ratio_den as u8) +% (lm.next_win as u8);\n    loop {{}}\n}}\n",
        src.split("@test").next().unwrap()
    );
    fs::write(&bin_path, &bin_src).unwrap();

    for board in [
        BoardProfile::riscv64_qemu_virt(),
        BoardProfile::x86_64_freestanding(),
        BoardProfile::aarch64_qemu_virt(),
        BoardProfile::arm_cortex_m4(),
    ] {
        let b_name = board.name.clone();
        let b_opts = CompileOptions {
            board,
            opt: OptLevel::O2,
            build_dir: dir.join(format!("bin_{b_name}")),
            ..CompileOptions::default()
        };
        let built = build_file(&bin_path, &b_opts)
            .unwrap_or_else(|e| panic!("cross-target sret build failed for {b_name}: {e}"));
        let mantle::stack_audit::StackUsage::Bounded { max_bytes, .. } = built.audit.stack else {
            panic!("expected bounded stack usage on {b_name}");
        };
        assert!(
            max_bytes < 16_384,
            "expected compact stack (<16 KiB) for ~11.4 KiB struct on {b_name}, got {max_bytes} B"
        );
        assert!(
            built.audit.text_bytes < 4_096,
            "expected compact .text (<4 KiB) on {b_name}, got {} B",
            built.audit.text_bytes
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_rvalue_self_ref_method_calls_in_qemu() {
    let dir = temp_build_dir("e2e_rvalue_self_ref");
    let src_path = dir.join("rvalue_self.mantle");
    let src = r#"
struct Field {
    val: u64,
}

impl Field {
    fn as_u64(&self) -> u64 {
        return self.val;
    }

    fn scaled(&self, factor: u64) -> u64 {
        return self.val * factor;
    }
}

struct Record {
    base: u64,
}

impl Record {
    fn find(&self, key: []const u8) -> Field {
        return Field { val: self.base + key.len as u64 };
    }
}

struct Outer {
    seed: u64,
}

impl Outer {
    fn inner(&self) -> Field {
        return Field { val: self.seed + 5 };
    }
}

struct BigData {
    words: [u64; 8],
}

impl BigData {
    fn make(start: u64) -> BigData {
        return BigData {
            words: [start, start + 1, start + 2, start + 3, start + 4, start + 5, start + 6, start + 7],
        };
    }

    fn sum(&self) -> u64 {
        let mut s: u64 = 0;
        for i in 0..8 {
            s += self.words[i];
        }
        return s;
    }
}

@packed
struct PackedHolder {
    pad: u8,
    f: Field,
}

enum Code: u8 {
    Ok = 0,
    Fail = 1,
}

impl Code {
    fn is_ok_ref(&self) -> bool {
        return *self == Code::Ok;
    }
}

fn make_outer(seed: u64) -> Outer {
    return Outer { seed: seed };
}

fn make_arr() -> [Field; 3] {
    return [Field { val: 10 }, Field { val: 20 }, Field { val: 30 }];
}

fn make_packed(v: u64) -> PackedHolder {
    return PackedHolder { pad: 1, f: Field { val: v } };
}

@test
fn test_rvalue_self_ref_chains_in_qemu() {
    let rr = Record { base: 100 };
    assert_eq(rr.find("alpha").as_u64(), 105);
    assert_eq(rr.find("xy").scaled(4), 408);
    assert_eq(make_outer(10).inner().scaled(3), 45);
    assert_eq((Field { val: 42 }).as_u64(), 42);
    assert(Code::Ok.is_ok_ref());
    assert(!Code::Fail.is_ok_ref());
    assert_eq(make_arr()[2].as_u64(), 30);
    assert_eq((if true { Field { val: 11 } } else { Field { val: 99 } }).as_u64(), 11);

    // Large sret temporary rvalue directly feeding `&self`.
    assert_eq(BigData::make(10).sum(), 108);

    // Packed rvalue field feeding `&self` (copied to aligned temp slot safely).
    assert_eq(make_packed(777).f.as_u64(), 777);
}
"#;
    fs::write(&src_path, src).unwrap();

    let opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("test_build"),
        ..CompileOptions::default()
    };
    let report =
        mantle::driver::test_file(&src_path, &opts).expect("QEMU test failed for rvalue &self");
    assert_eq!(report.passed, 1, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_linear_handles_frames_guards_defer_and_try_in_qemu() {
    let dir = temp_build_dir("linear_handles_qemu");
    let src_path = dir.join("linear_handles.mantle");
    let src = r#"
static LIVE_FRAMES: AtomicUsize = 0;
static LOCK_STATE: AtomicBool = false;
static mut SHARED_COUNTER: u64 = 0;

@linear
@transparent
pub struct PhysFrame {
    paddr: usize,
}

impl PhysFrame {
    pub fn alloc(paddr: usize) -> Self {
        let _ = LIVE_FRAMES.add(1, Order::AcqRel);
        return PhysFrame { paddr: paddr };
    }

    pub fn paddr(&self) -> usize {
        return self.paddr;
    }

    pub fn remap(self, delta: usize) -> Self {
        let PhysFrame { paddr } = self;
        return PhysFrame { paddr: paddr + delta };
    }

    pub fn free(self) -> usize {
        let PhysFrame { paddr } = self;
        let _ = LIVE_FRAMES.sub(1, Order::AcqRel);
        return paddr;
    }
}

@linear
pub struct SpinLockGuard<T> {
    lock: *const AtomicBool,
    data: *T,
}

impl<T> SpinLockGuard<T> {
    pub fn acquire(lock: *const AtomicBool, data: *T) -> Self {
        while !lock.cas(false, true, Order::Acquire, Order::Relaxed) {
            cpu_relax();
        }
        return SpinLockGuard { lock: lock, data: data };
    }

    pub fn read(&self) -> T {
        return *self.data;
    }

    pub fn write(&mut self, val: T) {
        *self.data = val;
    }

    pub fn unlock(self) {
        let SpinLockGuard { lock, data: _ } = self;
        lock.store(false, Order::Release);
    }
}

@linear
struct DmaBuf {
    frame: PhysFrame,
    len: usize,
}

enum Option<T> {
    None,
    Some(T),
}

impl<T> Option<T> {
    fn is_some(&self) -> bool {
        return match *self {
            Option::Some(_) => true,
            Option::None => false,
        };
    }
}

enum Result<T, E> {
    Ok(T),
    Err(E),
}

fn try_alloc_frame(ok: bool, addr: usize) -> Result<PhysFrame, u32> {
    if ok {
        return Result::Ok(PhysFrame::alloc(addr));
    }
    return Result::Err(42);
}

fn update_under_guard(should_fail: bool, delta: u64) -> Result<u64, u32> {
    let mut guard = SpinLockGuard::acquire(&LOCK_STATE, &mut SHARED_COUNTER);
    defer guard.unlock();
    let frame = try_alloc_frame(!should_fail, 0x8000_1000)?;
    defer {
        let _ = frame.free();
    }
    let cur = guard.read();
    guard.write(cur + delta + (frame.paddr() as u64 & 0xfff));
    return Result::Ok(guard.read());
}

@test
fn test_linear_handles_zero_leak_execution() {
    assert_eq(LIVE_FRAMES.load(Order::Acquire), 0);
    assert(!LOCK_STATE.load(Order::Acquire));

    // 1. Success path: acquires guard + frame, mutates via `&mut self` after `defer`, releases both.
    let r1 = update_under_guard(false, 10);
    let v1: u64 = match r1 {
        Result::Ok(v) => v,
        Result::Err(_) => 0,
    };
    assert_eq(v1, 10);
    assert_eq(LIVE_FRAMES.load(Order::Acquire), 0);
    assert(!LOCK_STATE.load(Order::Acquire));

    // 2. Error path via `?`: guard MUST be unlocked by `defer`, zero frames leaked.
    let r2 = update_under_guard(true, 99);
    let err_code: u32 = match r2 {
        Result::Ok(_) => 0,
        Result::Err(e) => e,
    };
    assert_eq(err_code, 42);
    assert_eq(LIVE_FRAMES.load(Order::Acquire), 0);
    assert(!LOCK_STATE.load(Order::Acquire));

    // 3. Nested linear struct, `Option<PhysFrame>`, loop re-init, and `loop` break consumption.
    let mut buf = DmaBuf {
        frame: PhysFrame::alloc(0x1000),
        len: 512,
    };
    buf.len = 1024;
    let DmaBuf { frame: mut f, len } = buf;
    assert_eq(len, 1024);
    let mut i: usize = 0;
    while i < 3 {
        f = f.remap(0x1000);
        i += 1;
    }
    let opt: Option<PhysFrame> = Option::Some(f);
    assert(opt.is_some());
    let freed_addr: usize = match opt {
        Option::Some(fr) => fr.free(),
        Option::None => 0,
    };
    assert_eq(freed_addr, 0x4000);
    assert_eq(LIVE_FRAMES.load(Order::Acquire), 0);
}
"#;
    fs::write(&src_path, src).unwrap();

    let opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("test_build"),
        ..CompileOptions::default()
    };
    let report =
        mantle::driver::test_file(&src_path, &opts).expect("QEMU test failed for @linear handles");
    assert_eq!(report.passed, 1, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_qemu_custom_static_effects_zero_overhead() {
    let dir =
        std::env::temp_dir().join(format!("mantle_e2e_custom_effects_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let src_path = dir.join("custom_effects_test.mantle");

    let src = r#"
static SCHED_LOCK: AtomicBool = false;
static RUN_SUM: AtomicU64 = 0;
static RING0_WRITES: AtomicU64 = 0;

@linear
struct SchedGuard {
    lock: *const AtomicBool,
}

impl SchedGuard {
    fn acquire(lock: *const AtomicBool) -> Self {
        while !lock.cas(false, true, Order::Acquire, Order::Relaxed) {
            cpu_relax();
        }
        return SchedGuard { lock: lock };
    }

    fn release(self) {
        let SchedGuard { lock } = self;
        lock.store(false, Order::Release);
    }
}

@effect(blocking)
fn simulate_sleep(ticks: u64) -> u64 {
    return ticks * 2;
}

@requires(ring0)
@forbid(blocking)
fn privileged_write_csr(val: u64) {
    let _ = RING0_WRITES.add(val, Order::AcqRel);
}

@requires(sched_lock)
@forbid(blocking)
fn enqueue_task(weight: u64) -> u64 {
    return RUN_SUM.add(weight, Order::AcqRel) + weight;
}

// Generic lock-guard helper establishing `sched_lock` and forbidding `blocking`
@provides(sched_lock)
@forbid(blocking)
fn with_sched_lock<R>(cb: @requires(sched_lock) @forbid(blocking) fn() -> R) -> R {
    let g = SchedGuard::acquire(&SCHED_LOCK);
    defer g.release();
    return cb();
}

@requires(sched_lock)
@forbid(blocking)
fn bump_batch() -> u64 {
    let _ = enqueue_task(10);
    return enqueue_task(15);
}

// Unannotated generic forwarding wrapper inferring `@requires` & `@forbid` per instantiation
fn run_op<F>(cb: F, arg: u64) -> u64 {
    return cb(arg);
}

@test
@provides(ring0)
fn test_custom_effects_kernel_workflow() {
    assert(!SCHED_LOCK.load(Order::Acquire));

    // 1. Generic lock-guard discharge via @provides(sched_lock)
    let sum1 = with_sched_lock(bump_batch);
    assert_eq(sum1, 25);
    assert(!SCHED_LOCK.load(Order::Acquire));

    // 2. Scoped @provides(sched_lock) @forbid(blocking) block with linear guard + defer
    let mut sum2: u64 = 0;
    @provides(sched_lock) @forbid(blocking) {
        let g = SchedGuard::acquire(&SCHED_LOCK);
        defer g.release();
        let locked_fp: @requires(sched_lock) @forbid(blocking) fn(u64) -> u64 = enqueue_task;
        sum2 = run_op(locked_fp, 17);
        privileged_write_csr(sum2);
    }
    assert_eq(sum2, 42);
    assert_eq(RUN_SUM.load(Order::Acquire), 42);
    assert_eq(RING0_WRITES.load(Order::Acquire), 42);
    assert(!SCHED_LOCK.load(Order::Acquire));

    // 3. Blocking helper allowed outside @forbid(blocking)
    let slept = simulate_sleep(21);
    assert_eq(slept, 42);
}
"#;
    fs::write(&src_path, src).unwrap();

    let opts = CompileOptions {
        board: BoardProfile::riscv64_qemu_virt(),
        opt: OptLevel::O2,
        build_dir: dir.join("test_build"),
        ..CompileOptions::default()
    };
    let report = mantle::driver::test_file(&src_path, &opts)
        .expect("QEMU test failed for user-defined custom static effects");
    assert_eq!(report.passed, 1, "stdout:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "stdout:\n{}", report.raw_stdout);

    // Zero-overhead ELF + .stack_sizes verification: identical .text size and max stack usage
    let plain_path = dir.join("plain.mantle");
    let eff_path = dir.join("annotated.mantle");
    fs::write(
        &plain_path,
        r#"
static COUNT: AtomicU64 = 0;
fn bump(n: u64) -> u64 { return COUNT.add(n, Order::AcqRel); }
@entry
fn kmain() -> ! {
    let _ = bump(1);
    loop { cpu_wait(); }
}
"#,
    )
    .unwrap();
    fs::write(
        &eff_path,
        r#"
static COUNT: AtomicU64 = 0;
@requires(sched_lock, ring0)
@forbid(blocking)
fn bump(n: u64) -> u64 { return COUNT.add(n, Order::AcqRel); }
@entry
@provides(ring0)
@forbid(blocking)
fn kmain() -> ! {
    @provides(sched_lock) {
        let _ = bump(1);
    }
    loop { cpu_wait(); }
}
"#,
    )
    .unwrap();
    let plain_built = build_file(
        &plain_path,
        &CompileOptions {
            board: BoardProfile::riscv64_qemu_virt(),
            opt: OptLevel::O2,
            build_dir: dir.join("plain_build"),
            ..CompileOptions::default()
        },
    )
    .expect("plain build failed");
    let eff_built = build_file(
        &eff_path,
        &CompileOptions {
            board: BoardProfile::riscv64_qemu_virt(),
            opt: OptLevel::O2,
            build_dir: dir.join("eff_build"),
            ..CompileOptions::default()
        },
    )
    .expect("annotated build failed");
    assert_eq!(
        plain_built.audit.text_bytes, eff_built.audit.text_bytes,
        "custom static effects must add zero .text bytes"
    );
    match (&plain_built.audit.stack, &eff_built.audit.stack) {
        (
            mantle::stack_audit::StackUsage::Bounded { max_bytes: a, .. },
            mantle::stack_audit::StackUsage::Bounded { max_bytes: b, .. },
        ) => {
            assert_eq!(a, b, "custom static effects must add zero stack bytes");
        }
        other => panic!("expected bounded stacks, got {other:?}"),
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_cli_test_override_board_swap_cli_precedence_and_cache_isolation() {
    use std::process::Command;

    let bin = env!("CARGO_BIN_EXE_mantle");
    let dir = temp_build_dir("e2e_test_override");
    let abi_dir = dir.join("abi");
    let kit_dir = dir.join("testkit");
    let pkg_dir = dir.join("user/netd");
    fs::create_dir_all(&abi_dir).unwrap();
    fs::create_dir_all(&kit_dir).unwrap();
    fs::create_dir_all(pkg_dir.join("tests")).unwrap();

    // Shared ABI package + test-only helper package
    fs::write(
        abi_dir.join("abi.mantle"),
        "pub const PORT_BASE: u32 = 8080;\npub fn add_port(off: u32) -> u32 { return PORT_BASE + off; }\n",
    )
    .unwrap();
    fs::write(
        kit_dir.join("kit.mantle"),
        "pub fn double(x: u32) -> u32 { return x * 2; }\n",
    )
    .unwrap();

    // Custom Ring-3-like linker script for x86_64-freestanding at 0x0040_0000
    fs::write(
        dir.join("user/link.ld"),
        r#"OUTPUT_ARCH(i386:x86-64)
ENTRY(__mantle_reset)
MEMORY {
    RAM (rwx) : ORIGIN = 0x00400000, LENGTH = 4M
}
SECTIONS {
    .text : { *(.text.reset) *(.text .text.*) } > RAM
    .rodata : { *(.rodata .rodata.*) } > RAM
    .data : { *(.data .data.*) } > RAM
    .bss (NOLOAD) : {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        __bss_end = .;
    } > RAM
    . = ALIGN(16);
    .stack (NOLOAD) : {
        __stack_bottom = .;
        . += 0x10000;
        __stack_top = .;
    } > RAM
    /DISCARD/ : { *(.comment) *(.note*) *(.eh_frame*) }
}
"#,
    )
    .unwrap();

    fs::write(
        pkg_dir.join("main.mantle"),
        r#"import abi from "abi/abi.mantle";

static mut LAST: u32 = 0;

@entry
fn kmain() -> ! {
    LAST = abi.add_port(1);
    loop {
        cpu_wait();
    }
}
"#,
    )
    .unwrap();

    fs::write(
        pkg_dir.join("tests/tests.mantle"),
        r#"import abi from "abi/abi.mantle";
import kit from "testkit/kit.mantle";

@test
fn test_abi_port() {
    assert_eq(abi.add_port(20), 8100);
}

@test
fn test_kit_double() {
    assert_eq(kit.double(21), 42);
}
"#,
    )
    .unwrap();

    fs::write(
        pkg_dir.join("mantle.toml"),
        r#"[package]
name = "rix-netd"
entry = "main.mantle"

[target]
board = "x86_64-freestanding"
opt = "2"

[memory]
ram = { origin = 0x0040_0000, length = "4M" }
stack = "64K"
linker_script = "../link.ld"

[dependencies]
abi = { path = "../../abi" }

[test]
entry = "tests/tests.mantle"
board = "x86_64-pvh"
ram = { origin = 0x0010_0000, length = "64M" }
stack = "64K"

[test.dependencies]
testkit = { path = "../../testkit" }
"#,
    )
    .unwrap();

    let pkg_str = pkg_dir.to_str().unwrap();

    // 1. `mantle build <pkg>` ignores `[test]` and links main.mantle at 0x0040_0000 with ../link.ld
    let build_out = Command::new(bin)
        .args(["build", pkg_str])
        .output()
        .expect("run mantle build");
    let build_stderr = String::from_utf8_lossy(&build_out.stderr);
    assert!(
        build_out.status.success(),
        "mantle build failed:\n{build_stderr}"
    );
    assert!(
        build_stderr.contains("entry 0x004000"),
        "expected custom linker script entry in 0x0040_0000 region, got:\n{build_stderr}"
    );
    let main_elf = pkg_dir.join(".mantle/build/main.elf");
    let main_elf_bytes_before = fs::read(&main_elf).expect("main.elf exists");

    // 2. `mantle check <pkg>` and `mantle size <pkg>` ignore `[test]`
    let check_out = Command::new(bin)
        .args(["check", pkg_str])
        .output()
        .expect("run mantle check");
    assert!(
        check_out.status.success(),
        "mantle check failed:\n{}",
        String::from_utf8_lossy(&check_out.stderr)
    );
    let size_out = Command::new(bin)
        .args(["size", "--json", pkg_str])
        .output()
        .expect("run mantle size");
    assert!(size_out.status.success());
    let size_stdout = String::from_utf8_lossy(&size_out.stdout);
    assert!(
        size_stdout.contains("\"board\": \"x86_64-freestanding\""),
        "mantle size should use base board, got:\n{size_stdout}"
    );

    // 3. `mantle test <pkg>` uses `[test]` (x86_64-pvh in QEMU, drops ../link.ld, uses tests/tests.mantle + testkit)
    let test_out = Command::new(bin)
        .args(["test", pkg_str])
        .output()
        .expect("run mantle test");
    let test_stdout = String::from_utf8_lossy(&test_out.stdout);
    let test_stderr = String::from_utf8_lossy(&test_out.stderr);
    assert!(
        test_out.status.success(),
        "mantle test with [test] override failed:\nstdout:\n{test_stdout}\nstderr:\n{test_stderr}"
    );
    assert!(
        test_stdout.contains("test test_abi_port ... ok")
            && test_stdout.contains("test test_kit_double ... ok")
            && test_stdout.contains("2 passed; 0 failed"),
        "unexpected test output:\n{test_stdout}"
    );

    // 4. Cache & artifact isolation: main.elf untouched, test artifacts under .mantle/build/test/
    let main_elf_bytes_after = fs::read(&main_elf).expect("main.elf still exists");
    assert_eq!(
        main_elf_bytes_before, main_elf_bytes_after,
        "mantle test must not clobber .mantle/build/main.elf"
    );
    assert!(
        pkg_dir.join(".mantle/build/test/tests_test.elf").is_file(),
        "expected isolated test ELF under .mantle/build/test/"
    );

    // 5. CLI precedence over `[test]`: --host, --board, --opt, --filter
    let host_out = Command::new(bin)
        .args(["test", "--host", pkg_str, "--filter", "kit_double"])
        .output()
        .expect("run mantle test --host");
    let host_stdout = String::from_utf8_lossy(&host_out.stdout);
    assert!(
        host_out.status.success(),
        "mantle test --host failed:\nstdout:\n{host_stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&host_out.stderr)
    );
    assert!(
        host_stdout.contains("running 1 tests")
            && host_stdout.contains("test test_kit_double ... ok"),
        "unexpected --host --filter output:\n{host_stdout}"
    );

    let rv_out = Command::new(bin)
        .args([
            "test",
            pkg_str,
            "--board",
            "riscv64-qemu-virt",
            "--opt",
            "0",
        ])
        .output()
        .expect("run mantle test --board riscv64-qemu-virt");
    let rv_stdout = String::from_utf8_lossy(&rv_out.stdout);
    assert!(
        rv_out.status.success(),
        "mantle test --board override failed:\nstdout:\n{rv_stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&rv_out.stderr)
    );
    assert!(
        rv_stdout.contains("2 passed; 0 failed"),
        "unexpected riscv64 override output:\n{rv_stdout}"
    );

    // 6. Portable POSIX-relative mantle.lock
    let lock = fs::read_to_string(pkg_dir.join("mantle.lock")).expect("mantle.lock exists");
    assert!(lock.contains("source = \"path:../../abi\""));
    assert!(lock.contains("source = \"path:../../testkit\""));
    assert!(!lock.contains(dir.to_str().unwrap()));

    // 7. CLI `--board` swap clears inherited `linker_script` and `extra_objects` even without `[test]`
    let cli_swap_dir = dir.join("cli_swap");
    fs::create_dir_all(&cli_swap_dir).unwrap();
    fs::write(
        cli_swap_dir.join("main.mantle"),
        "@test\nfn test_cli_swap() { assert_eq(3 + 4, 7); }\n@entry\nfn kmain() -> ! { loop { cpu_wait(); } }\n",
    )
    .unwrap();
    fs::write(
        cli_swap_dir.join("mantle.toml"),
        r#"[package]
name = "cli-swap"
entry = "main.mantle"

[target]
board = "x86_64-freestanding"

[memory]
linker_script = "../user/link.ld"

[build]
extra_objects = ["nonexistent_x86_only.o"]
"#,
    )
    .unwrap();
    let swap_out = Command::new(bin)
        .args([
            "test",
            cli_swap_dir.to_str().unwrap(),
            "--board",
            "riscv64-qemu-virt",
        ])
        .output()
        .expect("run mantle test --board swap");
    assert!(
        swap_out.status.success(),
        "CLI --board swap should clear inherited linker_script/extra_objects:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&swap_out.stdout),
        String::from_utf8_lossy(&swap_out.stderr)
    );

    // 8. Broken `[test.dependencies]` does not break `check`/`build`, but fails `mantle test`
    let broken_td_dir = dir.join("broken_test_dep");
    fs::create_dir_all(&broken_td_dir).unwrap();
    fs::write(
        broken_td_dir.join("main.mantle"),
        "@entry\nfn kmain() -> ! { loop { cpu_wait(); } }\n",
    )
    .unwrap();
    fs::write(
        broken_td_dir.join("mantle.toml"),
        r#"[package]
name = "broken-td"
entry = "main.mantle"

[target]
board = "riscv64-qemu-virt"

[test.dependencies]
missing_dep = { path = "../does_not_exist" }
"#,
    )
    .unwrap();
    let btd_str = broken_td_dir.to_str().unwrap();
    assert!(
        Command::new(bin)
            .args(["check", btd_str])
            .output()
            .unwrap()
            .status
            .success(),
        "mantle check must ignore broken [test.dependencies]"
    );
    assert!(
        Command::new(bin)
            .args(["build", btd_str])
            .output()
            .unwrap()
            .status
            .success(),
        "mantle build must ignore broken [test.dependencies]"
    );
    let btd_test = Command::new(bin).args(["test", btd_str]).output().unwrap();
    assert_eq!(btd_test.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&btd_test.stderr).contains("missing_dep"),
        "expected missing_dep error on stderr, got:\n{}",
        String::from_utf8_lossy(&btd_test.stderr)
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_cli_workspace_parallel_check_build_test_size_clean_and_broken_pipe() {
    use std::process::{Command, Stdio};

    let bin = env!("CARGO_BIN_EXE_mantle");
    let dir = temp_build_dir("e2e_workspace");

    // Member 1: abi (library-only, NO @test functions)
    let abi_dir = dir.join("abi");
    fs::create_dir_all(&abi_dir).unwrap();
    fs::write(
        abi_dir.join("mantle.toml"),
        "[package]\nname = \"rix-abi\"\nentry = \"lib.mantle\"\n[target]\nboard = \"riscv64-qemu-virt\"\n",
    )
    .unwrap();
    fs::write(
        abi_dir.join("types.mantle"),
        "pub fn inc(x: u32) -> u32 { return x + 1; }\n",
    )
    .unwrap();
    fs::write(
        abi_dir.join("lib.mantle"),
        "import types from \"types.mantle\";\n@entry\nfn kmain() -> ! { let _ = types.inc(1); loop { cpu_wait(); } }\n",
    )
    .unwrap();

    // Member 2: kernel (has @test directly)
    let kern_dir = dir.join("kernel");
    fs::create_dir_all(&kern_dir).unwrap();
    fs::write(
        kern_dir.join("mantle.toml"),
        "[package]\nname = \"rix-kernel\"\nentry = \"main.mantle\"\n[target]\nboard = \"riscv64-qemu-virt\"\n[dependencies]\nabi = { path = \"../abi\" }\n",
    )
    .unwrap();
    fs::write(
        kern_dir.join("main.mantle"),
        "import abi from \"abi/types.mantle\";\n@test\nfn test_kern_inc() { assert_eq(abi.inc(9), 10); }\n@entry\nfn kmain() -> ! { loop { cpu_wait(); } }\n",
    )
    .unwrap();

    // Member 3: user/netd (x86_64-freestanding with [test] override on x86_64-pvh)
    let netd_dir = dir.join("user/netd");
    fs::create_dir_all(netd_dir.join("tests")).unwrap();
    fs::write(
        netd_dir.join("mantle.toml"),
        r#"[package]
name = "rix-netd"
entry = "main.mantle"

[target]
board = "x86_64-freestanding"

[dependencies]
abi = { path = "../../abi" }

[test]
entry = "tests/tests.mantle"
board = "x86_64-pvh"
"#,
    )
    .unwrap();
    fs::write(
        netd_dir.join("main.mantle"),
        "import abi from \"abi/types.mantle\";\n@entry\nfn kmain() -> ! { let _ = abi.inc(2); loop { cpu_wait(); } }\n",
    )
    .unwrap();
    fs::write(
        netd_dir.join("tests/tests.mantle"),
        "import abi from \"abi/types.mantle\";\n@test\nfn test_netd_inc() { assert_eq(abi.inc(41), 42); }\n",
    )
    .unwrap();

    // Member 4: user/calc (discovered via trailing glob `user/*`)
    let calc_dir = dir.join("user/calc");
    fs::create_dir_all(&calc_dir).unwrap();
    fs::write(
        calc_dir.join("mantle.toml"),
        "[package]\nname = \"rix-calc\"\nentry = \"main.mantle\"\n[target]\nboard = \"riscv64-qemu-virt\"\n",
    )
    .unwrap();
    fs::write(
        calc_dir.join("main.mantle"),
        "@test\nfn test_calc_mul() { assert_eq(6 * 7, 42); }\n@entry\nfn kmain() -> ! { loop { cpu_wait(); } }\n",
    )
    .unwrap();

    // Root workspace manifest
    fs::write(
        dir.join("mantle.toml"),
        r#"[workspace]
members = [
    "abi",
    "kernel",
    "user/*",
]
"#,
    )
    .unwrap();

    let ws_str = dir.to_str().unwrap();

    // 1. Parallel `mantle check` with `-j 2`: deterministic member order
    let check_out = Command::new(bin)
        .args(["check", ws_str, "-j", "2"])
        .output()
        .expect("workspace check");
    let check_err = String::from_utf8_lossy(&check_out.stderr);
    assert!(
        check_out.status.success(),
        "workspace check failed:\n{check_err}"
    );
    let p_abi = check_err.find("ok: rix-abi (abi)").expect("abi line");
    let p_kern = check_err
        .find("ok: rix-kernel (kernel)")
        .expect("kernel line");
    let p_calc = check_err
        .find("ok: rix-calc (user/calc)")
        .expect("calc line");
    let p_netd = check_err
        .find("ok: rix-netd (user/netd)")
        .expect("netd line");
    assert!(
        p_abi < p_kern && p_kern < p_calc && p_calc < p_netd,
        "non-deterministic order:\n{check_err}"
    );
    assert!(check_err.contains("workspace check: 4 ok, 0 failed (4 members)"));

    // 2. Parallel `mantle build` with `--jobs 2`
    let build_out = Command::new(bin)
        .args(["build", ws_str, "--jobs", "2"])
        .output()
        .expect("workspace build");
    let build_err = String::from_utf8_lossy(&build_out.stderr);
    assert!(
        build_out.status.success(),
        "workspace build failed:\n{build_err}"
    );
    assert!(build_err.contains("workspace build: 4 ok, 0 failed (4 members)"));
    assert!(abi_dir.join(".mantle/build/lib.elf").is_file());
    assert!(netd_dir.join(".mantle/build/main.elf").is_file());

    // 3. Parallel `mantle test` with `-j 2`: skips `rix-abi` cleanly, runs QEMU tests including `[test]` override on `rix-netd`
    let test_out = Command::new(bin)
        .args(["test", ws_str, "-j", "2"])
        .output()
        .expect("workspace test");
    let test_stdout = String::from_utf8_lossy(&test_out.stdout);
    let test_stderr = String::from_utf8_lossy(&test_out.stderr);
    assert!(
        test_out.status.success(),
        "workspace test failed:\nstdout:\n{test_stdout}\nstderr:\n{test_stderr}"
    );
    assert!(test_stdout.contains("=== rix-abi (abi) — skipped (no @test functions) ==="));
    assert!(test_stdout.contains("test test_kern_inc ... ok"));
    assert!(test_stdout.contains("test test_calc_mul ... ok"));
    assert!(test_stdout.contains("test test_netd_inc ... ok"));
    assert!(
        test_stdout
            .contains("workspace test result: ok. 3 passed; 0 failed; 1 skipped (4 members)")
    );

    // 4. Workspace `mantle test --filter` + `--host`
    let flt_out = Command::new(bin)
        .args(["test", "--host", ws_str, "--filter", "netd_inc", "-j2"])
        .output()
        .expect("workspace test --host --filter");
    let flt_stdout = String::from_utf8_lossy(&flt_out.stdout);
    assert!(
        flt_out.status.success(),
        "workspace test --host --filter failed:\nstdout:\n{flt_stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&flt_out.stderr)
    );
    assert!(flt_stdout.contains("test test_netd_inc ... ok"));
    assert!(
        flt_stdout.contains("workspace test result: ok. 1 passed; 0 failed; 3 skipped (4 members)")
    );

    // Unmatched `--filter` across whole workspace must exit non-zero
    let miss_out = Command::new(bin)
        .args(["test", ws_str, "--filter", "definitely_missing_test"])
        .output()
        .expect("workspace test unmatched filter");
    assert_eq!(miss_out.status.code(), Some(1));

    // Reject `-o` with multi-member `test --host` (prevents shared binary race)
    let race_out = Command::new(bin)
        .args([
            "test",
            "--host",
            ws_str,
            "-o",
            dir.join("shared_host_bin").to_str().unwrap(),
        ])
        .output()
        .expect("workspace test --host -o");
    assert_eq!(race_out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&race_out.stderr).contains("'-o' cannot be used"),
        "unexpected stderr:\n{}",
        String::from_utf8_lossy(&race_out.stderr)
    );

    // Workspace `size --emit-ll` serializes output cleanly even with `-j 2`
    let size_ll_out = Command::new(bin)
        .args(["size", ws_str, "--emit-ll", "-j", "2"])
        .output()
        .expect("workspace size --emit-ll");
    assert!(
        size_ll_out.status.success(),
        "workspace size --emit-ll failed:\n{}",
        String::from_utf8_lossy(&size_ll_out.stderr)
    );

    // 5. Workspace `mantle size --json -j 2`: valid JSON with all 4 members in order
    let size_out = Command::new(bin)
        .args(["size", "--json", ws_str, "-j", "2"])
        .output()
        .expect("workspace size --json");
    let size_stdout = String::from_utf8_lossy(&size_out.stdout);
    assert!(
        size_out.status.success(),
        "workspace size --json failed:\n{}",
        String::from_utf8_lossy(&size_out.stderr)
    );
    assert!(size_stdout.trim_start().starts_with('{') && size_stdout.trim_end().ends_with('}'));
    assert!(size_stdout.contains("\"members\": ["));
    assert!(size_stdout.contains("\"name\": \"rix-abi\""));
    assert!(size_stdout.contains("\"name\": \"rix-netd\""));
    assert!(size_stdout.contains("\"path\": \"user/netd\""));
    assert!(size_stdout.contains("\"board\": \"x86_64-freestanding\""));
    // Validate JSON strictly with python3 if available on PATH
    if let Ok(py) = Command::new("python3")
        .args([
            "-c",
            "import json, sys; d = json.load(sys.stdin); assert [m['name'] for m in d['members']] == ['rix-abi', 'rix-kernel', 'rix-calc', 'rix-netd']; assert all('text_bytes' in m['size'] for m in d['members'])",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        use std::io::Write;
        let mut child = py;
        child.stdin.take().unwrap().write_all(size_stdout.as_bytes()).unwrap();
        let py_out = child.wait_with_output().unwrap();
        assert!(
            py_out.status.success(),
            "workspace size --json produced invalid JSON:\n{size_stdout}\npython3 stderr:\n{}",
            String::from_utf8_lossy(&py_out.stderr)
        );
    }

    // 6. `--workspace` and `-p` / `--member` from inside a member directory
    let from_member_ws = Command::new(bin)
        .current_dir(&netd_dir)
        .args(["check", "--workspace", "-j", "2"])
        .output()
        .expect("check --workspace from member");
    assert!(
        from_member_ws.status.success(),
        "check --workspace from member failed:\n{}",
        String::from_utf8_lossy(&from_member_ws.stderr)
    );
    assert!(
        String::from_utf8_lossy(&from_member_ws.stderr)
            .contains("workspace check: 4 ok, 0 failed (4 members)")
    );

    let single_member = Command::new(bin)
        .current_dir(&netd_dir)
        .args(["test", "-p", "rix-calc", "--host"])
        .output()
        .expect("test -p from sibling member");
    let single_stdout = String::from_utf8_lossy(&single_member.stdout);
    assert!(
        single_member.status.success(),
        "test -p failed:\nstdout:\n{single_stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&single_member.stderr)
    );
    assert!(single_stdout.contains("test test_calc_mul ... ok"));
    assert!(single_stdout.contains("(1 members)"));

    // 7. BrokenPipe safety on workspace `size --json` (exits 0 quietly)
    {
        let (reader, writer) = std::io::pipe().expect("pipe");
        drop(reader);
        let child = Command::new(bin)
            .args(["size", "--json", ws_str, "-j", "2"])
            .stdout(Stdio::from(writer))
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn workspace size --json");
        let out = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "workspace size --json failed on BrokenPipe: {:?}\n{stderr}",
            out.status
        );
        assert!(
            !stderr.contains("panicked") && !stderr.contains("Broken pipe"),
            "workspace size --json panicked on BrokenPipe:\n{stderr}"
        );
    }

    // 8. Error propagation + BrokenPipe must NOT clobber failing exit code 1 (les_c15fc4517a2e279c)
    fs::write(
        calc_dir.join("main.mantle"),
        "@test\nfn test_calc_fail() { assert_eq(1, 2); }\n@entry\nfn kmain() -> ! { loop { cpu_wait(); } }\n",
    )
    .unwrap();
    let fail_out = Command::new(bin)
        .args(["test", "--host", ws_str, "-j", "2"])
        .output()
        .expect("failing workspace test");
    assert_eq!(fail_out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&fail_out.stdout)
            .contains("workspace test result: FAILED. 2 passed; 1 failed; 1 skipped (4 members)")
    );

    {
        let (reader, writer) = std::io::pipe().expect("pipe");
        drop(reader);
        let child = Command::new(bin)
            .args(["test", "--host", ws_str, "-j", "2"])
            .stdout(Stdio::from(writer))
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn failing workspace test");
        let out = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(1),
            "failing workspace test must still exit 1 on BrokenPipe, stderr:\n{stderr}"
        );
        assert!(
            !stderr.contains("panicked") && !stderr.contains("Broken pipe"),
            "failing workspace test panicked on BrokenPipe:\n{stderr}"
        );
    }

    // 8b. Error propagation on `mantle check <ws> -j 2`
    fs::write(
        calc_dir.join("main.mantle"),
        "fn bad() -> u32 { return \"nope\"; }\n",
    )
    .unwrap();
    let bad_check = Command::new(bin)
        .args(["check", ws_str, "-j", "2"])
        .output()
        .expect("failing workspace check");
    assert_eq!(bad_check.status.code(), Some(1));
    let bad_check_err = String::from_utf8_lossy(&bad_check.stderr);
    assert!(
        bad_check_err.contains("FAIL: rix-calc (user/calc)")
            && bad_check_err.contains("workspace check: 3 ok, 1 failed (4 members)"),
        "unexpected failing workspace check output:\n{bad_check_err}"
    );

    // 9. `mantle clean <ws>` cleans `.mantle/` across all workspace members
    let clean_out = Command::new(bin)
        .args(["clean", ws_str])
        .output()
        .expect("workspace clean");
    assert!(
        clean_out.status.success(),
        "workspace clean failed:\n{}",
        String::from_utf8_lossy(&clean_out.stderr)
    );
    assert!(!abi_dir.join(".mantle").exists());
    assert!(!kern_dir.join(".mantle").exists());
    assert!(!netd_dir.join(".mantle").exists());
    assert!(!calc_dir.join(".mantle").exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_cli_test_timeout_validation_precedence_and_qemu_enforcement() {
    use std::process::Command;

    let bin = env!("CARGO_BIN_EXE_mantle");
    let dir = temp_build_dir("e2e_test_timeout");

    let fast_pkg = dir.join("fast_pkg");
    fs::create_dir_all(&fast_pkg).unwrap();
    fs::write(
        fast_pkg.join("mantle.toml"),
        "[package]\nname = \"fast-pkg\"\nentry = \"main.mantle\"\n[target]\nboard = \"riscv64-qemu-virt\"\n",
    )
    .unwrap();
    let fast_src = fast_pkg.join("main.mantle");
    fs::write(
        &fast_src,
        "@test\nfn test_ok() { assert_eq(3 + 4, 7); }\n@entry\nfn kmain() -> ! { loop { cpu_wait(); } }\n",
    )
    .unwrap();
    let fast_pkg_str = fast_pkg.to_str().unwrap();
    let fast_src_str = fast_src.to_str().unwrap();

    // 1. CLI `--timeout` validation (missing, zero, negative, non-integer, overflow, non-`test` cmds) -> exit 2
    for bad_args in [
        vec!["test", fast_src_str, "--timeout"],
        vec!["test", fast_src_str, "--timeout", "0"],
        vec!["test", fast_src_str, "--timeout=0"],
        vec!["test", fast_src_str, "--timeout", "-5"],
        vec!["test", fast_src_str, "--timeout", "abc"],
        vec!["test", fast_src_str, "--timeout=18446744073709551616"],
        vec!["check", fast_src_str, "--timeout", "10"],
        vec!["build", fast_src_str, "--timeout", "10"],
        vec!["size", fast_src_str, "--timeout=10"],
    ] {
        let out = Command::new(bin)
            .args(&bad_args)
            .output()
            .expect("run invalid --timeout");
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit code 2 for {:?}, got {:?}\nstderr:\n{}",
            bad_args,
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 2. Passing QEMU test with `--timeout` and `--timeout=`, and build cache invariance
    let ok1 = Command::new(bin)
        .args(["test", fast_pkg_str, "--timeout", "15"])
        .output()
        .expect("run mantle test --timeout 15");
    assert!(
        ok1.status.success(),
        "mantle test --timeout 15 failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&ok1.stdout),
        String::from_utf8_lossy(&ok1.stderr)
    );
    let hash_path = fast_pkg.join(".mantle/build/test/main_test.mantle.hash");
    let hash_before = fs::read_to_string(&hash_path).expect("test hash exists");

    let ok2 = Command::new(bin)
        .args(["test", fast_pkg_str, "--timeout=45"])
        .output()
        .expect("run mantle test --timeout=45");
    assert!(
        ok2.status.success(),
        "mantle test --timeout=45 failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&ok2.stdout),
        String::from_utf8_lossy(&ok2.stderr)
    );
    let hash_after = fs::read_to_string(&hash_path).expect("test hash still exists");
    assert_eq!(
        hash_before, hash_after,
        "changing --timeout must not invalidate QEMU test build cache"
    );

    // 3. `[test].timeout = 1` enforced in QEMU on a looping `@test`
    let hang_pkg = dir.join("hang_pkg");
    fs::create_dir_all(&hang_pkg).unwrap();
    fs::write(
        hang_pkg.join("main.mantle"),
        "@test\nfn test_hang_qemu() { loop { cpu_wait(); } }\n@entry\nfn kmain() -> ! { loop { cpu_wait(); } }\n",
    )
    .unwrap();
    fs::write(
        hang_pkg.join("mantle.toml"),
        "[package]\nname = \"hang-pkg\"\nentry = \"main.mantle\"\n[target]\nboard = \"riscv64-qemu-virt\"\n[test]\ntimeout = 1\n",
    )
    .unwrap();
    let hang_pkg_str = hang_pkg.to_str().unwrap();

    let to_manifest = Command::new(bin)
        .args(["test", hang_pkg_str])
        .output()
        .expect("run mantle test with [test].timeout = 1");
    assert_eq!(to_manifest.status.code(), Some(1));
    let to_manifest_err = String::from_utf8_lossy(&to_manifest.stderr);
    assert!(
        to_manifest_err.contains("QEMU timed out after 1.0s"),
        "expected QEMU 1.0s timeout from [test].timeout, got:\n{to_manifest_err}"
    );

    // 4. Precedence: CLI `--timeout 1` overrides `[test].timeout = 60`
    fs::write(
        hang_pkg.join("mantle.toml"),
        "[package]\nname = \"hang-pkg\"\nentry = \"main.mantle\"\n[target]\nboard = \"riscv64-qemu-virt\"\n[test]\ntimeout = 60\n",
    )
    .unwrap();
    let to_cli = Command::new(bin)
        .args(["test", hang_pkg_str, "--timeout", "1"])
        .output()
        .expect("run mantle test --timeout 1 overriding [test].timeout");
    assert_eq!(to_cli.status.code(), Some(1));
    let to_cli_err = String::from_utf8_lossy(&to_cli.stderr);
    assert!(
        to_cli_err.contains("QEMU timed out after 1.0s"),
        "expected CLI --timeout 1 to override [test].timeout = 60, got:\n{to_cli_err}"
    );

    // 5. Workspace run: per-member `[test].timeout` without CLI flag, and CLI `--timeout` override
    fs::write(
        dir.join("mantle.toml"),
        "[workspace]\nmembers = [\"fast_pkg\", \"hang_pkg\"]\n",
    )
    .unwrap();
    fs::write(
        hang_pkg.join("mantle.toml"),
        "[package]\nname = \"hang-pkg\"\nentry = \"main.mantle\"\n[target]\nboard = \"riscv64-qemu-virt\"\n[test]\ntimeout = 1\n",
    )
    .unwrap();
    let ws_str = dir.to_str().unwrap();

    let ws_manifest_to = Command::new(bin)
        .args(["test", ws_str, "-j", "2"])
        .output()
        .expect("workspace test with member [test].timeout = 1");
    assert_eq!(ws_manifest_to.status.code(), Some(1));
    let ws_out = String::from_utf8_lossy(&ws_manifest_to.stdout);
    let ws_err = String::from_utf8_lossy(&ws_manifest_to.stderr);
    assert!(
        ws_out.contains("test test_ok ... ok") && ws_err.contains("QEMU timed out after 1.0s"),
        "unexpected workspace timeout output:\nstdout:\n{ws_out}\nstderr:\n{ws_err}"
    );

    // Workspace CLI `--timeout=1` overrides member `[test].timeout = 60`
    fs::write(
        hang_pkg.join("mantle.toml"),
        "[package]\nname = \"hang-pkg\"\nentry = \"main.mantle\"\n[target]\nboard = \"riscv64-qemu-virt\"\n[test]\ntimeout = 60\n",
    )
    .unwrap();
    let ws_cli_to = Command::new(bin)
        .args(["test", ws_str, "--timeout=1", "-j", "2"])
        .output()
        .expect("workspace test --timeout=1 overriding member [test].timeout = 60");
    assert_eq!(ws_cli_to.status.code(), Some(1));
    let ws_cli_out = String::from_utf8_lossy(&ws_cli_to.stdout);
    let ws_cli_err = String::from_utf8_lossy(&ws_cli_to.stderr);
    assert!(
        ws_cli_out.contains("test test_ok ... ok")
            && ws_cli_err.contains("QEMU timed out after 1.0s"),
        "unexpected workspace CLI --timeout override output:\nstdout:\n{ws_cli_out}\nstderr:\n{ws_cli_err}"
    );

    let _ = fs::remove_dir_all(&dir);
}
