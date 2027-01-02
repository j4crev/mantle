use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use mantle::driver::{
    CompileOptions, OptLevel, build_host_object, check_file_frontend_only, check_file_with_options,
    test_file_filtered,
};
use mantle::objfmt::OutputFormat;
use mantle::project::load_manifest;

fn temp_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("mantle_host_test_{}_{}", std::process::id(), name));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn host_opts(build_dir: PathBuf) -> CompileOptions {
    CompileOptions {
        host: true,
        opt: OptLevel::O2,
        build_dir,
        ..Default::default()
    }
}

#[test]
fn host_test_pass_assert_fail_traps_no_trap_and_filter() {
    let dir = temp_dir("suite");
    let src_path = dir.join("suite.mantle");
    fs::write(
        &src_path,
        r#"
static COUNTER: AtomicU32 = 10;

@linear
struct Handle {
    id: u32,
}

fn close_handle(h: Handle) -> u32 {
    let Handle { id } = h;
    return id;
}

@effect(io)
fn perform_io() -> u32 {
    return 7;
}

@forbid(io)
fn pure_add(a: u32, b: u32) -> u32 {
    return a + b;
}

@requires(lock)
fn guarded_inc(x: *u32) {
    *x += 1;
}

@test
fn test_pass_pure_features() {
    let h: Handle = Handle { id: 42 };
    assert_eq(close_handle(h), 42);
    assert_eq(pure_add(10, 32), 42);
    let mut v: u32 = 5;
    @provides(lock) {
        guarded_inc(&mut v);
    }
    assert_eq(v, 6);
    assert_eq(perform_io(), 7);
}

@test
fn test_fail_assert_eq_reports_line() {
    let a: u32 = 10;
    let b: u32 = 20;
    assert_eq(a, b);
}

@test(should_trap)
fn test_trap_overflow() {
    let x: u8 = 250;
    let y: u8 = x + 10;
    assert_eq(y, 0);
}

@test(should_trap)
fn test_trap_slice_oob() {
    let arr: [u32; 4] = [1, 2, 3, 4];
    let s: []const u32 = arr[0..4];
    let mut idx: usize = 4;
    let v: u32 = s[idx];
    assert_eq(v, 0);
}

@test(should_trap)
fn test_trap_div_by_zero() {
    let mut d: u32 = 0;
    let q: u32 = 100 / d;
    assert_eq(q, 0);
}

@test(should_trap)
fn test_trap_shift_oob() {
    let mut s: u32 = 32;
    let v: u32 = 1 << s;
    assert_eq(v, 0);
}

@test(should_trap)
fn test_trap_assert_false() {
    assert(false);
}

@test(should_trap)
fn test_fail_no_trap() {
    let x: u32 = 1 + 2;
    assert_eq(x, 3);
}

@test
fn test_unexpected_trap_fails_and_continues() {
    let mut x: u8 = 255;
    x = x + 1;
    assert_eq(x, 0);
}

@test
fn test_runs_after_traps_and_failures() {
    assert_eq(COUNTER.add(5, Order::SeqCst), 10);
    assert_eq(COUNTER.load(Order::SeqCst), 15);
}
"#,
    )
    .unwrap();

    let opts = host_opts(dir.join("build"));
    let report = test_file_filtered(&src_path, &opts, None).expect("host test runner failed");

    assert_eq!(report.cases.len(), 10, "raw:\n{}", report.raw_stdout);
    assert_eq!(report.passed, 7, "raw:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 3, "raw:\n{}", report.raw_stdout);

    let find = |name: &str| {
        report
            .cases
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("missing test case {name}"))
    };

    assert!(find("test_pass_pure_features").passed);

    let fail_assert = find("test_fail_assert_eq_reports_line");
    assert!(!fail_assert.passed);
    let detail = fail_assert.detail.as_deref().unwrap_or("");
    assert!(
        detail.contains("suite.mantle:46"),
        "expected exact file:line in assert failure, got: {detail:?}"
    );

    // Five consecutive should_trap tests prove POSIX signal mask restoration across siglongjmp.
    assert!(find("test_trap_overflow").passed);
    assert!(find("test_trap_slice_oob").passed);
    assert!(find("test_trap_div_by_zero").passed);
    assert!(find("test_trap_shift_oob").passed);
    assert!(find("test_trap_assert_false").passed);

    let no_trap = find("test_fail_no_trap");
    assert!(!no_trap.passed);
    assert!(
        no_trap
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("without trapping"),
        "expected NO_TRAP detail, got: {:?}",
        no_trap.detail
    );

    let unexp = find("test_unexpected_trap_fails_and_continues");
    assert!(!unexp.passed);
    assert!(
        unexp
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("hardware trap"),
        "expected hardware trap detail, got: {:?}",
        unexp.detail
    );

    assert!(find("test_runs_after_traps_and_failures").passed);

    // Test `--filter`
    let filtered =
        test_file_filtered(&src_path, &opts, Some("test_trap_")).expect("filtered host run failed");
    assert_eq!(filtered.cases.len(), 5);
    assert_eq!(filtered.passed, 5);
    assert_eq!(filtered.failed, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn host_test_core_library_passes() {
    let dir = temp_dir("core");
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("core/mantle.toml");
    let manifest = load_manifest(&manifest_path).expect("load core/mantle.toml");
    let mut opts = manifest.to_compile_options();
    opts.host = true;
    opts.build_dir = dir.join("build");

    let report = test_file_filtered(&manifest.entry, &opts, None).expect("host core tests failed");
    assert_eq!(report.cases.len(), 2, "raw:\n{}", report.raw_stdout);
    assert_eq!(report.passed, 2, "raw:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "raw:\n{}", report.raw_stdout);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn host_test_model_checking_example_passes() {
    let dir = temp_dir("model_check");
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/host_model_check.mantle");
    let opts = host_opts(dir.join("build"));

    let report = test_file_filtered(&example, &opts, None).expect("model check host tests failed");
    assert_eq!(report.cases.len(), 4, "raw:\n{}", report.raw_stdout);
    assert_eq!(report.passed, 4, "raw:\n{}", report.raw_stdout);
    assert_eq!(report.failed, 0, "raw:\n{}", report.raw_stdout);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn host_mode_rejects_hardware_only_constructs() {
    let dir = temp_dir("guardrails");
    let opts = host_opts(dir.join("build"));

    // 1. MMIO register write
    let mmio_write = dir.join("mmio_write.mantle");
    fs::write(
        &mmio_write,
        r#"
mmio Uart @ 0x1000_0000 {
    dr: rw u8 @ 0x00,
}

@test
fn test_mmio_write() {
    Uart.dr = 65;
}
"#,
    )
    .unwrap();
    let err = test_file_filtered(&mmio_write, &opts, None).expect_err("expected MMIO write error");
    assert!(err.contains("E0801"), "expected E0801, got:\n{err}");
    assert!(err.contains("MMIO"), "expected MMIO message, got:\n{err}");

    // Also rejected by `mantle check --host` and `mantle build --host --format obj`
    let chk_err = check_file_frontend_only(&mmio_write, &opts).expect_err("expected check error");
    assert!(chk_err.contains("E0801"), "got:\n{chk_err}");
    let obj_err = build_host_object(&mmio_write, &opts).expect_err("expected obj build error");
    assert!(obj_err.contains("E0801"), "got:\n{obj_err}");

    // 2. MMIO register read + filter bypass check
    let mmio_read = dir.join("mmio_read.mantle");
    fs::write(
        &mmio_read,
        r#"
mmio Status @ 0x1000_0000 {
    val: ro u32 @ 0x00,
}

@test
fn test_pure() {
    assert_eq(2 + 2, 4);
}

@test
fn test_hw_read() {
    let v: u32 = Status.val;
    assert_eq(v, 0);
}
"#,
    )
    .unwrap();
    let err = test_file_filtered(&mmio_read, &opts, None).expect_err("expected MMIO read error");
    assert!(err.contains("E0801"), "got:\n{err}");
    // Filtering to pure test excludes unreachable MMIO test and passes!
    let ok = test_file_filtered(&mmio_read, &opts, Some("pure"))
        .expect("filtered pure test should pass on host");
    assert_eq!(ok.passed, 1);

    // 3. Inline asm
    let inline_asm = dir.join("inline_asm.mantle");
    fs::write(
        &inline_asm,
        r#"
@test
fn test_asm() {
    asm("nop");
}
"#,
    )
    .unwrap();
    let err = test_file_filtered(&inline_asm, &opts, None).expect_err("expected inline asm error");
    assert!(err.contains("E0801"), "got:\n{err}");
    assert!(err.contains("asm"), "got:\n{err}");

    // 4. @naked function
    let naked = dir.join("naked.mantle");
    fs::write(
        &naked,
        r#"
@naked
fn boot_stub() -> ! {
    asm("nop", options(noreturn));
}

@test
fn test_ok() {
    assert(true);
}
"#,
    )
    .unwrap();
    let err = test_file_filtered(&naked, &opts, None).expect_err("expected @naked error");
    assert!(err.contains("E0801"), "got:\n{err}");
    assert!(err.contains("@naked"), "got:\n{err}");

    // 5. @irq handler
    let irq = dir.join("irq.mantle");
    fs::write(
        &irq,
        r#"
@irq(priority = 1)
fn timer_isr() {}

@test
fn test_ok() {
    assert(true);
}
"#,
    )
    .unwrap();
    let err = test_file_filtered(&irq, &opts, None).expect_err("expected @irq error");
    assert!(err.contains("E0801"), "got:\n{err}");
    assert!(err.contains("@irq"), "got:\n{err}");

    // 6. Privileged cpu_wait() and tlb_invalidate()
    let priv_ops = dir.join("priv_ops.mantle");
    fs::write(
        &priv_ops,
        r#"
pub fn halt_cpu() {
    cpu_wait();
    tlb_invalidate();
}
"#,
    )
    .unwrap();
    let err = check_file_with_options(&priv_ops, &opts).expect_err("expected priv op error");
    assert!(err.contains("E0801"), "got:\n{err}");
    assert!(err.contains("cpu_wait"), "got:\n{err}");
    assert!(err.contains("tlb_invalidate"), "got:\n{err}");

    // 7. Bare-metal linker symbol (`extern symbol`)
    let ext_sym = dir.join("ext_sym.mantle");
    fs::write(
        &ext_sym,
        r#"
extern symbol __bss_start;

@test
fn test_linker_sym() {
    let addr: usize = __bss_start;
    assert(addr != 0);
}
"#,
    )
    .unwrap();
    let err = test_file_filtered(&ext_sym, &opts, None).expect_err("expected linker symbol error");
    assert!(err.contains("E0801"), "got:\n{err}");
    assert!(err.contains("__bss_start"), "got:\n{err}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn host_build_obj_links_and_runs_with_external_c_harness() {
    let dir = temp_dir("obj_interop");
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/host_model_check.mantle");
    let obj_out_path = dir.join("cap_model.o");

    let mut opts = host_opts(dir.join("build"));
    opts.format = OutputFormat::Obj;
    opts.output = Some(obj_out_path.clone());

    let built = build_host_object(&example, &opts).expect("host obj build failed");
    assert_eq!(built.obj_path, obj_out_path);
    assert!(built.obj_bytes > 0);
    let obj_bytes = fs::read(&built.obj_path).expect("read .o");
    // Verify valid native object file magic (ELF on Linux, Mach-O on macOS)
    let is_elf = obj_bytes.starts_with(b"\x7fELF");
    let is_macho = obj_bytes.starts_with(&[0xcf, 0xfa, 0xed, 0xfe])
        || obj_bytes.starts_with(&[0xce, 0xfa, 0xed, 0xfe]);
    assert!(
        is_elf || is_macho,
        "expected ELF or Mach-O object header, got {:02x?}",
        &obj_bytes[..4.min(obj_bytes.len())]
    );

    // Link the Mantle host `.o` with an external C model-checking driver and run it!
    let c_driver = dir.join("driver.c");
    fs::write(
        &c_driver,
        r#"
#include <stdint.h>
#include <stdio.h>

struct CapModel {
    uint8_t lock_owner;
    uint8_t cap_state;
    uint32_t transfers;
    uint8_t revoked_seen;
};

extern void cap_model_init(struct CapModel *m);
extern uint8_t cap_model_step(struct CapModel *m, uint8_t action);
extern uint8_t cap_model_check_invariants(const struct CapModel *m);

int main(void) {
    struct CapModel m;
    cap_model_init(&m);
    if (!cap_model_check_invariants(&m)) return 10;

    // Core 0 acquires lock, mints cap, transfers to core 1, releases lock
    if (!cap_model_step(&m, 0)) return 11;
    if (!cap_model_step(&m, 4)) return 12;
    if (!cap_model_step(&m, 6)) return 13;
    if (!cap_model_step(&m, 2)) return 14;

    // Core 1 acquires lock, revokes cap, releases lock
    if (!cap_model_step(&m, 1)) return 15;
    if (!cap_model_step(&m, 8)) return 16;
    if (!cap_model_step(&m, 3)) return 17;

    if (!cap_model_check_invariants(&m)) return 18;
    if (m.transfers != 1 || m.cap_state != 3 || m.revoked_seen != 1) return 19;
    printf("c_abi_ok transfers=%u cap_state=%u\n", m.transfers, m.cap_state);
    return 0;
}
"#,
    )
    .unwrap();

    let bin = dir.join("driver_bin");
    let link = Command::new("clang")
        .arg("-O2")
        .arg(&c_driver)
        .arg(&built.obj_path)
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("run clang to link host obj");
    assert!(
        link.status.success(),
        "failed linking host .o with C driver:\n{}",
        String::from_utf8_lossy(&link.stderr)
    );

    let run = Command::new(&bin).output().expect("run linked C driver");
    assert!(
        run.status.success(),
        "C driver exited {:?}:\nstdout: {}\nstderr: {}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        stdout.contains("c_abi_ok transfers=1 cap_state=3"),
        "unexpected stdout: {stdout}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_host_flags_and_errors() {
    let dir = temp_dir("cli");
    let bin = env!("CARGO_BIN_EXE_mantle");
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/host_model_check.mantle");

    // `mantle test --host`
    let out = Command::new(bin)
        .args(["test", "--host", example.to_str().unwrap()])
        .output()
        .expect("run mantle test --host");
    assert!(
        out.status.success(),
        "mantle test --host failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("4 passed; 0 failed"));

    // `mantle build --host --format obj -o <out.o>`
    let out_o = dir.join("cli_model.o");
    let build_out = Command::new(bin)
        .args([
            "build",
            "--host",
            "--format",
            "obj",
            example.to_str().unwrap(),
            "-o",
            out_o.to_str().unwrap(),
        ])
        .output()
        .expect("run mantle build --host --format obj");
    assert!(
        build_out.status.success(),
        "mantle build --host --format obj failed:\n{}",
        String::from_utf8_lossy(&build_out.stderr)
    );
    assert!(out_o.is_file());

    // `mantle check --host`
    let chk = Command::new(bin)
        .args(["check", "--host", example.to_str().unwrap()])
        .output()
        .expect("run mantle check --host");
    assert!(
        chk.status.success(),
        "mantle check --host failed:\n{}",
        String::from_utf8_lossy(&chk.stderr)
    );

    // Invalid flag combinations
    let bad_board = Command::new(bin)
        .args([
            "test",
            "--host",
            "--board",
            "riscv64-qemu-virt",
            example.to_str().unwrap(),
        ])
        .output()
        .expect("run invalid combo");
    assert!(!bad_board.status.success());
    assert!(
        String::from_utf8_lossy(&bad_board.stderr)
            .contains("--host cannot be combined with --board")
    );

    let bad_fmt = Command::new(bin)
        .args([
            "build",
            "--host",
            "--format",
            "bin",
            example.to_str().unwrap(),
        ])
        .output()
        .expect("run invalid format");
    assert!(!bad_fmt.status.success());
    assert!(
        String::from_utf8_lossy(&bad_fmt.stderr)
            .contains("--host build only supports '--format obj'")
    );

    let bad_obj = Command::new(bin)
        .args(["build", "--format", "obj", example.to_str().unwrap()])
        .output()
        .expect("run --format obj without --host");
    assert!(!bad_obj.status.success());
    assert!(String::from_utf8_lossy(&bad_obj.stderr).contains("'--format obj' requires '--host'"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn host_test_configurable_timeout_and_cache_invariance() {
    use std::time::Duration;

    let dir = temp_dir("timeout");
    let bin = env!("CARGO_BIN_EXE_mantle");

    // 1. Passing host test with `--timeout` and `--timeout=` + cache key invariance
    let fast_path = dir.join("fast.mantle");
    fs::write(
        &fast_path,
        "@test\nfn test_fast() { assert_eq(2 + 2, 4); }\n",
    )
    .unwrap();

    let mut opts = host_opts(dir.join("build"));
    opts.test_timeout = Duration::from_secs(5);
    let r1 = test_file_filtered(&fast_path, &opts, None).expect("fast host test run 1");
    assert_eq!(r1.passed, 1);
    let hash_path = dir.join("build/fast_host_test.mantle.hash");
    let hash_before = fs::read_to_string(&hash_path).expect("host test hash exists");

    opts.test_timeout = Duration::from_secs(60);
    let r2 = test_file_filtered(&fast_path, &opts, None).expect("fast host test run 2");
    assert_eq!(r2.passed, 1);
    let hash_after = fs::read_to_string(&hash_path).expect("host test hash still exists");
    assert_eq!(
        hash_before, hash_after,
        "changing test_timeout must not invalidate host test build cache"
    );

    let cli_ok = Command::new(bin)
        .args([
            "test",
            "--host",
            "--timeout=10",
            fast_path.to_str().unwrap(),
        ])
        .output()
        .expect("run mantle test --host --timeout=10");
    assert!(
        cli_ok.status.success(),
        "mantle test --host --timeout=10 failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&cli_ok.stdout),
        String::from_utf8_lossy(&cli_ok.stderr)
    );

    // 2. Looping host test cleanly times out at 1.0s with `--timeout 1`
    let hang_path = dir.join("hang.mantle");
    fs::write(
        &hang_path,
        r#"
static STOP: AtomicU32 = 0;

@test
fn test_hang_forever() {
    while STOP.load(Order::Relaxed) == 0 {
        cpu_relax();
    }
}
"#,
    )
    .unwrap();
    let cli_to = Command::new(bin)
        .args([
            "test",
            "--host",
            "--timeout",
            "1",
            hang_path.to_str().unwrap(),
        ])
        .output()
        .expect("run mantle test --host --timeout 1");
    assert_eq!(cli_to.status.code(), Some(1));
    let to_stderr = String::from_utf8_lossy(&cli_to.stderr);
    assert!(
        to_stderr.contains("host test runner timed out after 1.0s"),
        "expected host timeout message, got:\n{to_stderr}"
    );

    let _ = fs::remove_dir_all(&dir);
}
