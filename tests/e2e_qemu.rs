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
    let example = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/hello_uart.mt");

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
    let src_path = dir.join("arith.mt");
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
