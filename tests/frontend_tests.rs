use mantle::driver::check_source;
use mantle::layout::BoardProfile;

fn check_ok(src: &str) -> String {
    let board = BoardProfile::riscv64_qemu_virt();
    match check_source("test.mantle", src, &board) {
        Ok(out) => out.llvm_ir,
        Err(diags) => panic!(
            "expected success, got errors:\n{}",
            diags.render_all("test.mantle", src)
        ),
    }
}

fn check_err_code(src: &str, expected_code: &str) {
    let board = BoardProfile::riscv64_qemu_virt();
    match check_source("test.mantle", src, &board) {
        Ok(_) => panic!("expected error {expected_code}, but program checked cleanly"),
        Err(diags) => {
            let codes: Vec<&str> = diags.items().iter().map(|d| d.code).collect();
            assert!(
                codes.contains(&expected_code),
                "expected error {expected_code}, got {:?}:\n{}",
                codes,
                diags.render_all("test.mantle", src)
            );
        }
    }
}

#[test]
fn flagship_hello_uart_checks_and_emits_expected_ir() {
    let src = include_str!("../examples/hello_uart.mantle");
    let ir = check_ok(src);
    assert!(ir.contains("section \".text.entry\""));
    assert!(ir.contains("naked noreturn"));
    assert!(ir.contains("load volatile i8"));
    assert!(ir.contains("store volatile i8"));
    assert!(ir.contains("store volatile i32"));
    assert!(ir.contains("hello from mantle\\0A"));
}

#[test]
fn mmio_disjoint_ro_wo_at_same_offset_allowed() {
    check_ok(
        r#"
mmio Uart0 @ 0x1000_0000 {
    rbr: ro u8 @ 0x00,
    thr: wo u8 @ 0x00,
}

fn echo() {
    let c: u8 = Uart0.rbr;
    Uart0.thr = c;
}
"#,
    );
}

#[test]
fn mmio_w1c_bitfield_write_emits_direct_store_without_load() {
    let ir = check_ok(
        r#"
mmio Irq @ 0x2000_0000 {
    status: w1c u32 @ 0x00 {
        tx_done: bit 3,
    },
}

fn clear_tx() {
    Irq.status.tx_done = true;
}
"#,
    );
    assert!(ir.contains("store volatile i32"));
    assert!(!ir.contains("load volatile i32"));
}

#[test]
fn mmio_rw_bitfield_write_emits_volatile_rmw() {
    let ir = check_ok(
        r#"
mmio Ctrl @ 0x2000_0000 {
    cfg: rw u32 @ 0x00 {
        enable: bit 0,
        mode: bits 2..=3,
    },
}

fn configure() {
    Ctrl.cfg.enable = true;
    Ctrl.cfg.mode = 2;
}
"#,
    );
    assert!(ir.contains("load volatile i32"));
    assert!(ir.contains("store volatile i32"));
}

#[test]
fn mmio_write_to_ro_rejected() {
    check_err_code(
        r#"
mmio Uart0 @ 0x1000_0000 {
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

fn bad() {
    Uart0.lsr = 1;
}
"#,
        "E0101",
    );
}

#[test]
fn mmio_read_from_wo_rejected() {
    check_err_code(
        r#"
mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
}

fn bad() -> u8 {
    return Uart0.thr;
}
"#,
        "E0102",
    );
}

#[test]
fn mmio_bitfield_write_on_wo_rejected() {
    check_err_code(
        r#"
mmio Uart0 @ 0x1000_0000 {
    fcr: wo u8 @ 0x02 { fifo_en: bit 0 },
}

fn bad() {
    Uart0.fcr.fifo_en = true;
}
"#,
        "E0103",
    );
}

#[test]
fn mmio_misaligned_register_rejected() {
    check_err_code(
        r#"
mmio Bad @ 0x1000_0000 {
    reg: rw u32 @ 0x02,
}
"#,
        "E0106",
    );
}

#[test]
fn mmio_overlapping_same_direction_rejected() {
    check_err_code(
        r#"
mmio Bad @ 0x1000_0000 {
    a: rw u8 @ 0x00,
    b: rw u8 @ 0x00,
}
"#,
        "E0107",
    );
}

#[test]
fn mmio_bitfield_out_of_bounds_rejected() {
    check_err_code(
        r#"
mmio Bad @ 0x1000_0000 {
    a: ro u8 @ 0x00 { too_high: bit 8 },
}
"#,
        "E0109",
    );
}

#[test]
fn wait_on_non_volatile_local_rejected() {
    check_err_code(
        r#"
fn bad() {
    let mut ready = false;
    wait ready;
}
"#,
        "E0201",
    );
}

#[test]
fn wait_calling_volatile_helper_allowed() {
    check_ok(
        r#"
mmio Uart0 @ 0x1000_0000 {
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

fn tx_ready() -> bool {
    return Uart0.lsr.tx_empty;
}

fn sync() {
    wait tx_ready();
}
"#,
    );
}

#[test]
fn naked_function_with_non_asm_rejected() {
    check_err_code(
        r#"
@naked
fn bad() -> ! {
    let x: u64 = 1;
    asm("wfi", options(noreturn));
}
"#,
        "E0301",
    );
}

#[test]
fn entry_wrong_signature_rejected() {
    check_err_code(
        r#"
@entry
fn _start() {
}
"#,
        "E0302",
    );
}

#[test]
fn effect_propagation_irq_safe_and_no_fp() {
    check_err_code(
        r#"
fn plain() {}

@irq_safe
fn handler() {
    plain();
}
"#,
        "E0303",
    );

    check_err_code(
        r#"
fn plain() {}

@no_fp
fn kernel_fn() {
    plain();
}
"#,
        "E0303",
    );

    check_ok(
        r#"
@irq_safe
fn helper() {}

@irq_safe
fn handler() {
    helper();
}
"#,
    );
}

#[test]
fn static_call_graph_recursion_rejected_unless_opted_out() {
    check_err_code(
        r#"
fn a(n: u64) -> u64 {
    return b(n);
}

fn b(n: u64) -> u64 {
    return a(n);
}
"#,
        "E0401",
    );

    check_ok(
        r#"
@allow(recursion)
fn rec(n: u64) -> u64 {
    if n == 0 {
        return 0;
    }
    return rec(n - 1);
}

@allow(recursion; max_depth = 16)
fn bounded_rec(n: u64) -> u64 {
    if n == 0 {
        return 0;
    }
    return bounded_rec(n - 1);
}
"#,
    );

    check_err_code(
        r#"
@allow(recursion; max_depth = 0)
fn bad_depth(n: u64) -> u64 {
    return bad_depth(n);
}
"#,
        "E0027",
    );

    check_err_code(
        r#"
@allow(recursion; bogus = 4)
fn bad_opt(n: u64) -> u64 {
    return bad_opt(n);
}
"#,
        "E0026",
    );
}

#[test]
fn stacked_allow_and_effect_attributes() {
    check_ok(
        r#"
@no_fp
@allow(recursion; max_depth = 8)
@allow(recursion)
fn stacked(n: u64) -> u64 {
    if n == 0 {
        return 0;
    }
    return stacked(n - 1);
}
"#,
    );
}

#[test]
fn structs_enums_and_arrays_frontend_checks() {
    let ir = check_ok(
        r#"
@packed
struct Header {
    tag: u8,
    len: u16,
}

enum State: u8 {
    Idle,
    Running = 4,
    Done,
}

fn demo() -> u16 {
    let mut h = Header { tag: 1, len: 10 };
    h.len += 5;
    let st: State = State::Done;
    let mut buf: [u8; 4] = [0; 4];
    buf[0] = st as u8;
    let mut sum: u16 = h.len;
    for b in buf {
        sum += b as u16;
    }
    return sum;
}
"#,
    );
    assert!(ir.contains("%struct.Header = type <{ i8, i16 }>"));
    assert!(ir.contains("[4 x i8]"));
}

#[test]
fn struct_enum_array_error_cases() {
    // Missing struct field
    check_err_code(
        r#"
struct Pair { a: u32, b: u32 }
fn bad() {
    let p = Pair { a: 1 };
}
"#,
        "E0078",
    );

    // Unknown enum variant
    check_err_code(
        r#"
enum Mode: u8 { Off, On }
fn bad() -> Mode {
    return Mode::Turbo;
}
"#,
        "E0075",
    );

    // Zero-length array
    check_err_code(
        r#"
fn bad() {
    let a: [u8; 0] = [0; 0];
}
"#,
        "E0032",
    );
}

#[test]
fn wait_timeout_checks_and_rejects_non_volatile() {
    check_ok(
        r#"
mmio Uart0 @ 0x1000_0000 {
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

fn try_wait() -> bool {
    wait Uart0.lsr.tx_empty or 1000 {
        return false;
    }
    return true;
}
"#,
    );

    check_err_code(
        r#"
fn bad_timeout() -> bool {
    let mut ready = false;
    wait ready or 10 {
        return false;
    }
    return true;
}
"#,
        "E0201",
    );
}

#[test]
fn irq_handler_checks_and_emits_machine_interrupt_attr() {
    let ir = check_ok(
        r#"
mmio Irq @ 0x2000_0000 {
    status: w1c u32 @ 0x00 { timer: bit 0 },
}

@irq_safe
fn ack() {
    Irq.status.timer = true;
}

@irq
fn timer_isr() {
    ack();
}
"#,
    );
    assert!(ir.contains("\"interrupt\"=\"machine\""));
    assert!(ir.contains("define dso_local void @timer_isr() #4 section \".text.irq\" align 4"));

    // Calling non-@irq_safe function from @irq rejected
    check_err_code(
        r#"
fn unsafe_helper() {}

@irq
fn bad_isr() {
    unsafe_helper();
}
"#,
        "E0303",
    );

    // @irq with parameter or return value rejected
    check_err_code(
        r#"
@irq
fn bad_sig(x: u32) {}
"#,
        "E0305",
    );
}

#[test]
fn svd_to_mantle_generates_valid_mmio_that_typechecks() {
    use mantle::svd::svd_to_mantle;

    let sample_svd = r#"
<device>
  <peripherals>
    <peripheral>
      <name>UART0</name>
      <baseAddress>0x4000C000</baseAddress>
      <registers>
        <register>
          <name>DR</name>
          <addressOffset>0x00</addressOffset>
          <size>32</size>
          <access>read-write</access>
        </register>
        <register>
          <name>FR</name>
          <addressOffset>0x18</addressOffset>
          <size>32</size>
          <access>read-only</access>
          <fields>
            <field>
              <name>TXFF</name>
              <bitOffset>5</bitOffset>
              <bitWidth>1</bitWidth>
            </field>
            <field>
              <name>MODE</name>
              <bitRange>[7:6]</bitRange>
            </field>
          </fields>
        </register>
        <register>
          <name>ICR</name>
          <addressOffset>0x44</addressOffset>
          <size>32</size>
          <access>read-write</access>
          <modifiedWriteValues>oneToClear</modifiedWriteValues>
          <fields>
            <field>
              <name>TXIC</name>
              <lsb>5</lsb>
              <msb>5</msb>
            </field>
          </fields>
        </register>
      </registers>
    </peripheral>
    <peripheral derivedFrom="UART0">
      <name>UART1</name>
      <baseAddress>0x4000D000</baseAddress>
    </peripheral>
  </peripherals>
</device>
"#;

    let generated = svd_to_mantle(sample_svd).expect("svd generation failed");
    assert!(generated.contains("mmio UART0_Regs {"));
    assert!(generated.contains("const UART0: UART0_Regs = UART0_Regs @ 0x4000C000;"));
    assert!(generated.contains("const UART1: UART0_Regs = UART0_Regs @ 0x4000D000;"));
    assert!(generated.contains("icr: w1c u32 @ 0x44"));
    assert!(generated.contains("mode: bits 6..=7,"));

    // Feed generated Mantle code plus a caller (including reusable driver!) directly into check_source!
    let full = format!(
        "{generated}\nfn send(u: UART0_Regs, c: u32) {{\n    wait !u.fr.txff;\n    u.dr = c;\n}}\nfn test_svd() {{\n    send(UART0, 65);\n    UART1.icr.txic = true;\n}}\n"
    );
    check_ok(&full);
}

#[test]
fn statics_rodata_data_bss_and_errors() {
    let ir = check_ok(
        r#"
struct Ring {
    head: usize,
    buf: [u8; 64],
}

static LUT: [u8; 4] = ['0', '1', '2', '3'];
static mut COUNTER: u32 = 42;
@section(".dma")
static mut RING: Ring = Ring { head: 0, buf: [0; 64] };

fn push(b: u8) -> u8 {
    RING.buf[RING.head] = b;
    RING.head += 1;
    COUNTER += 1;
    return LUT[0];
}
"#,
    );
    assert!(ir.contains("@LUT = dso_local constant [4 x i8]"));
    assert!(ir.contains("@COUNTER = dso_local global i32 42"));
    assert!(ir.contains("@RING = dso_local global %struct.Ring zeroinitializer, section \".dma\""));

    // Mutating immutable static rejected
    check_err_code(
        r#"
static X: u32 = 1;
fn bad() { X = 2; }
"#,
        "E0061",
    );

    // Non-constant static initializer rejected
    check_err_code(
        r#"
fn get() -> u32 { return 1; }
static X: u32 = get();
"#,
        "E0042",
    );
}

#[test]
fn pointers_and_sub_slicing_safety_and_ir() {
    let ir = check_ok(
        r#"
struct Pair { a: u32, b: u32 }

fn bump(p: *Pair) -> u32 {
    p.a += 1;
    let rp: *const Pair = p;
    return rp.a + rp.b;
}

fn slice_and_cast(s: []u8, lo: usize, hi: usize) -> usize {
    let sub: []const u8 = s[lo..hi];
    let mut x: u32 = 7;
    let px: *u32 = &mut x;
    *px = 9;
    let addr: usize = px as usize;
    let back: *const u32 = addr as *const u32;
    return sub.len + (*back as usize);
}
"#,
    );
    assert!(ir.contains("declare void @llvm.trap()"));
    assert!(ir.contains("call void @llvm.trap()"));
    assert!(ir.contains("ptrtoint ptr"));
    assert!(ir.contains("inttoptr i64"));

    // &mmio forbidden
    check_err_code(
        r#"
mmio Uart0 @ 0x1000_0000 {
    lsr: ro u8 @ 0x05,
}
fn bad() -> *const u8 {
    return &Uart0.lsr;
}
"#,
        "E0114",
    );

    // Direct return of &local forbidden
    check_err_code(
        r#"
fn bad() -> *const u32 {
    let x: u32 = 1;
    return &x;
}
"#,
        "E0501",
    );

    // Direct return of local array slice forbidden
    check_err_code(
        r#"
fn bad() -> []const u8 {
    let buf: [u8; 4] = [0; 4];
    return buf[0..2];
}
"#,
        "E0501",
    );

    // Compile-time out-of-bounds literal slice rejected
    check_err_code(
        r#"
fn bad() -> usize {
    let buf: [u8; 4] = [0; 4];
    let s = buf[0..8];
    return s.len;
}
"#,
        "E0502",
    );

    // Mutating through *const rejected
    check_err_code(
        r#"
fn bad(p: *const u32) {
    *p = 5;
}
"#,
        "E0061",
    );

    // Taking &mut of immutable local rejected
    check_err_code(
        r#"
fn bad() {
    let x: u32 = 1;
    let p = &mut x;
    let _ = p;
}
"#,
        "E0061",
    );
}

#[test]
fn match_exhaustiveness_ranges_and_switch_ir() {
    let ir = check_ok(
        r#"
enum Mode: u8 { Off, Read, Write }

fn describe(m: Mode, c: u8) -> u32 {
    let base: u32 = match m {
        Mode::Off => 0,
        Mode::Read | Mode::Write => 10,
    };
    let bonus: u32 = match c {
        '0'..='9' => 1,
        'a'..='z' => {
            let tmp: u32 = 2;
            tmp
        }
        _ => 3,
    };
    match base == 0 {
        true => return bonus,
        false => return base + bonus,
    }
}
"#,
    );
    assert!(ir.contains("switch i8"));
    assert!(ir.contains("switch i1"));

    // Missing enum variant rejected
    check_err_code(
        r#"
enum Mode: u8 { Off, Read, Write }
fn bad(m: Mode) -> u8 {
    return match m {
        Mode::Off => 0,
        Mode::Read => 1,
    };
}
"#,
        "E0091",
    );

    // Non-exhaustive integer match without `_` rejected
    check_err_code(
        r#"
fn bad(x: u8) -> u8 {
    return match x {
        0 => 1,
        1 => 2,
    };
}
"#,
        "E0091",
    );

    // Duplicate/unreachable pattern rejected
    check_err_code(
        r#"
enum Mode: u8 { Off, Read }
fn bad(m: Mode) -> u8 {
    return match m {
        Mode::Off => 0,
        Mode::Read => 1,
        _ => 2,
    };
}
"#,
        "E0092",
    );

    // Inverted range rejected
    check_err_code(
        r#"
fn bad(x: u8) -> u8 {
    return match x {
        9..=0 => 1,
        _ => 0,
    };
}
"#,
        "E0093",
    );
}

#[test]
fn named_asm_operands_validation_and_ir() {
    let ir = check_ok(
        r#"
fn read_csr_and_add(x: u64) -> u64 {
    let mut hart: u64 = 0;
    asm("csrr {h}, mhartid", h = out(reg) hart);
    let mut acc: u64 = x;
    asm("addi {a}, {a}, {k}", a = inout(reg) acc, k = in(imm) 7, clobber("memory"));
    let mut out1: u64 = 0;
    let mut out2: u64 = 0;
    asm("mv {a}, {src}; addi {b}, {src}, 1", a = lateout(reg) out1, b = out(reg) out2, src = in(reg) acc);
    return hart + out1 + out2;
}

fn rdtime_poll() {
    wait read_csr_and_add(1) > 0;
}
"#,
    );
    assert!(ir.contains("\"csrr $0, mhartid\", \"=&r\"()"));
    assert!(ir.contains("\"addi $0, $0, $1\", \"=r,i,0,~{memory}\"(i64 7, i64"));
    assert!(ir.contains("call { i64, i64 } asm sideeffect"));

    // Unknown placeholder rejected
    check_err_code(
        r#"
fn bad() {
    let mut x: u64 = 0;
    asm("csrr {typo}, mhartid", h = out(reg) x);
}
"#,
        "E0313",
    );

    // Non-constant in(imm) rejected
    check_err_code(
        r#"
fn bad(k: u64) {
    let mut x: u64 = 0;
    asm("addi {x}, {x}, {k}", x = inout(reg) x, k = in(imm) k);
}
"#,
        "E0312",
    );

    // Immutable out(reg) target rejected
    check_err_code(
        r#"
fn bad() {
    let x: u64 = 0;
    asm("csrr {h}, mhartid", h = out(reg) x);
}
"#,
        "E0061",
    );

    // @naked with asm operands rejected
    check_err_code(
        r#"
@naked
fn bad() -> ! {
    asm("mv t0, {x}", x = in(reg) 1 as u64, options(noreturn));
}
"#,
        "E0301",
    );
}

#[test]
fn checked_wrapping_and_saturating_arithmetic_ir() {
    let checked_ir = check_ok(
        r#"
fn checked_ops(a: u32, b: u32, s: i16, t: i16) -> u32 {
    let x: u32 = a + b;
    let y: i16 = s - t;
    let z: i16 = -y;
    let d: u32 = x / b;
    return d + (z as u32);
}
"#,
    );
    assert!(checked_ir.contains("@llvm.uadd.with.overflow.i32"));
    assert!(checked_ir.contains("@llvm.ssub.with.overflow.i16"));
    assert!(checked_ir.contains("call void @llvm.trap()"));

    let wrap_ir = check_ok(
        r#"
fn wrap_only(a: u32, b: u32) -> u32 {
    let mut x: u32 = a +% b;
    x -%= 1;
    x *%= 3;
    return (x +% a) -% (b *% 2);
}
"#,
    );
    assert!(!wrap_ir.contains("@llvm.trap()"));
    assert!(!wrap_ir.contains("with.overflow"));

    let sat_ir = check_ok(
        r#"
fn sat_ops(a: u8, b: u8, s: i8, t: i8) -> u8 {
    let mut u: u8 = a +| b;
    u -|= 5;
    u *|= 2;
    let mut k: i8 = s -| t;
    k +|= 10;
    k *|= -3;
    return u +| (k as u8);
}
"#,
    );
    assert!(sat_ir.contains("@llvm.uadd.sat.i8"));
    assert!(sat_ir.contains("@llvm.usub.sat.i8"));
    assert!(sat_ir.contains("@llvm.sadd.sat.i8"));
    assert!(sat_ir.contains("@llvm.ssub.sat.i8"));
    assert!(sat_ir.contains("@llvm.umul.with.overflow.i8"));
    assert!(sat_ir.contains("@llvm.smul.with.overflow.i8"));
    assert!(!sat_ir.contains("@llvm.trap()"));
}

#[test]
fn atomics_types_methods_and_target_guards() {
    let ir = check_ok(
        r#"
struct Meta {
    head: AtomicUsize,
    tail: AtomicUsize,
}

static TICKS: AtomicU64 = 0;
static READY: AtomicBool = false;
static FLAGS: AtomicU32 = 0;
static META: Meta = Meta { head: 0, tail: 0 };

fn exercise() -> u64 {
    TICKS.store(10);
    let prev: u64 = TICKS.add(5);
    let _ = TICKS.sub(1);
    let ok: bool = TICKS.cas(14, 20);
    let _ = FLAGS.or(0x0f);
    let _ = FLAGS.and(0x03);
    let _ = META.head.add(1);
    READY.store(ok);
    wait READY.load();
    let _ = READY.swap(false);
    return prev + TICKS.load();
}
"#,
    );
    assert!(ir.contains("@TICKS = dso_local global i64 zeroinitializer, align 8"));
    assert!(ir.contains("@READY = dso_local global i8 zeroinitializer, align 1"));
    assert!(ir.contains("@META = dso_local global %struct.Meta zeroinitializer"));
    assert!(ir.contains("load atomic i64, ptr @TICKS acquire, align 8"));
    assert!(ir.contains("store atomic i64 10, ptr @TICKS release, align 8"));
    assert!(ir.contains("atomicrmw add ptr @TICKS, i64 5 acq_rel, align 8"));
    assert!(ir.contains("cmpxchg ptr @TICKS, i64 14, i64 20 acq_rel acquire, align 8"));
    assert!(ir.contains("atomicrmw xchg ptr @READY, i8 "));
    assert!(ir.contains("acq_rel, align 1"));

    // static mut on atomic rejected
    check_err_code(
        r#"
static mut BAD: AtomicU64 = 0;
"#,
        "E0606",
    );

    // integer-only atomic method on AtomicBool rejected
    check_err_code(
        r#"
static B: AtomicBool = false;
fn bad() { let _ = B.add(1); }
"#,
        "E0607",
    );

    // AtomicU64 rejected on 32-bit arm-cortex-m4 (prevents __atomic_*_8 libcalls)
    let cm4 = BoardProfile::arm_cortex_m4();
    let err = check_source("cm4.mantle", "static BIG: AtomicU64 = 0;\n", &cm4)
        .expect_err("expected E0605 on 32-bit target");
    assert!(
        err.items().iter().any(|d| d.code == "E0605"),
        "expected E0605, got {:?}",
        err.items()
    );

    // AtomicU32 / AtomicBool / AtomicUsize allowed on 32-bit arm-cortex-m4
    let cm4_ok = check_source(
        "cm4.mantle",
        r#"
static CNT: AtomicU32 = 0;
static FLAG: AtomicBool = false;
fn bump() -> u32 {
    FLAG.store(true);
    return CNT.add(1);
}
"#,
        &cm4,
    )
    .expect("expected 32-bit atomics to succeed on Cortex-M4");
    assert!(
        cm4_ok
            .llvm_ir
            .contains("atomicrmw add ptr @CNT, i32 1 acq_rel, align 4")
    );
}

#[test]
fn irq_shared_state_policy2_and_critical_guards() {
    // 1. Main-vs-IRQ unguarded access rejected (follows asm `tail kmain` from @entry)
    check_err_code(
        r#"
static mut COUNT: u32 = 0;

@irq
fn timer_isr() {
    COUNT += 1;
}

@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain", options(noreturn));
}

fn kmain() -> ! {
    let x: u32 = COUNT;
    let _ = x;
    loop { asm("wfi"); }
}
"#,
        "E0601",
    );

    // 2. Guarding main with `critical { ... }` passes (single owning @irq needs no `critical`),
    //    and early `return` inside `critical` restores mstatus!
    let ir = check_ok(
        r#"
static mut COUNT: u32 = 0;

@irq
fn timer_isr() {
    COUNT += 1;
}

fn read_count() -> u32 {
    critical {
        if COUNT == 0 {
            return 0;
        }
        return COUNT;
    }
}

@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain", options(noreturn));
}

fn kmain() -> ! {
    let _ = read_count();
    loop { asm("wfi"); }
}
"#,
    );
    assert!(ir.contains("csrrci $0, mstatus, 8"));
    assert!(ir.contains("csrw mstatus, $0"));

    // 3. Helper called ONLY from inside `critical` passes
    check_ok(
        r#"
static mut COUNT: u32 = 0;

@irq
fn timer_isr() {
    COUNT += 1;
}

fn inc_inner() {
    COUNT += 1;
}

fn main_step() {
    critical {
        inc_inner();
    }
}
"#,
    );

    // 4. Policy 2: two distinct @irq handlers sharing a written static mut require `critical`
    check_err_code(
        r#"
static mut LOG: u32 = 0;

@irq
fn uart_isr() {
    LOG += 1;
}

@irq
fn timer_isr() {
    LOG += 2;
}
"#,
        "E0601",
    );

    // Guarding both @irq handlers passes Policy 2
    check_ok(
        r#"
static mut LOG: u32 = 0;

@irq
fn uart_isr() {
    critical { LOG += 1; }
}

@irq
fn timer_isr() {
    critical { LOG += 2; }
}
"#,
    );

    // 5. @allow(irq_race) opt-out works
    check_ok(
        r#"
@allow(irq_race)
static mut SPSC: u32 = 0;

@irq
fn isr() { SPSC += 1; }

fn poll() -> u32 { return SPSC; }
"#,
    );

    // 6. Unbounded `wait` inside `critical` rejected as deadlock (E0603)
    check_err_code(
        r#"
mmio Dev @ 0x1000_0000 {
    sr: ro u8 @ 0x00 { ready: bit 0 },
}
fn bad() {
    critical {
        wait Dev.sr.ready;
    }
}
"#,
        "E0603",
    );

    // 7. Pointer to IRQ-shared static cannot escape `critical` block (E0604)
    check_err_code(
        r#"
static mut SHARED: u32 = 0;

@irq
fn isr() { SHARED += 1; }

fn bad_escape() -> *u32 {
    critical {
        return &mut SHARED;
    }
}
"#,
        "E0604",
    );

    check_err_code(
        r#"
static mut SHARED: u32 = 0;

@irq
fn isr() { SHARED += 1; }

fn bad_outer_assign() {
    let mut leaked: *u32 = 0 as *u32;
    critical {
        leaked = &mut SHARED;
    }
    *leaked = 9;
}
"#,
        "E0604",
    );
}

#[test]
fn parameterized_mmio_and_register_arrays_safety_and_ir() {
    let ir = check_ok(
        r#"
mmio Uart {
    rbr: ro u8 @ 0x00,
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 {
        data_ready: bit 0,
        tx_empty: bit 5,
    },
}

mmio Plic {
    priority: rw [u32; 1024] @ 0x0000,
    pending:  ro [u32; 32]   @ 0x1000,
    ch_ctrl:  rw [u32; 8]    @ 0x3000 stride 0x14 {
        enable: bit 0,
    },
}

const Uart0: Uart = Uart @ 0x1000_0000;
const Plic0: Plic = Plic @ 0x0C00_0000;

fn uart_putc(u: Uart, c: u8) {
    wait u.lsr.tx_empty;
    u.thr = c;
}

fn demo(bar: usize, irq: usize, ch: usize) -> usize {
    let dyn_u: Uart = Uart @ bar;
    uart_putc(Uart0, 'A');
    uart_putc(dyn_u, 'B');
    let dyn_p: Plic = Plic @ bar;
    Plic0.priority[10] = 5;
    dyn_p.priority[irq] = 3;
    Plic0.ch_ctrl[ch].enable = true;
    wait Plic0.pending[0] != 0;
    return Plic0.priority.len;
}
"#,
    );
    assert!(ir.contains("call void @llvm.trap()"));
    assert!(ir.contains("load volatile i8"));
    assert!(ir.contains("store volatile i32 5"));

    // SVD <dim> / <dimIncrement> emits register arrays
    let svd_dim = r#"
<device>
  <peripherals>
    <peripheral>
      <name>NVIC</name>
      <baseAddress>0xE000E100</baseAddress>
      <registers>
        <register>
          <name>ISER%s</name>
          <dim>8</dim>
          <dimIncrement>4</dimIncrement>
          <addressOffset>0x00</addressOffset>
          <size>32</size>
          <access>read-write</access>
        </register>
        <register>
          <name>CH_CTRL[%s]</name>
          <dim>4</dim>
          <dimIncrement>0x14</dimIncrement>
          <addressOffset>0x40</addressOffset>
          <size>32</size>
          <access>read-write</access>
        </register>
      </registers>
    </peripheral>
  </peripherals>
</device>
"#;
    let generated = mantle::svd::svd_to_mantle(svd_dim).expect("svd dim gen failed");
    assert!(generated.contains("mmio NVIC @ 0xE000E100 {"));
    assert!(generated.contains("iser: rw [u32; 8] @ 0x00,"));
    assert!(generated.contains("ch_ctrl: rw [u32; 4] @ 0x40 stride 0x14,"));
    check_ok(&format!(
        "{generated}\nfn f() {{ NVIC.iser[0] = 1; NVIC.ch_ctrl[2] = 7; }}\n"
    ));

    // Misaligned const MMIO base rejected (E0106)
    check_err_code(
        r#"
mmio Dev { r: rw u32 @ 0x00 }
const Bad: Dev = Dev @ 0x1000_0002;
"#,
        "E0106",
    );

    // Accessing register directly on reusable MMIO type rejected (E0118)
    check_err_code(
        r#"
mmio Uart { thr: wo u8 @ 0x00 }
fn bad() { Uart.thr = 65; }
"#,
        "E0118",
    );

    // Using singleton MMIO block as a type rejected (E0116)
    check_err_code(
        r#"
mmio Power @ 0x0010_0000 { finisher: wo u32 @ 0x00 }
fn bad(p: Power) { p.finisher = 1; }
"#,
        "E0116",
    );

    // Compile-time out-of-bounds literal index rejected (E0115)
    check_err_code(
        r#"
mmio Plic @ 0x0C00_0000 { priority: rw [u32; 16] @ 0x00 }
fn bad() { Plic.priority[16] = 1; }
"#,
        "E0115",
    );

    // Unaligned / too-small stride rejected (E0106)
    check_err_code(
        r#"
mmio Plic @ 0x0C00_0000 { priority: rw [u32; 4] @ 0x00 stride 2 }
"#,
        "E0106",
    );

    // Overlapping array register range rejected (E0107)
    check_err_code(
        r#"
mmio Plic @ 0x0C00_0000 {
    priority: rw [u32; 4] @ 0x00,
    clash: rw u32 @ 0x08,
}
"#,
        "E0107",
    );

    // Taking & of register array element or handle register rejected (E0114)
    check_err_code(
        r#"
mmio Plic @ 0x0C00_0000 { priority: rw [u32; 4] @ 0x00 }
fn bad() -> *const u32 { return &Plic.priority[0]; }
"#,
        "E0114",
    );
}

#[test]
fn irq_priority_attribute_parsing_and_validation() {
    let ir = check_ok(
        r#"
@irq(priority = 1)
fn fast_isr() {}

@irq(priority = 2)
fn slow_isr() {}

@irq
fn default_isr() {}
"#,
    );
    assert!(ir.contains("define dso_local void @fast_isr() #4 section \".text.irq\" align 4"));
    assert!(ir.contains("define dso_local void @slow_isr() #4 section \".text.irq\" align 4"));
    assert!(ir.contains("define dso_local void @default_isr() #4 section \".text.irq\" align 4"));

    // Unknown option on @irq rejected
    check_err_code(
        r#"
@irq(level = 1)
fn bad_isr() {}
"#,
        "E0026",
    );
}

#[test]
fn turnkey_auto_reset_cortex_m_vectors_qemu_args_and_flash_manifest() {
    use mantle::project::load_manifest;
    use mantle::qemu::qemu_args;
    use std::path::Path;

    let src = r#"
static mut BSS_COUNTER: u32 = 0;

@irq(vector = "systick", priority = 1)
fn my_systick() {}

@irq(vector = "irq0", priority = 2)
fn my_uart_rx() {}

@irq(vector = 18, priority = 2)
fn my_timer() {}

@entry
fn kmain() -> ! {
    let _ = BSS_COUNTER;
    loop {
        asm("wfi");
    }
}
"#;

    // 1. Cortex-M4 emits __mantle_reset (.data + .bss), __mantle_default_irq, and 19-slot @__mantle_vectors
    let cm4 = BoardProfile::arm_cortex_m4();
    let cm4_ir = check_source("cm4_vec.mantle", src, &cm4)
        .expect("cm4 vector table check failed")
        .llvm_ir;
    assert!(cm4_ir.contains("define dso_local void @__mantle_reset() #1 section \".text.entry\""));
    assert!(cm4_ir.contains("__data_load"));
    assert!(cm4_ir.contains("__bss_start"));
    assert!(cm4_ir.contains("bl kmain"));
    assert!(cm4_ir.contains("@__stack_top = external global [0 x i8]"));
    assert!(
        cm4_ir.contains("define dso_local void @__mantle_default_irq() #0 section \".text.irq\"")
    );
    assert!(cm4_ir.contains(
        "@__mantle_vectors = dso_local constant [19 x ptr] [ptr @__stack_top, ptr @__mantle_reset,"
    ));
    assert!(cm4_ir.contains("ptr @my_systick, ptr @my_uart_rx, ptr @__mantle_default_irq, ptr @my_timer], section \".vectors\", align 4"));

    // 2. RISC-V non-naked @entry emits __mantle_reset with la sp / .bss zero / tail kmain (no .vectors)
    let rv = BoardProfile::riscv64_qemu_virt();
    let rv_ir = check_source("rv_boot.mantle", src, &rv)
        .expect("rv auto-reset failed")
        .llvm_ir;
    assert!(rv_ir.contains("define dso_local void @__mantle_reset() #1 section \".text.entry\""));
    assert!(rv_ir.contains("la sp, __stack_top"));
    assert!(rv_ir.contains("tail kmain"));
    assert!(!rv_ir.contains("__data_load"));
    assert!(!rv_ir.contains("@__mantle_vectors"));

    // 3. AArch64 non-naked @entry emits __mantle_reset with adrp/mov sp/b kmain
    let aa64 = BoardProfile::aarch64_qemu_virt();
    let aa64_ir = check_source("aa64_boot.mantle", src, &aa64)
        .expect("aarch64 auto-reset failed")
        .llvm_ir;
    assert!(aa64_ir.contains("define dso_local void @__mantle_reset() #1 section \".text.entry\""));
    assert!(aa64_ir.contains("adrp x0, __stack_top"));
    assert!(aa64_ir.contains("mov sp, x0"));
    assert!(aa64_ir.contains("b kmain"));

    // 4. Explicit @entry @naked skips __mantle_reset
    let naked_ir = check_ok(
        r#"
@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; j .", options(noreturn));
}
"#,
    );
    assert!(!naked_ir.contains("@__mantle_reset"));
    assert!(naked_ir.contains("define dso_local void @_start() #1 section \".text.entry\""));

    // 5. Validation errors: reserved slots 0/1 (E0306), duplicate vector slot (E0307), unknown name (E0027)
    check_err_code("@irq(vector = 0)\nfn bad0() {}\n", "E0306");
    check_err_code("@irq(vector = 1)\nfn bad1() {}\n", "E0306");
    check_err_code(
        r#"
@irq(vector = "systick")
fn a() {}
@irq(vector = 15)
fn b() {}
"#,
        "E0307",
    );
    check_err_code("@irq(vector = \"not_a_vec\")\nfn badn() {}\n", "E0027");

    // 6. Per-board QEMU args
    let elf = Path::new("/tmp/test.elf");
    let rv_args = qemu_args(&rv, elf);
    assert!(rv_args.contains(&"-bios".to_owned()));
    assert!(!rv_args.contains(&"-cpu".to_owned()));

    let aa64_args = qemu_args(&aa64, elf);
    assert!(!aa64_args.contains(&"-bios".to_owned()));
    assert!(aa64_args.windows(2).any(|w| w == ["-cpu", "cortex-a53"]));

    let cm4_qemu =
        BoardProfile::from_name("arm-cortex-m4-qemu").expect("arm-cortex-m4-qemu profile");
    assert_eq!(cm4_qemu.flash_origin, Some(0x0000_0000));
    assert_eq!(cm4_qemu.ram_origin, 0x2000_0000);
    let cm4_args = qemu_args(&cm4_qemu, elf);
    assert!(!cm4_args.contains(&"-bios".to_owned()));
    assert!(cm4_args.windows(2).any(|w| w == ["-machine", "mps2-an386"]));
    assert!(cm4_args.windows(2).any(|w| w == ["-cpu", "cortex-m4"]));

    // 7. mantle.toml [memory].flash override parsing
    let dir = std::env::temp_dir().join("mantle_test_flash_manifest");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest_path = dir.join("mantle.toml");
    std::fs::write(
        &manifest_path,
        r#"
[package]
name = "cm4_app"
entry = "src/main.mantle"

[target]
board = "arm-cortex-m4"

[memory]
flash = { origin = 0x0800_4000, length = "256K" }
ram = { origin = 0x2000_0000, length = "64K" }
stack = "8K"
"#,
    )
    .unwrap();
    let m = load_manifest(&manifest_path).expect("manifest parse failed");
    assert_eq!(m.board.flash_origin, Some(0x0800_4000));
    assert_eq!(m.board.flash_length, Some(256 * 1024));
    assert_eq!(m.board.ram_origin, 0x2000_0000);
    assert_eq!(m.board.ram_length, 64 * 1024);
    assert_eq!(m.board.stack_size, 8 * 1024);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_attr_assert_builtins_and_gdb_args() {
    use mantle::qemu::qemu_args_with_gdb;
    use std::path::Path;

    let ir = check_ok(
        r#"
@test
fn test_math() {
    let x: u32 = 2 + 2;
    assert(x == 4);
    assert_eq(x, 4);
}
"#,
    );
    // In normal (non-test) builds, assert failure lowers to @llvm.trap()
    assert!(ir.contains("call void @llvm.trap()"));

    // Invalid @test signatures rejected (E0308)
    check_err_code("@test\nfn bad_param(x: u32) {}\n", "E0308");
    check_err_code("@test\nfn bad_ret() -> u32 { return 1; }\n", "E0308");
    check_err_code("@test\n@irq\nfn bad_combo() {}\n", "E0308");

    // Invalid assert / assert_eq rejected
    check_err_code("fn f() { assert(123); }\n", "E0070");
    check_err_code("fn f() { assert_eq(1 as u8, 1 as u32); }\n", "E0070");
    check_err_code("fn f() { assert(); }\n", "E0053");

    // GDB args include -s -S
    let rv = BoardProfile::riscv64_qemu_virt();
    let gdb_args = qemu_args_with_gdb(&rv, Path::new("/tmp/fw.elf"), true);
    assert!(gdb_args.contains(&"-s".to_owned()));
    assert!(gdb_args.contains(&"-S".to_owned()));
}

#[test]
fn extern_static_linker_symbols_and_volatile_dma_pointers() {
    let ir = check_ok(
        r#"
extern static __bss_start: u8;
extern static __bss_end: u8;
extern static __stack_top: u8;

struct DmaDesc {
    addr: u64,
    len: u32,
    flags: u32,
}

static mut RING: [DmaDesc; 4] = [DmaDesc { addr: 0, len: 0, flags: 0 }; 4];

fn desc_ready(d: *const volatile DmaDesc) -> bool {
    return d.flags != 0;
}

fn dma_demo(buf_addr: usize) -> u32 {
    let bss_len: usize = (&__bss_end as usize) - (&__bss_start as usize);
    let _ = (&__stack_top as usize) + bss_len;

    let ring: *volatile DmaDesc = &mut RING[0] as *volatile DmaDesc;
    ring[0].addr = buf_addr as u64;
    ring[0].len = 16;
    ring[0].flags = 1;

    // Volatile DMA reads satisfy `wait` (both direct and via helper)
    wait ring[0].flags != 0;
    wait desc_ready(&ring[0]);

    // Raw pointer slicing produces []volatile u8
    let dma_rx: []volatile u8 = (buf_addr as *volatile u8)[0..16];
    let mut sum: u32 = 0;
    for b in dma_rx {
        sum += b as u32;
    }
    return sum + ring[0].len;
}
"#,
    );
    assert!(ir.contains("@__bss_start = external global i8"));
    assert!(ir.contains("@__bss_end = external global i8"));
    assert!(ir.contains("@__stack_top = external global i8"));
    assert!(ir.contains("store volatile i64"));
    assert!(ir.contains("store volatile i32"));
    assert!(ir.contains("load volatile i32"));
    assert!(ir.contains("load volatile i8"));

    // Cannot silently drop `volatile` from *volatile T -> *T or []volatile T -> []T
    check_err_code(
        r#"
fn bad(p: *volatile u32) -> *u32 {
    return p;
}
"#,
        "E0073",
    );
    check_err_code(
        r#"
fn bad(s: []volatile u8) -> []u8 {
    return s;
}
"#,
        "E0073",
    );

    // Cannot mutate through *const volatile T or []const volatile T
    check_err_code(
        r#"
fn bad(p: *const volatile u32) {
    *p = 1;
}
"#,
        "E0061",
    );

    // Taking & of volatile place preserves volatile (cannot assign to *const T)
    check_err_code(
        r#"
struct D { x: u32 }
fn bad(p: *volatile D) -> *const u32 {
    return &p.x;
}
"#,
        "E0073",
    );

    // Slicing a raw pointer without upper bound rejected (E0502)
    check_err_code(
        r#"
fn bad(p: *volatile u8) -> []volatile u8 {
    return p[0..];
}
"#,
        "E0502",
    );
}

#[test]
fn formatter_idempotency_and_lsp_diagnostics_hover_definition_format() {
    use mantle::fmt::format_source;
    use mantle::lsp::{JsonVal, LspServer, parse_json};

    // 1. Formatter normalizes indentation, spacing, comments, and is idempotent
    let messy = "mmio Uart0@0x1000_0000{\nthr:wo u8@0x00, // tx\nlsr:ro u8@0x05{tx_empty:bit 5,},\n}\n\n\n@entry\nfn kmain()->!{\nlet mut x:u32=1+2*3;\nif x==7{\nUart0.thr=(x&0xff)as u8;\n}\nloop{\nasm(\"wfi\");\n}\n}\n";
    let once = format_source(messy).expect("format failed");
    let twice = format_source(&once).expect("second format failed");
    assert_eq!(once, twice, "formatter must be idempotent");
    assert!(once.contains("mmio Uart0 @ 0x1000_0000 {"), "{once}");
    assert!(once.contains("    thr: wo u8 @ 0x00, // tx"), "{once}");
    assert!(once.contains("fn kmain() -> ! {"), "{once}");
    assert!(once.contains("    let mut x: u32 = 1 + 2 * 3;"), "{once}");
    assert!(
        once.contains("        Uart0.thr = (x & 0xff) as u8;"),
        "{once}"
    );

    // Formatted code still passes full Mantle typechecking!
    let _ = check_ok(&once);

    // Every example file in `examples/` formats cleanly and idempotently
    for entry in std::fs::read_dir("examples").unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) == Some("mantle") {
            let src = std::fs::read_to_string(&path).unwrap();
            let f1 = format_source(&src).expect("example format failed");
            let f2 = format_source(&f1).expect("example second format failed");
            assert_eq!(f1, f2, "non-idempotent formatting on {}", path.display());
        }
    }

    // 2. LSP server: initialize -> didOpen (error E0102) -> didChange (fixed) -> hover -> definition -> formatting
    let mut server = LspServer::default();
    let init_req =
        parse_json(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#).unwrap();
    let (resps, exit) = server.handle_message(&init_req);
    assert!(!exit);
    assert_eq!(resps.len(), 1);
    assert_eq!(
        resps[0]
            .get("result")
            .and_then(|r| r.get("capabilities"))
            .and_then(|c| c.get("hoverProvider")),
        Some(&JsonVal::Bool(true))
    );

    let uri = "file:///tmp/lsp_demo.mantle";
    let bad_src = "mmio Uart0 @ 0x1000_0000 {\n    thr: wo u8 @ 0x00,\n    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },\n}\nfn bad() -> u8 {\n    return Uart0.thr;\n}\n";
    let open_msg = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("method".into(), JsonVal::Str("textDocument/didOpen".into())),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![
                    ("uri".into(), JsonVal::Str(uri.into())),
                    ("text".into(), JsonVal::Str(bad_src.into())),
                ]),
            )]),
        ),
    ]);
    let (diags_resps, _) = server.handle_message(&open_msg);
    let diag_str = diags_resps[0].serialize();
    assert!(
        diag_str.contains("E0102"),
        "expected E0102 diagnostic: {diag_str}"
    );

    let good_src = "mmio Uart0 @ 0x1000_0000 {\n    thr: wo u8 @ 0x00,\n    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },\n}\nfn putc(c: u8) {\n    wait Uart0.lsr.tx_empty;\n    Uart0.thr = c;\n}\n";
    let change_msg = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        (
            "method".into(),
            JsonVal::Str("textDocument/didChange".into()),
        ),
        (
            "params".into(),
            JsonVal::Obj(vec![
                (
                    "textDocument".into(),
                    JsonVal::Obj(vec![("uri".into(), JsonVal::Str(uri.into()))]),
                ),
                (
                    "contentChanges".into(),
                    JsonVal::Arr(vec![JsonVal::Obj(vec![(
                        "text".into(),
                        JsonVal::Str(good_src.into()),
                    )])]),
                ),
            ]),
        ),
    ]);
    let (clean_resps, _) = server.handle_message(&change_msg);
    assert!(
        clean_resps[0].serialize().contains("\"diagnostics\":[]"),
        "expected zero diagnostics after fix: {}",
        clean_resps[0].serialize()
    );

    // Hardware-aware hover on `Uart0.lsr` (line 5, char 16 -> inside `lsr`)
    let hover_req = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("id".into(), JsonVal::Num(2)),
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
                        ("line".into(), JsonVal::Num(5)),
                        ("character".into(), JsonVal::Num(16)),
                    ]),
                ),
            ]),
        ),
    ]);
    let (hover_resps, _) = server.handle_message(&hover_req);
    let hover_str = hover_resps[0].serialize();
    assert!(
        hover_str.contains("0x10000005") && hover_str.contains("tx_empty"),
        "expected hardware address & bitfield hover: {hover_str}"
    );

    // Go-to-definition on `Uart0.lsr` jumps to line 2 (register declaration)
    let def_req = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("id".into(), JsonVal::Num(3)),
        (
            "method".into(),
            JsonVal::Str("textDocument/definition".into()),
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
                        ("line".into(), JsonVal::Num(5)),
                        ("character".into(), JsonVal::Num(16)),
                    ]),
                ),
            ]),
        ),
    ]);
    let (def_resps, _) = server.handle_message(&def_req);
    let def_line = def_resps[0]
        .get("result")
        .and_then(|r| r.get("range"))
        .and_then(|r| r.get("start"))
        .and_then(|s| s.get("line"))
        .and_then(|v| v.as_i64());
    assert_eq!(def_line, Some(2));

    // Document formatting returns a TextEdit
    let fmt_req = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("id".into(), JsonVal::Num(4)),
        (
            "method".into(),
            JsonVal::Str("textDocument/formatting".into()),
        ),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![("uri".into(), JsonVal::Str(uri.into()))]),
            )]),
        ),
    ]);
    let (fmt_resps, _) = server.handle_message(&fmt_req);
    assert!(fmt_resps[0].serialize().contains("newText"));
}

#[test]
fn tier1_bounds_checked_indexing_and_checked_shifts() {
    // Dynamic array/slice indexing emits @llvm.trap()
    let dyn_idx_ir = check_ok(
        r#"
fn dyn_read_write(s: []u8, i: usize, j: usize) -> u8 {
    let mut arr: [u8; 4] = [1, 2, 3, 4];
    arr[i] = s[j];
    s[j] = arr[i];
    return arr[i];
}
"#,
    );
    assert!(dyn_idx_ir.contains("call void @llvm.trap()"));

    // Statically in-bounds literal array index emits ZERO traps
    let static_ok_ir = check_ok(
        r#"
fn const_idx() -> u8 {
    let mut arr: [u8; 4] = [10, 20, 30, 40];
    arr[3] = arr[0];
    return arr[3];
}
"#,
    );
    assert!(!static_ok_ir.contains("@llvm.trap()"));

    // Raw pointer indexing remains unchecked (no length)
    let ptr_idx_ir = check_ok(
        r#"
fn raw_ptr(p: *u8, i: usize) -> u8 {
    p[i] = 7;
    return p[i];
}
"#,
    );
    assert!(!ptr_idx_ir.contains("@llvm.trap()"));

    // Compile-time out-of-bounds array index (read & write) rejected with E0502
    check_err_code(
        r#"
fn bad_read() -> u8 {
    let arr: [u8; 4] = [0; 4];
    return arr[4];
}
"#,
        "E0502",
    );
    check_err_code(
        r#"
fn bad_write() {
    let mut arr: [u8; 4] = [0; 4];
    arr[4] = 1;
}
"#,
        "E0502",
    );

    // Dynamic shifts emit unsigned-ge guard + @llvm.trap()
    let dyn_shift_ir = check_ok(
        r#"
fn dyn_shift(a: u32, sh: u32, s: i16, ssh: i16) -> u32 {
    let x: u32 = a << sh;
    let y: i16 = s >> ssh;
    return x ^ (y as u32);
}
"#,
    );
    assert!(dyn_shift_ir.contains("icmp uge i32"));
    assert!(dyn_shift_ir.contains("icmp uge i16"));
    assert!(dyn_shift_ir.contains("call void @llvm.trap()"));

    // Valid constant shifts emit zero traps
    let const_shift_ir = check_ok(
        r#"
fn const_shift(a: u32, s: i32) -> u32 {
    let x: u32 = a << 31;
    let y: i32 = s >> 31;
    return x ^ (y as u32);
}
"#,
    );
    assert!(!const_shift_ir.contains("@llvm.trap()"));

    // Out-of-bounds constant shifts rejected with E0503
    check_err_code("fn bad_shl(x: u32) -> u32 { return x << 32; }\n", "E0503");
    check_err_code("fn bad_shr(x: u8) -> u8 { return x >> 8; }\n", "E0503");
    check_err_code("fn bad_neg(x: i32) -> i32 { return x >> -1; }\n", "E0503");
}

#[test]
fn tier1_32bit_and_signed_const_eval() {
    let cm4 = BoardProfile::arm_cortex_m4();

    // 32-bit usize range enforced on Cortex-M4
    let ok = check_source(
        "ok32.mantle",
        r#"
const MAX32: usize = 0xFFFF_FFFF;
const NEG_DIV: i32 = -10 / 3;
const NEG_REM: i32 = -10 % 3;
const NEG_SHR: i32 = -8 >> 1;
const NEG_SAT: i8 = -100 -| 50;
fn f() -> i32 {
    let _ = MAX32;
    let _ = NEG_SAT;
    return NEG_DIV +% NEG_REM +% NEG_SHR;
}
"#,
        &cm4,
    )
    .expect("32-bit and signed const eval should succeed");
    // -10/3 == -3, -10%3 == -1, -8>>1 == -4
    assert!(ok.llvm_ir.contains("-3") || ok.llvm_ir.contains("4294967293"));
    assert!(ok.llvm_ir.contains("-4") || ok.llvm_ir.contains("4294967292"));

    // 64-bit value does NOT fit in 32-bit usize on Cortex-M4
    let err = check_source(
        "bad32.mantle",
        "const TOO_BIG: usize = 0x1_0000_0000;\n",
        &cm4,
    )
    .expect_err("expected E0041 for 64-bit usize on 32-bit target");
    assert!(err.items().iter().any(|d| d.code == "E0041"));

    // Out-of-bounds const shift rejected with E0042
    check_err_code("const BAD_SH: u32 = 1 << 32;\n", "E0042");

    // 32-bit usize match pattern bounds enforced on Cortex-M4
    let err_match = check_source(
        "bad_match32.mantle",
        r#"
fn m(x: usize) -> u32 {
    return match x {
        0x1_0000_0000 => 1,
        _ => 0,
    };
}
"#,
        &cm4,
    )
    .expect_err("expected E0041 for >u32::MAX match pattern on 32-bit usize");
    assert!(err_match.items().iter().any(|d| d.code == "E0041"));
}

#[test]
fn tier1_linker_stack_section_and_multiarch_test_harness_ir() {
    use mantle::ast::Ast;
    use mantle::codegen_llvm::emit_test_llvm_ir;
    use mantle::diag::{Diagnostics, FileMap};
    use mantle::intern::Interner;
    use mantle::lexer::lex_with_offset;
    use mantle::mir::lower;
    use mantle::parser::parse_into;
    use mantle::qemu::qemu_args_for_test;
    use mantle::sema::check;

    // Generated linker scripts bind .stack (NOLOAD) to > RAM
    let rv_ld = BoardProfile::riscv64_qemu_virt().generate_linker_script("__mantle_reset");
    assert!(rv_ld.contains(".stack (NOLOAD) : ALIGN(16)"));
    assert!(rv_ld.contains("} > RAM"));
    let cm4_ld = BoardProfile::arm_cortex_m4().generate_linker_script("__mantle_reset");
    assert!(cm4_ld.contains(".stack (NOLOAD) : ALIGN(16)"));

    // Cortex-M test QEMU args enable semihosting; RISC-V/AArch64 do not require it
    let cm4_q = qemu_args_for_test(
        &BoardProfile::arm_cortex_m4_qemu(),
        std::path::Path::new("t.elf"),
    );
    assert!(cm4_q.iter().any(|a| a == "-semihosting-config"));
    let aa64_q = qemu_args_for_test(
        &BoardProfile::aarch64_qemu_virt(),
        std::path::Path::new("t.elf"),
    );
    assert!(!aa64_q.iter().any(|a| a == "-semihosting-config"));

    // Multi-arch test IR verification
    let src = "@test\nfn t() { let x: u32 = 1; assert_eq(x + 1, 2); }\n";
    for (board, expected_snippets) in [
        (
            BoardProfile::riscv64_qemu_virt(),
            &["csrw mepc", "mret", "__mantle_test_trap_resume"][..],
        ),
        (
            BoardProfile::aarch64_qemu_virt(),
            &["__mantle_test_vectors", "msr vbar_el1", "eret", "hvc #0"][..],
        ),
        (
            BoardProfile::arm_cortex_m4_qemu(),
            &[
                "__mantle_test_trap",
                "str r0, [sp, #24]",
                "bkpt #0xAB",
                "ptr @__mantle_test_trap",
            ][..],
        ),
    ] {
        let mut files = FileMap::new();
        let mut diags = Diagnostics::new();
        let mut interner = Interner::new();
        let mut ast = Ast::new();
        let base = files.add_file("t.mantle", src.to_owned());
        let toks = lex_with_offset(src, base, &mut diags);
        parse_into(
            src,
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
        for snippet in expected_snippets {
            assert!(
                ir.contains(snippet),
                "expected '{}' in {} test IR",
                snippet,
                board.name
            );
        }
    }
}

#[test]
fn tier2_const_exprs_type_aliases_layout_align_and_static_assert() {
    let ir = check_ok(
        r#"
const BUF_WORDS: usize = 4 * 2;
const UART_BASE: u64 = 0x1000_0000;
const LSR_OFF: u64 = 0x04 + 1;
const REG_STRIDE: u64 = 4;

type Byte = u8;
type WordBuf = [u32; BUF_WORDS];

mmio Uart @ UART_BASE {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ LSR_OFF { tx_empty: bit 5 },
    slots: rw [u32; BUF_WORDS] @ 0x10 stride REG_STRIDE,
}

@align(64)
struct CacheLine {
    tag: u32,
    data: [Byte; 16],
}

@align(32)
static mut ALIGNED_BUF: WordBuf = [7; BUF_WORDS];

static_assert(size_of(CacheLine) == 64);
static_assert(align_of(CacheLine) == 64);
static_assert(offset_of(CacheLine, tag) == 0);
static_assert(offset_of(CacheLine, data) == 4);
static_assert(size_of(WordBuf) == 32, "8 u32 words = 32 bytes");

fn f() -> usize {
    static_assert(size_of(u64) == 8);
    let _arr: [u8; BUF_WORDS + 4] = [0; BUF_WORDS + 4];
    let _c = CacheLine { tag: 1, data: [0; 16] };
    Uart.slots[0] = ALIGNED_BUF[0];
    return offset_of(CacheLine, data) + size_of(CacheLine);
}
"#,
    );
    assert!(ir.contains("align 32"), "missing static @align(32):\n{ir}");
    assert!(ir.contains("align 64"), "missing struct @align(64):\n{ir}");

    // Failing static_assert -> E0504
    check_err_code("static_assert(1 + 1 == 3, \"math broken\");\n", "E0504");
    check_err_code("fn f() { static_assert(size_of(u8) == 2); }\n", "E0504");

    // Non-power-of-two @align -> E0027
    check_err_code("@align(3)\nstruct Bad { x: u32 }\n", "E0027");
    check_err_code("@align(0)\nstatic X: u32 = 0;\n", "E0027");

    // Cyclic type alias -> E0038
    check_err_code("type A = B;\ntype B = A;\nfn f(x: A) {}\n", "E0038");

    // Cyclic const -> E0042
    check_err_code("const A: usize = B;\nconst B: usize = A;\n", "E0042");
}

#[test]
fn tier2_range_for_if_expr_and_defer() {
    let ir = check_ok(
        r#"
static mut LOG: u32 = 0;

fn demo(n: u32) -> u32 {
    let mut sum: u32 = 0;
    for i in 0..n {
        sum +%= i;
    }
    for j in 0..=4 {
        sum +%= j as u32;
    }
    let tag: u32 = if sum > 10 {
        100
    } else if sum > 5 {
        50
    } else {
        10
    };
    defer {
        LOG +%= 1;
    }
    defer LOG +%= 2;
    if tag == 50 {
        return tag + 1;
    }
    return tag + sum;
}
"#,
    );
    assert!(ir.contains("define dso_local i32 @demo"));

    // `return` inside `defer` forbidden (E0057)
    check_err_code(
        "fn bad() -> u32 { defer { return 1; } return 0; }\n",
        "E0057",
    );

    // `if` expression without `else` rejected in value position (E0073 / parse)
    check_err_code(
        "fn bad(c: bool) -> u32 { let x: u32 = if c { 1 } else { true }; return x; }\n",
        "E0073",
    );
}

#[test]
fn tier2_tagged_enums_and_impl_methods() {
    let ir = check_ok(
        r#"
struct Pair {
    a: u16,
    b: u16,
}

enum Event {
    Empty,
    Byte(u8),
    Pair(Pair),
}

struct Counter {
    val: u32,
}

impl Counter {
    fn new(start: u32) -> Self {
        return Counter { val: start };
    }

    fn get(&self) -> u32 {
        return self.val;
    }

    fn inc(&mut self, delta: u32) {
        self.val +%= delta;
    }

    fn consume(self) -> u32 {
        return self.val;
    }
}

fn handle(ev: Event) -> u32 {
    let mut c = Counter::new(10);
    c.inc(5);
    let base = c.get();
    let extra = match ev {
        Event::Empty => 0,
        Event::Byte(b) => b as u32,
        Event::Pair(p) => (p.a as u32) + (p.b as u32),
    };
    return base + extra + c.consume();
}
"#,
    );
    assert!(ir.contains("%enum.Event = type"));
    assert!(ir.contains("define dso_local %struct.Counter @Counter__new"));
    assert!(ir.contains("define dso_local i32 @Counter__get"));
    assert!(ir.contains("define dso_local void @Counter__inc"));

    // Non-exhaustive match on tagged enum -> E0091
    check_err_code(
        r#"
enum E { A, B(u8) }
fn bad(e: E) -> u8 {
    return match e {
        E::A => 0,
    };
}
"#,
        "E0091",
    );

    // Calling `&mut self` method on immutable local -> E0061
    check_err_code(
        r#"
struct S { x: u32 }
impl S { fn bump(&mut self) { self.x +%= 1; } }
fn bad() {
    let s = S { x: 0 };
    s.bump();
}
"#,
        "E0061",
    );
}

#[test]
fn tier2_bitfield_structs_and_hw_intrinsics() {
    let ir = check_ok(
        r#"
@bitfield(u32)
struct DmaCtrl {
    enable: bit 0,
    irq_en: bit 1,
    burst: bits 4..=7,
    len: bits 16..=31,
}

static INIT_CTRL: DmaCtrl = DmaCtrl { enable: true, burst: 5, len: 128 };

fn demo(p: *volatile DmaCtrl, x: u32, y: u64) -> u64 {
    let mut c = INIT_CTRL;
    c.irq_en = true;
    c.burst = 9;
    *p = c;
    let r = p.len;
    let a = clz(x) + ctz(x) + popcnt(x) + bswap(x) + bitrev(x) + rotl(x, 3) + rotr(x, 5);
    fence();
    dmb();
    dsb();
    isb();
    return (r as u64) + (a as u64) + clz(y);
}
"#,
    );
    assert!(ir.contains("@llvm.ctlz.i32"));
    assert!(ir.contains("@llvm.cttz.i32"));
    assert!(ir.contains("@llvm.ctpop.i32"));
    assert!(ir.contains("@llvm.bswap.i32"));
    assert!(ir.contains("@llvm.bitreverse.i32"));
    assert!(ir.contains("@llvm.fshl.i32"));
    assert!(ir.contains("@llvm.fshr.i32"));
    assert!(ir.contains("fence seq_cst"));

    // bswap on u8 rejected (needs >= 16-bit integer)
    check_err_code("fn bad(x: u8) -> u8 { return bswap(x); }\n", "E0071");
    // Out-of-range bitfield on @bitfield(u16) rejected
    check_err_code("@bitfield(u16)\nstruct Bad { hi: bit 16 }\n", "E0109");
}

#[test]
fn tier2_extern_fn_should_trap_and_manifest_extra_objects() {
    use mantle::ast::Ast;
    use mantle::codegen_llvm::emit_test_llvm_ir_filtered;
    use mantle::diag::{Diagnostics, FileMap};
    use mantle::intern::Interner;
    use mantle::lexer::lex_with_offset;
    use mantle::mir::lower;
    use mantle::parser::parse_into;
    use mantle::project::load_manifest;
    use mantle::sema::check;

    let ir = check_ok(
        r#"
extern "C" fn c_crc32(ptr: *const u8, len: usize) -> u32;
extern fn asm_delay(cycles: u32);

fn run(buf: []const u8) -> u32 {
    asm_delay(100);
    return c_crc32(&buf[0], buf.len);
}
"#,
    );
    assert!(ir.contains("declare dso_local i32 @c_crc32(ptr, i64)"));
    assert!(ir.contains("declare dso_local void @asm_delay(i32)"));

    // `@test(should_trap)` and filter codegen
    let test_src = r#"
@test
fn t_alpha() { assert(true); }

@test(should_trap)
fn t_beta_trap() {
    let x: u8 = 255;
    let _y = x + 1;
}
"#;
    let mut files = FileMap::new();
    let mut diags = Diagnostics::new();
    let mut interner = Interner::new();
    let mut ast = Ast::new();
    let base = files.add_file("t.mantle", test_src.to_owned());
    let toks = lex_with_offset(test_src, base, &mut diags);
    parse_into(
        test_src,
        base,
        mantle::ast::ModuleId(0),
        &toks,
        &mut interner,
        &mut ast,
        &mut diags,
    );
    let checked = check(&mut ast, &interner, 64, &mut diags);
    assert!(!diags.has_errors());
    let mir = lower(&ast, &checked, &interner);
    let filtered_ir = emit_test_llvm_ir_filtered(
        &mir,
        "riscv64-unknown-none-elf",
        64,
        false,
        None,
        &files,
        Some("beta"),
    );
    assert!(filtered_ir.contains("ptr @t_beta_trap"));
    assert!(!filtered_ir.contains("ptr @t_alpha"));
    assert!(filtered_ir.contains("NO_TRAP"));

    // Manifest `extra_objects` / `libs` parsing
    let dir = std::env::temp_dir().join("mantle_test_extra_objs_manifest");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest_path = dir.join("mantle.toml");
    std::fs::write(
        &manifest_path,
        r#"
[package]
name = "ffi_app"
entry = "main.mantle"

[target]
board = "riscv64-qemu-virt-fp"

[build]
extra_objects = ["vendor/crc.o"]
libs = ["vendor/libmath.a"]
"#,
    )
    .unwrap();
    let m = load_manifest(&manifest_path).expect("manifest parse failed");
    assert_eq!(m.board.name, "riscv64-qemu-virt-fp");
    assert!(m.board.has_fpu);
    assert_eq!(m.extra_objects.len(), 2);
    assert!(m.extra_objects[0].ends_with("vendor/crc.o"));
    assert!(m.extra_objects[1].ends_with("vendor/libmath.a"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tier2_hardware_fp_no_fp_warnings_32bit_div_and_fmt_lsp() {
    use mantle::fmt::format_source;
    use mantle::lsp::{JsonVal, LspServer};

    let rv_fp = BoardProfile::riscv64_qemu_virt_fp();
    let rv_nofp = BoardProfile::riscv64_qemu_virt();
    let cm4 = BoardProfile::arm_cortex_m4();
    let cm4f = BoardProfile::arm_cortex_m4f();

    // 1. Hardware FP succeeds on riscv64-qemu-virt-fp and generates fadd/fmul/fcmp/sitofp
    let fp_src = r#"
static GAIN: f32 = 1.5;

fn mix(a: f32, b: f64) -> f64 {
    let x: f32 = -a * GAIN + 0.25;
    let y: f64 = (x as f64) / b;
    if y > 0.0 {
        return y;
    }
    return 0.0;
}
"#;
    let fp_ok = check_source("fp.mantle", fp_src, &rv_fp).expect("rv64-fp should accept f32/f64");
    assert!(fp_ok.llvm_ir.contains("fmul float"));
    assert!(fp_ok.llvm_ir.contains("fdiv double"));
    assert!(fp_ok.llvm_ir.contains("fcmp ogt double"));

    // 2. FP rejected on non-FPU riscv64-qemu-virt (E0304)
    let nofp_err =
        check_source("fp.mantle", fp_src, &rv_nofp).expect_err("non-FPU board must reject f32/f64");
    assert!(nofp_err.items().iter().any(|d| d.code == "E0304"));

    // 3. On 32-bit arm-cortex-m4f: f32 succeeds, f64 is rejected (E0304) to prevent soft-float libcalls
    let f32_only = "fn scale(x: f32) -> f32 { return x * 2.5 + 1.0; }\n";
    let cm4f_ok =
        check_source("cm4f.mantle", f32_only, &cm4f).expect("arm-cortex-m4f should accept f32");
    assert!(cm4f_ok.llvm_ir.contains("fmul float"));
    let cm4f_f64_err = check_source(
        "cm4f64.mantle",
        "fn bad(x: f64) -> f64 { return x; }\n",
        &cm4f,
    )
    .expect_err("arm-cortex-m4f must reject f64");
    assert!(cm4f_f64_err.items().iter().any(|d| d.code == "E0304"));

    // 4. `@no_fp` and `@irq` forbid FP even on an FPU board (E0304)
    let no_fp_attr_err = check_source(
        "nofp_attr.mantle",
        "@no_fp\nfn bad() -> u32 { let x: f32 = 1.0; return x as u32; }\n",
        &rv_fp,
    )
    .expect_err("@no_fp must reject float operations");
    assert!(no_fp_attr_err.items().iter().any(|d| d.code == "E0304"));

    let irq_fp_err = check_source(
        "irq_fp.mantle",
        "@irq\nfn isr() { let _x: f32 = 1.5; }\n",
        &rv_fp,
    )
    .expect_err("@irq must reject float operations");
    assert!(irq_fp_err.items().iter().any(|d| d.code == "E0304"));

    // 5. 64-bit integer div/rem on 32-bit target rejected with E0608
    let div64_err = check_source(
        "div64.mantle",
        "fn bad(a: u64, b: u64) -> u64 { return a / b; }\n",
        &cm4,
    )
    .expect_err("64-bit div on 32-bit target must emit E0608");
    assert!(div64_err.items().iter().any(|d| d.code == "E0608"));

    // 6. Warnings W0001 (unused local) & W0002 (w1c RMW) do NOT fail compilation and surface in LSP as severity 2
    let warn_src = r#"
mmio Irq @ 0x1000_0000 {
    status: w1c u32 @ 0x00,
}

fn noisy() {
    let unused_val: u32 = 42;
    let _silenced: u32 = 7;
    Irq.status |= 1;
}
"#;
    let checked_warn = check_source("warn.mantle", warn_src, &rv_nofp)
        .expect("warnings must not fail compilation");
    assert!(checked_warn.diags.has_warnings());
    let codes: Vec<&str> = checked_warn.diags.items().iter().map(|d| d.code).collect();
    assert!(codes.contains(&"W0001"), "expected W0001, got {codes:?}");
    assert!(codes.contains(&"W0002"), "expected W0002, got {codes:?}");
    assert_eq!(
        codes.iter().filter(|&&c| c == "W0001").count(),
        1,
        "_silenced should not trigger W0001"
    );

    // LSP publishes warnings with severity 2
    let mut server = LspServer::default();
    let uri = "file:///tmp/warn_lsp.mantle";
    let open_msg = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("method".into(), JsonVal::Str("textDocument/didOpen".into())),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![
                    ("uri".into(), JsonVal::Str(uri.into())),
                    ("languageId".into(), JsonVal::Str("mantle".into())),
                    ("version".into(), JsonVal::Num(1)),
                    ("text".into(), JsonVal::Str(warn_src.into())),
                ]),
            )]),
        ),
    ]);
    let (resps, _) = server.handle_message(&open_msg);
    let diags = resps[0]
        .get("params")
        .and_then(|p| p.get("diagnostics"))
        .and_then(|d| match d {
            JsonVal::Arr(a) => Some(a),
            _ => None,
        })
        .expect("diagnostics array");
    assert!(
        diags
            .iter()
            .any(|d| d.get("code") == Some(&JsonVal::Str("W0001".into()))
                && d.get("severity") == Some(&JsonVal::Num(2)))
    );

    // 7. Formatter handles Tier 2 syntax (type, impl, defer, static_assert, ranges, floats) idempotently
    let t2_messy = "type Id=u32;\nstatic_assert(size_of(Id)==4);\nstruct S{v:f32}\nimpl S{\nfn f(&self)->f32{\ndefer{}\nfor i in 0..=3{}\nreturn self.v+1.5e-2;\n}\n}\n";
    let f1 = format_source(t2_messy).expect("tier2 format failed");
    let f2 = format_source(&f1).expect("tier2 second format failed");
    assert_eq!(f1, f2);
    assert!(f1.contains("0..=3"), "{f1}");
    assert!(f1.contains("1.5e-2"), "{f1}");
}

#[test]
fn extern_symbol_address_safety_w0003_and_lsp() {
    use mantle::driver::{CompileOptions, check_file_with_options};
    use mantle::fmt::format_source;
    use mantle::lsp::{JsonVal, LspServer};

    let rv = BoardProfile::riscv64_qemu_virt();
    let cm4 = BoardProfile::arm_cortex_m4();

    // 1. Valid built-in linker symbols produce zero warnings and lower to external [0 x i8] + ptrtoint
    let src = r#"
extern symbol __bss_start;
extern symbol __bss_end;
extern symbol __stack_top;

fn layout_info() -> usize {
    // Contextual `symbol` keyword does not reserve `symbol` as an identifier
    let symbol: usize = __bss_end - __bss_start;
    return symbol + __stack_top;
}
"#;
    let out = check_source("sym.mantle", src, &rv).expect("extern symbol check failed");
    assert!(
        !out.diags.has_warnings(),
        "unexpected warnings: {:?}",
        out.diags.items()
    );
    assert!(
        out.llvm_ir
            .contains("@__bss_start = external global [0 x i8]")
    );
    assert!(
        out.llvm_ir
            .contains("@__bss_end = external global [0 x i8]")
    );
    assert!(
        out.llvm_ir
            .contains("@__stack_top = external global [0 x i8]")
    );
    assert!(out.llvm_ir.contains("ptrtoint (ptr @__bss_start to i64)"));

    // 2. Flash-only `__data_load`: clean on arm-cortex-m4 (i32), warns W0003 on RAM-only riscv64-qemu-virt
    let flash_sym_src = "extern symbol __data_load;\nfn f() -> usize { return __data_load; }\n";
    let cm4_out = check_source("flash_sym.mantle", flash_sym_src, &cm4).expect("cm4 __data_load");
    assert!(!cm4_out.diags.has_warnings());
    assert!(
        cm4_out
            .llvm_ir
            .contains("ptrtoint (ptr @__data_load to i32)")
    );
    let rv_out = check_source("ram_sym.mantle", flash_sym_src, &rv).expect("rv __data_load");
    assert!(
        rv_out.diags.items().iter().any(|d| d.code == "W0003"),
        "expected W0003 for __data_load on RAM-only board"
    );

    // 3. Misspelled / custom linker symbol emits W0003 by default, suppressed when custom linker_script is set
    let custom_src =
        "extern symbol __custom_region_start;\nfn f() -> usize { return __custom_region_start; }\n";
    let custom_warn = check_source("custom.mantle", custom_src, &rv).expect("custom symbol");
    assert!(custom_warn.diags.items().iter().any(|d| d.code == "W0003"));

    let dir = std::env::temp_dir().join("mantle_test_extern_sym_custom_ld");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let fpath = dir.join("custom.mantle");
    std::fs::write(&fpath, custom_src).unwrap();
    let default_checked =
        check_file_with_options(&fpath, &CompileOptions::default()).expect("default check");
    assert!(
        default_checked
            .diags
            .items()
            .iter()
            .any(|d| d.code == "W0003")
    );
    let custom_ld_checked = check_file_with_options(
        &fpath,
        &CompileOptions {
            linker_script: Some(dir.join("custom.ld")),
            ..CompileOptions::default()
        },
    )
    .expect("custom ld check");
    assert!(
        !custom_ld_checked.diags.has_warnings(),
        "W0003 should be suppressed when custom linker_script is set"
    );
    let _ = std::fs::remove_dir_all(&dir);

    // 4. Taking `&` or mutating an `extern symbol` is a compile error (E0119)
    check_err_code(
        "extern symbol __bss_start;\nfn bad() -> *const usize { return &__bss_start; }\n",
        "E0119",
    );
    check_err_code(
        "extern symbol __bss_start;\nfn bad() { __bss_start = 0; }\n",
        "E0119",
    );

    // 5. Attributes not supported on `extern symbol` (E0014)
    check_err_code("@no_mangle\nextern symbol __bss_start;\n", "E0014");

    // 6. Formatter idempotency
    let formatted = format_source("extern   symbol   __bss_start;\n").expect("fmt failed");
    assert_eq!(formatted, "extern symbol __bss_start;\n");
    assert_eq!(format_source(&formatted).unwrap(), formatted);

    // 7. LSP publishes W0003 (severity 2), supports hover & go-to-definition
    let mut server = LspServer::default();
    let uri = "file:///tmp/extern_sym_lsp.mantle";
    let lsp_src = "extern symbol __bss_start;\nextern symbol __typo_sym;\nfn f() -> usize {\n    return __bss_start + __typo_sym;\n}\n";
    let open_msg = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("method".into(), JsonVal::Str("textDocument/didOpen".into())),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![
                    ("uri".into(), JsonVal::Str(uri.into())),
                    ("languageId".into(), JsonVal::Str("mantle".into())),
                    ("version".into(), JsonVal::Num(1)),
                    ("text".into(), JsonVal::Str(lsp_src.into())),
                ]),
            )]),
        ),
    ]);
    let (resps, _) = server.handle_message(&open_msg);
    let diags = resps[0]
        .get("params")
        .and_then(|p| p.get("diagnostics"))
        .and_then(|d| match d {
            JsonVal::Arr(a) => Some(a),
            _ => None,
        })
        .expect("diagnostics array");
    assert!(
        diags
            .iter()
            .any(|d| d.get("code") == Some(&JsonVal::Str("W0003".into()))
                && d.get("severity") == Some(&JsonVal::Num(2)))
    );

    // Hover on `__bss_start` (line 3, col 12)
    let hover_req = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("id".into(), JsonVal::Num(2)),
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
                        ("line".into(), JsonVal::Num(3)),
                        ("character".into(), JsonVal::Num(12)),
                    ]),
                ),
            ]),
        ),
    ]);
    let (hres, _) = server.handle_message(&hover_req);
    let hval = hres[0]
        .get("result")
        .and_then(|r| r.get("contents"))
        .and_then(|c| c.get("value"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(hval.contains("extern symbol __bss_start: usize"), "{hval}");

    // Go-to-definition on `__bss_start` -> line 0
    let def_req = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("id".into(), JsonVal::Num(3)),
        (
            "method".into(),
            JsonVal::Str("textDocument/definition".into()),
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
                        ("line".into(), JsonVal::Num(3)),
                        ("character".into(), JsonVal::Num(12)),
                    ]),
                ),
            ]),
        ),
    ]);
    let (dres, _) = server.handle_message(&def_req);
    let def_line = dres[0]
        .get("result")
        .and_then(|r| r.get("range"))
        .and_then(|rg| rg.get("start"))
        .and_then(|st| st.get("line"));
    assert_eq!(def_line, Some(&JsonVal::Num(0)));
}

#[test]
fn tier3_custom_target_toml_runner_and_new_board_profiles() {
    use mantle::project::load_manifest;
    use mantle::qemu::runner_command;
    use std::path::Path;

    // 1. New built-in board profiles
    let rv32 = BoardProfile::from_name("riscv32-esp32c3").expect("riscv32 profile");
    assert_eq!(rv32.ptr_bits, 32);
    assert_eq!(rv32.march.as_deref(), Some("rv32imac"));
    let m0p = BoardProfile::from_name("arm-cortex-m0+").expect("cortex-m0+ profile");
    assert_eq!(m0p.target_triple, "thumbv6m-none-eabi");
    let m33 = BoardProfile::from_name("arm-cortex-m33").expect("cortex-m33 profile");
    assert_eq!(m33.target_triple, "thumbv8m.main-none-eabi");
    let x64 = BoardProfile::from_name("x86_64-freestanding").expect("x86_64 profile");
    assert_eq!(x64.ptr_bits, 64);
    assert!(x64.extra_clang_flags.iter().any(|f| f == "-mno-red-zone"));

    // 2. Custom [target] definitions + runner in mantle.toml
    let dir = std::env::temp_dir().join("mantle_test_tier3_custom_target");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mp = dir.join("mantle.toml");
    std::fs::write(
        &mp,
        r#"
[package]
name = "esp_sensor"
entry = "src/main.mantle"

[target]
triple = "riscv32-unknown-none-elf"
march = "rv32imac"
mabi = "ilp32"
mcmodel = "medany"
irq_hw_frame_bytes = 64
clang_flags = ["-mrelax"]
runner = ["probe-rs", "run", "--chip", "ESP32-C3", "{elf}"]

[memory]
flash = { origin = 0x4200_0000, length = "4M" }
ram = { origin = 0x3FC8_0000, length = "384K" }
stack = "16K"
"#,
    )
    .unwrap();
    let m = load_manifest(&mp).expect("custom target manifest parse failed");
    assert_eq!(m.board.target_triple, "riscv32-unknown-none-elf");
    assert_eq!(m.board.ptr_bits, 32);
    assert_eq!(m.board.irq_hw_frame_bytes, 64);
    assert_eq!(m.board.extra_clang_flags, vec!["-mrelax".to_owned()]);
    let (prog, args) = runner_command(&m.board, Path::new("/tmp/app.elf")).expect("runner");
    assert_eq!(prog, "probe-rs");
    assert_eq!(args, vec!["run", "--chip", "ESP32-C3", "/tmp/app.elf"]);
    let _ = std::fs::remove_dir_all(&dir);

    // 3. AArch64 @irq vector table (VBAR_EL1 + context-save + eret) IR generation
    let aa64 = BoardProfile::aarch64_qemu_virt();
    let aa64_src = r#"
static TICKS: AtomicU64 = 0;

@irq(vector = "irq")
fn on_irq() {
    let _ = TICKS.add(1);
}

@irq(vector = "sync")
fn on_sync() {
    let _ = TICKS.add(10);
}

@entry
fn kmain() -> ! {
    loop {
        asm("wfi");
    }
}
"#;
    let out = check_source("aa64_irq.mantle", aa64_src, &aa64).expect("aarch64 irq check");
    assert!(out.llvm_ir.contains("@__mantle_aarch64_vectors"));
    assert!(out.llvm_ir.contains("align 2048"));
    assert!(out.llvm_ir.contains("msr vbar_el1"));
    assert!(out.llvm_ir.contains("bl on_irq"));
    assert!(out.llvm_ir.contains("bl on_sync"));
    assert!(out.llvm_ir.contains("eret"));
}

#[test]
fn tier3_svd_clusters_enums_interrupts_and_xml_comments() {
    use mantle::svd::svd_to_mantle;

    let xml = r#"
<!-- Device SVD with comments, interrupts, clusters, and enumeratedValues -->
<device>
  <peripherals>
    <peripheral>
      <name>DMA0</name>
      <baseAddress>0x40020000</baseAddress>
      <!-- Interrupt definition -->
      <interrupt>
        <name>DMA0_CH0</name>
        <value>11</value>
      </interrupt>
      <interrupt>
        <name>DMA0_ERR</name>
        <value>12</value>
      </interrupt>
      <registers>
        <register>
          <name>GCR</name>
          <addressOffset>0x00</addressOffset>
          <size>32</size>
          <access>read-write</access>
          <fields>
            <field>
              <name>MODE</name>
              <bitOffset>0</bitOffset>
              <bitWidth>2</bitWidth>
              <enumeratedValues>
                <enumeratedValue><name>Disabled</name><value>0</value></enumeratedValue>
                <enumeratedValue><name>Normal</name><value>1</value></enumeratedValue>
                <enumeratedValue><name>Circular</name><value>2</value></enumeratedValue>
              </enumeratedValues>
            </field>
          </fields>
        </register>
        <!-- Channel cluster array -->
        <cluster>
          <name>CH[%s]</name>
          <dim>4</dim>
          <dimIncrement>0x10</dimIncrement>
          <addressOffset>0x100</addressOffset>
          <register>
            <name>CTRL</name>
            <addressOffset>0x00</addressOffset>
            <size>32</size>
            <access>read-write</access>
            <fields>
              <field><name>EN</name><bitOffset>0</bitOffset><bitWidth>1</bitWidth></field>
            </fields>
          </register>
          <register>
            <name>CNT</name>
            <addressOffset>0x04</addressOffset>
            <size>32</size>
            <access>read-write</access>
          </register>
        </cluster>
      </registers>
    </peripheral>
  </peripherals>
</device>
"#;

    let generated = svd_to_mantle(xml).expect("svd_to_mantle failed");
    assert!(
        generated.contains("const IRQ_DMA0_CH0: u32 = 11;"),
        "{generated}"
    );
    assert!(
        generated.contains("const IRQ_DMA0_ERR: u32 = 12;"),
        "{generated}"
    );
    assert!(
        generated.contains("enum DMA0_GCR_MODE: u8 {"),
        "{generated}"
    );
    assert!(generated.contains("Circular = 0x2,"), "{generated}");
    assert!(
        generated.contains("ch_ctrl: rw [u32; 4] @ 0x100 stride 0x10 {"),
        "{generated}"
    );
    assert!(
        generated.contains("ch_cnt: rw [u32; 4] @ 0x104 stride 0x10,"),
        "{generated}"
    );

    // Generated code must pass full Mantle typechecking cleanly!
    let cm4 = BoardProfile::arm_cortex_m4();
    let _ = check_source("svd_gen.mantle", &generated, &cm4)
        .expect("generated SVD Mantle code must typecheck cleanly");
}

#[test]
fn tier3_formatter_paren_and_bracket_multiline_indentation() {
    use mantle::fmt::format_source;

    let messy = r#"fn demo(
a: u32,
b: u32,
) -> u32 {
let table: [u8; 4] = [
1,
2,
3,
4,
];
asm(
"nop",
clobber("memory"),
);
return a + b + (table[0] as u32);
}
"#;
    let once = format_source(messy).expect("format failed");
    let twice = format_source(&once).expect("second format failed");
    assert_eq!(once, twice, "formatter must be idempotent:\n{once}");
    assert!(
        once.contains("fn demo(\n    a: u32,\n    b: u32,\n) -> u32 {"),
        "{once}"
    );
    assert!(
        once.contains(
            "    let table: [u8; 4] = [\n        1,\n        2,\n        3,\n        4,\n    ];"
        ),
        "{once}"
    );
    assert!(
        once.contains("    asm(\n        \"nop\",\n        clobber(\"memory\"),\n    );"),
        "{once}"
    );
}

#[test]
fn tier3_lsp_completion_symbols_references_inlay_hints_and_unsaved_imports() {
    use mantle::lsp::{JsonVal, LspServer};

    let dir = std::env::temp_dir().join("mantle_test_tier3_lsp_ws");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 1. Auto-detect arm-cortex-m4 (32-bit) from mantle.toml
    std::fs::write(
        dir.join("mantle.toml"),
        "[package]\nname = \"ws\"\nentry = \"main.mantle\"\n[target]\nboard = \"arm-cortex-m4\"\n",
    )
    .unwrap();

    let b_path = dir.join("b.mantle");
    let a_path = dir.join("a.mantle");
    let main_path = dir.join("main.mantle");
    std::fs::write(&b_path, "pub const MAGIC: u32 = 1;\n").unwrap();
    std::fs::write(
        &a_path,
        "import \"b.mantle\";\npub fn get_magic() -> u32 { return MAGIC; }\n",
    )
    .unwrap();

    let main_src = r#"import "a.mantle";

mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 {
        tx_empty: bit 5,
    },
}

enum Mode: u8 {
    Off = 0,
    Fast = 1,
}

struct Counter {
    val: u32,
}

impl Counter {
    fn new() -> Self {
        return Counter { val: 0 };
    }
    fn bump(&mut self) {
        self.val +%= 1;
    }
}

fn demo() -> u32 {
    let mut c = Counter::new();
    let m = Mode::Fast;
    let x = get_magic();
    let _ = m;
    c.bump();
    Uart0.thr = 65;
    let _r = Uart0.lsr.tx_empty;
    return c.val + x;
}
"#;
    std::fs::write(&main_path, main_src).unwrap();

    let mut server = LspServer::default();
    let main_uri = format!("file://{}", main_path.display());
    let b_uri = format!("file://{}", b_path.display());

    // Open main.mantle -> transitive import a.mantle -> b.mantle works with zero errors
    let open_main = JsonVal::Obj(vec![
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
                    ("text".into(), JsonVal::Str(main_src.into())),
                ]),
            )]),
        ),
    ]);
    let (resps, _) = server.handle_message(&open_main);
    let diags = resps[0]
        .get("params")
        .and_then(|p| p.get("diagnostics"))
        .and_then(|d| match d {
            JsonVal::Arr(a) => Some(a),
            _ => None,
        })
        .expect("diagnostics");
    assert!(
        diags.is_empty(),
        "expected clean transitive check, got {diags:?}"
    );

    // 2. Unsaved in-memory edit to `b.mantle` (renaming MAGIC -> MAGIC2) causes error in `main.mantle`!
    let open_b = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("method".into(), JsonVal::Str("textDocument/didOpen".into())),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![
                    ("uri".into(), JsonVal::Str(b_uri.clone())),
                    ("languageId".into(), JsonVal::Str("mantle".into())),
                    ("version".into(), JsonVal::Num(1)),
                    (
                        "text".into(),
                        JsonVal::Str("const MAGIC2: u32 = 2;\n".into()),
                    ),
                ]),
            )]),
        ),
    ]);
    let _ = server.handle_message(&open_b);
    // Verify `b.mantle` edit is picked up live when re-analyzing `a.mantle` (in-memory)
    let a_uri = format!("file://{}", a_path.display());
    let open_a = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("method".into(), JsonVal::Str("textDocument/didOpen".into())),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![
                    ("uri".into(), JsonVal::Str(a_uri.clone())),
                    ("languageId".into(), JsonVal::Str("mantle".into())),
                    ("version".into(), JsonVal::Num(1)),
                    (
                        "text".into(),
                        JsonVal::Str(
                            "import \"b.mantle\";\npub fn get_magic() -> u32 { return MAGIC; }\n"
                                .into(),
                        ),
                    ),
                ]),
            )]),
        ),
    ]);
    let (a_resps, _) = server.handle_message(&open_a);
    let a_diags = a_resps[0]
        .get("params")
        .and_then(|p| p.get("diagnostics"))
        .and_then(|d| match d {
            JsonVal::Arr(a) => Some(a),
            _ => None,
        })
        .expect("a diags");
    assert!(
        a_diags
            .iter()
            .any(|d| d.get("code") == Some(&JsonVal::Str("E0060".into()))),
        "expected unsaved b.mantle buffer to trigger E0060 in a.mantle: {a_diags:?}"
    );
    // Restore b.mantle in memory
    let restore_b = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        (
            "method".into(),
            JsonVal::Str("textDocument/didChange".into()),
        ),
        (
            "params".into(),
            JsonVal::Obj(vec![
                (
                    "textDocument".into(),
                    JsonVal::Obj(vec![
                        ("uri".into(), JsonVal::Str(b_uri)),
                        ("version".into(), JsonVal::Num(2)),
                    ]),
                ),
                (
                    "contentChanges".into(),
                    JsonVal::Arr(vec![JsonVal::Obj(vec![(
                        "text".into(),
                        JsonVal::Str("pub const MAGIC: u32 = 1;\n".into()),
                    )])]),
                ),
            ]),
        ),
    ]);
    let _ = server.handle_message(&restore_b);

    // 3. Hardware-aware completions: `Uart0.` (line 33, col 10 -> after `Uart0.`), `Uart0.lsr.` (line 34, col 23), `Mode::` (line 29, col 18), `c.` (line 32, col 6)
    let req_comp = |srv: &mut LspServer, id: i64, line: i64, ch: i64| -> Vec<String> {
        let req = JsonVal::Obj(vec![
            ("jsonrpc".into(), JsonVal::Str("2.0".into())),
            ("id".into(), JsonVal::Num(id)),
            (
                "method".into(),
                JsonVal::Str("textDocument/completion".into()),
            ),
            (
                "params".into(),
                JsonVal::Obj(vec![
                    (
                        "textDocument".into(),
                        JsonVal::Obj(vec![("uri".into(), JsonVal::Str(main_uri.clone()))]),
                    ),
                    (
                        "position".into(),
                        JsonVal::Obj(vec![
                            ("line".into(), JsonVal::Num(line)),
                            ("character".into(), JsonVal::Num(ch)),
                        ]),
                    ),
                ]),
            ),
        ]);
        let (r, _) = srv.handle_message(&req);
        match r[0].get("result") {
            Some(JsonVal::Arr(items)) => items
                .iter()
                .filter_map(|it| {
                    it.get("label")
                        .and_then(|l| l.as_str())
                        .map(|s| s.to_owned())
                })
                .collect(),
            _ => Vec::new(),
        }
    };
    let uart_regs = req_comp(&mut server, 10, 33, 10); // `    Uart0.`
    assert!(uart_regs.contains(&"thr".to_owned()), "{uart_regs:?}");
    assert!(uart_regs.contains(&"lsr".to_owned()), "{uart_regs:?}");
    let lsr_bfs = req_comp(&mut server, 11, 34, 23); // `    let _r = Uart0.lsr.`
    assert!(lsr_bfs.contains(&"tx_empty".to_owned()), "{lsr_bfs:?}");
    let enum_vars = req_comp(&mut server, 12, 29, 18); // `    let m = Mode::`
    assert!(enum_vars.contains(&"Off".to_owned()), "{enum_vars:?}");
    assert!(enum_vars.contains(&"Fast".to_owned()), "{enum_vars:?}");
    let struct_mem = req_comp(&mut server, 13, 32, 6); // `    c.`
    assert!(struct_mem.contains(&"val".to_owned()), "{struct_mem:?}");
    assert!(struct_mem.contains(&"bump".to_owned()), "{struct_mem:?}");

    // 4. Document symbols
    let sym_req = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("id".into(), JsonVal::Num(14)),
        (
            "method".into(),
            JsonVal::Str("textDocument/documentSymbol".into()),
        ),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![("uri".into(), JsonVal::Str(main_uri.clone()))]),
            )]),
        ),
    ]);
    let (sres, _) = server.handle_message(&sym_req);
    let syms_json = sres[0].serialize();
    assert!(syms_json.contains("\"Uart0\""), "{syms_json}");
    assert!(syms_json.contains("\"Counter\""), "{syms_json}");
    assert!(syms_json.contains("\"impl Counter\""), "{syms_json}");

    // 5. References for `get_magic` (line 30, col 15) -> found in both `main.mantle` and `a.mantle`!
    let ref_req = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("id".into(), JsonVal::Num(15)),
        (
            "method".into(),
            JsonVal::Str("textDocument/references".into()),
        ),
        (
            "params".into(),
            JsonVal::Obj(vec![
                (
                    "textDocument".into(),
                    JsonVal::Obj(vec![("uri".into(), JsonVal::Str(main_uri.clone()))]),
                ),
                (
                    "position".into(),
                    JsonVal::Obj(vec![
                        ("line".into(), JsonVal::Num(30)),
                        ("character".into(), JsonVal::Num(15)),
                    ]),
                ),
            ]),
        ),
    ]);
    let (rres, _) = server.handle_message(&ref_req);
    let refs = match rres[0].get("result") {
        Some(JsonVal::Arr(a)) => a.len(),
        _ => 0,
    };
    assert_eq!(refs, 2, "expected 2 cross-file references to get_magic");

    // 6. Inlay hints (MMIO absolute address `0x10000005` + inferred local types `: Counter`, `: Mode`, `: u32`)
    let hint_req = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("id".into(), JsonVal::Num(16)),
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
    assert!(hints_json.contains("0x10000005"), "{hints_json}");
    assert!(hints_json.contains(": Counter"), "{hints_json}");
    assert!(hints_json.contains(": Mode"), "{hints_json}");
    assert!(hints_json.contains(": u32"), "{hints_json}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lsp_semantic_tokens_and_textmate_grammar_validation() {
    use mantle::lsp::{JsonVal, LspServer, SEMANTIC_TOKEN_TYPES, parse_json};

    // 1. Validate initialize advertises semanticTokensProvider
    let mut server = LspServer::default();
    let init_req =
        parse_json(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#).unwrap();
    let (init_res, _) = server.handle_message(&init_req);
    let st_cap = init_res[0]
        .get("result")
        .and_then(|r| r.get("capabilities"))
        .and_then(|c| c.get("semanticTokensProvider"))
        .expect("missing semanticTokensProvider capability");
    assert_eq!(st_cap.get("full"), Some(&JsonVal::Bool(true)));

    // 2. Semantic tokens across comments (including multi-line), @attrs, mmio, struct, enum, extern symbol, intrinsics, methods
    let uri = "file:///tmp/semtok_demo.mantle";
    let src = r#"/* multi-line
   block comment */
extern symbol __stack_top;

mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

enum Mode: u8 { Fast = 1 }
struct Counter { val: u32 }
impl Counter {
    fn bump(&mut self) { self.val +%= 1; }
}

@entry
fn kmain() -> ! {
    let mut c = Counter { val: bswap(1 as u32) };
    c.bump();
    let _m = Mode::Fast;
    let _sp = __stack_top;
    wait Uart0.lsr.tx_empty;
    Uart0.thr = 'A';
    loop { asm("wfi"); }
}
"#;
    let open_msg = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("method".into(), JsonVal::Str("textDocument/didOpen".into())),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![
                    ("uri".into(), JsonVal::Str(uri.into())),
                    ("languageId".into(), JsonVal::Str("mantle".into())),
                    ("version".into(), JsonVal::Num(1)),
                    ("text".into(), JsonVal::Str(src.into())),
                ]),
            )]),
        ),
    ]);
    let _ = server.handle_message(&open_msg);

    let tok_req = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("id".into(), JsonVal::Num(2)),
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
    let (tres, _) = server.handle_message(&tok_req);
    let nums: Vec<u32> = match tres[0].get("result").and_then(|r| r.get("data")) {
        Some(JsonVal::Arr(arr)) => arr.iter().map(|v| v.as_i64().unwrap() as u32).collect(),
        other => panic!("unexpected semanticTokens result: {other:?}"),
    };
    assert!(nums.len() >= 50 && nums.len().is_multiple_of(5));

    // Decode delta tokens back into (line, col, len, type_name, mods, text)
    let lines: Vec<&str> = src.lines().collect();
    let mut decoded: Vec<(u32, u32, &str, u32, &str)> = Vec::new();
    let mut cur_line = 0u32;
    let mut cur_col = 0u32;
    for &[dl, dc, len, tt, mods] in nums.as_chunks::<5>().0 {
        cur_line += dl;
        cur_col = if dl == 0 { cur_col + dc } else { dc };
        let line_str = lines[cur_line as usize];
        let tok_txt = &line_str[cur_col as usize..(cur_col + len) as usize];
        decoded.push((
            cur_line,
            cur_col,
            SEMANTIC_TOKEN_TYPES[tt as usize],
            mods,
            tok_txt,
        ));
    }

    // Multi-line comment split cleanly into 2 single-line comment tokens on lines 0 and 1
    assert!(
        decoded
            .iter()
            .any(|d| d.0 == 0 && d.2 == "comment" && d.4 == "/* multi-line")
    );
    assert!(
        decoded
            .iter()
            .any(|d| d.0 == 1 && d.2 == "comment" && d.4 == "   block comment */")
    );
    // Semantic classifications
    assert!(decoded.iter().any(|d| d.4 == "@entry" && d.2 == "macro"));
    assert!(decoded.iter().any(|d| d.4 == "Uart0" && d.2 == "interface"));
    assert!(decoded.iter().any(|d| d.4 == "Counter" && d.2 == "struct"));
    assert!(decoded.iter().any(|d| d.4 == "Mode" && d.2 == "enum"));
    assert!(decoded.iter().any(|d| d.4 == "Fast" && d.2 == "enumMember"));
    assert!(decoded.iter().any(|d| d.4 == "bump" && d.2 == "method"));
    assert!(decoded.iter().any(|d| d.4 == "lsr" && d.2 == "property"));
    assert!(
        decoded
            .iter()
            .any(|d| d.4 == "tx_empty" && d.2 == "property")
    );
    assert!(
        decoded
            .iter()
            .any(|d| d.4 == "bswap" && d.2 == "function" && (d.3 & 16) != 0)
    );
    assert!(
        decoded
            .iter()
            .any(|d| d.4 == "__stack_top" && d.2 == "variable" && (d.3 & 6) == 6)
    );
    assert!(
        decoded
            .iter()
            .any(|d| d.4 == "0x1000_0000" && d.2 == "number")
    );

    // 3. Validate standalone TextMate grammar JSON
    let tm_raw = std::fs::read_to_string("editors/syntaxes/mantle.tmLanguage.json")
        .expect("missing editors/syntaxes/mantle.tmLanguage.json");
    let tm = parse_json(&tm_raw).expect("mantle.tmLanguage.json must be valid JSON");
    assert_eq!(
        tm.get("scopeName"),
        Some(&JsonVal::Str("source.mantle".into()))
    );
    let repo = tm.get("repository").expect("repository object");
    for key in [
        "comments",
        "strings",
        "attributes",
        "mmio_decl",
        "keywords",
        "types",
        "intrinsics",
        "numbers",
        "operators",
    ] {
        assert!(repo.get(key).is_some(), "missing TextMate repo '{key}'");
    }

    // 4. Validate VS Code extension manifest, language-configuration, and synced grammar
    let vscode_pkg_raw = std::fs::read_to_string("editors/vscode/package.json")
        .expect("missing editors/vscode/package.json");
    let vscode_pkg =
        parse_json(&vscode_pkg_raw).expect("editors/vscode/package.json must be valid JSON");
    assert_eq!(
        vscode_pkg.get("main"),
        Some(&JsonVal::Str("./extension.js".into()))
    );
    let vscode_lang_cfg_raw = std::fs::read_to_string("editors/vscode/language-configuration.json")
        .expect("missing editors/vscode/language-configuration.json");
    parse_json(&vscode_lang_cfg_raw)
        .expect("editors/vscode/language-configuration.json must be valid JSON");
    let vscode_tm_raw = std::fs::read_to_string("editors/vscode/syntaxes/mantle.tmLanguage.json")
        .expect("missing editors/vscode/syntaxes/mantle.tmLanguage.json");
    assert_eq!(
        vscode_tm_raw, tm_raw,
        "editors/vscode/syntaxes/mantle.tmLanguage.json drifted from editors/syntaxes/mantle.tmLanguage.json"
    );

    // 5. Verify didClose clears diagnostics, watched-file changes republish, and percent-encoded URIs + newer semantic tokens work
    let dir = std::env::temp_dir().join("mantle_lsp_space dir");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let fpath = dir.join("probe.mantle");
    let probe_src =
        "fn p(x: MaybeUninit<u32>) -> u32 {\n    cpu_relax();\n    return x.assume_init();\n}\n";
    std::fs::write(&fpath, probe_src).unwrap();
    let encoded_uri = format!("file://{}", fpath.display().to_string().replace(' ', "%20"));
    let open_probe = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("method".into(), JsonVal::Str("textDocument/didOpen".into())),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![
                    ("uri".into(), JsonVal::Str(encoded_uri.clone())),
                    ("languageId".into(), JsonVal::Str("mantle".into())),
                    ("version".into(), JsonVal::Num(1)),
                    ("text".into(), JsonVal::Str(probe_src.into())),
                ]),
            )]),
        ),
    ]);
    let _ = server.handle_message(&open_probe);
    let probe_tok_req = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("id".into(), JsonVal::Num(3)),
        (
            "method".into(),
            JsonVal::Str("textDocument/semanticTokens/full".into()),
        ),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![("uri".into(), JsonVal::Str(encoded_uri.clone()))]),
            )]),
        ),
    ]);
    let (ptres, _) = server.handle_message(&probe_tok_req);
    let pnums: Vec<u32> = match ptres[0].get("result").and_then(|r| r.get("data")) {
        Some(JsonVal::Arr(arr)) => arr.iter().map(|v| v.as_i64().unwrap() as u32).collect(),
        other => panic!("unexpected probe semanticTokens: {other:?}"),
    };
    let plines: Vec<&str> = probe_src.lines().collect();
    let mut pdecoded = Vec::new();
    let (mut pl, mut pc) = (0u32, 0u32);
    for &[dl, dc, len, tt, mods] in pnums.as_chunks::<5>().0 {
        pl += dl;
        pc = if dl == 0 { pc + dc } else { dc };
        let txt = &plines[pl as usize][pc as usize..(pc + len) as usize];
        pdecoded.push((SEMANTIC_TOKEN_TYPES[tt as usize], mods, txt));
    }
    assert!(
        pdecoded
            .iter()
            .any(|d| d.2 == "MaybeUninit" && d.0 == "type" && (d.1 & 16) != 0)
    );
    assert!(
        pdecoded
            .iter()
            .any(|d| d.2 == "cpu_relax" && d.0 == "function" && (d.1 & 16) != 0)
    );

    let watch_msg = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        (
            "method".into(),
            JsonVal::Str("workspace/didChangeWatchedFiles".into()),
        ),
        ("params".into(), JsonVal::Obj(vec![])),
    ]);
    let (wres, _) = server.handle_message(&watch_msg);
    assert!(wres.iter().any(|m| {
        m.get("params")
            .and_then(|p| p.get("uri"))
            .and_then(|u| u.as_str())
            == Some(encoded_uri.as_str())
    }));

    let close_msg = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        (
            "method".into(),
            JsonVal::Str("textDocument/didClose".into()),
        ),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![("uri".into(), JsonVal::Str(encoded_uri.clone()))]),
            )]),
        ),
    ]);
    let (cres, _) = server.handle_message(&close_msg);
    assert!(!cres.is_empty());
    assert_eq!(
        cres[0].get("method"),
        Some(&JsonVal::Str("textDocument/publishDiagnostics".into()))
    );
    assert_eq!(
        cres[0].get("params").and_then(|p| p.get("uri")),
        Some(&JsonVal::Str(encoded_uri.clone()))
    );
    assert_eq!(
        cres[0].get("params").and_then(|p| p.get("diagnostics")),
        Some(&JsonVal::Arr(Vec::new()))
    );

    // 6. Cross-file diagnostic propagation: editing an imported file to add `pub` immediately clears E0085 in open importer
    let uart_path = dir.join("uart.mantle");
    let main_path = dir.join("main.mantle");
    let uart_priv = "fn puts() {}\n";
    let uart_pub = "pub fn puts() {}\n";
    let main_src = "import uart from \"uart.mantle\";\nfn kmain() { uart.puts(); }\n";
    std::fs::write(&uart_path, uart_priv).unwrap();
    std::fs::write(&main_path, main_src).unwrap();
    let uart_uri = format!(
        "file://{}",
        uart_path.display().to_string().replace(' ', "%20")
    );
    let main_uri = format!(
        "file://{}",
        main_path.display().to_string().replace(' ', "%20")
    );
    let open_doc = |u: &str, txt: &str| {
        JsonVal::Obj(vec![
            ("jsonrpc".into(), JsonVal::Str("2.0".into())),
            ("method".into(), JsonVal::Str("textDocument/didOpen".into())),
            (
                "params".into(),
                JsonVal::Obj(vec![(
                    "textDocument".into(),
                    JsonVal::Obj(vec![
                        ("uri".into(), JsonVal::Str(u.into())),
                        ("languageId".into(), JsonVal::Str("mantle".into())),
                        ("version".into(), JsonVal::Num(1)),
                        ("text".into(), JsonVal::Str(txt.into())),
                    ]),
                )]),
            ),
        ])
    };
    let (m_open, _) = server.handle_message(&open_doc(&main_uri, main_src));
    let m_open_diags = match m_open[0].get("params").and_then(|p| p.get("diagnostics")) {
        Some(JsonVal::Arr(a)) => a,
        other => panic!("expected main diags: {other:?}"),
    };
    assert!(
        m_open_diags
            .iter()
            .any(|d| d.get("code") == Some(&JsonVal::Str("E0085".into()))),
        "expected E0085 before pub: {m_open_diags:?}"
    );
    let _ = server.handle_message(&open_doc(&uart_uri, uart_priv));
    let edit_uart = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        (
            "method".into(),
            JsonVal::Str("textDocument/didChange".into()),
        ),
        (
            "params".into(),
            JsonVal::Obj(vec![
                (
                    "textDocument".into(),
                    JsonVal::Obj(vec![
                        ("uri".into(), JsonVal::Str(uart_uri.clone())),
                        ("version".into(), JsonVal::Num(2)),
                    ]),
                ),
                (
                    "contentChanges".into(),
                    JsonVal::Arr(vec![JsonVal::Obj(vec![(
                        "text".into(),
                        JsonVal::Str(uart_pub.into()),
                    )])]),
                ),
            ]),
        ),
    ]);
    let (u_change, _) = server.handle_message(&edit_uart);
    let main_repub = u_change
        .iter()
        .find(|m| {
            m.get("params")
                .and_then(|p| p.get("uri"))
                .and_then(|u| u.as_str())
                == Some(main_uri.as_str())
        })
        .expect("editing uart.mantle must republish diagnostics for open main.mantle");
    assert_eq!(
        main_repub.get("params").and_then(|p| p.get("diagnostics")),
        Some(&JsonVal::Arr(Vec::new())),
        "E0085 in main.mantle should clear immediately after marking pub in uart.mantle"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn perf_static_range_analysis_and_safety_guards() {
    use mantle::codegen_llvm::emit_llvm_ir;
    use mantle::diag::FileMap;
    use mantle::driver::{check_file_with_debug, check_source};
    use mantle::layout::BoardProfile;

    let rv = BoardProfile::riscv64_qemu_virt();

    // 1. Positive: closed-world bounded AtomicUsize + static mut emit `internal` + `!range`
    let bounded_src = r#"
static HEAD: AtomicUsize = 0;
static mut IDX: usize = 0;
static mut BUF: [u8; 64] = [0; 64];

@entry
fn kmain() -> ! {
    let h: usize = HEAD.load();
    BUF[h] = 1;
    HEAD.store((h +% 1) & 63);
    critical {
        let i: usize = IDX;
        BUF[i] = 2;
        IDX = (i +% 1) % 32;
    }
    loop { asm("wfi"); }
}
"#;
    let out = check_source("bounded.mantle", bounded_src, &rv).expect("bounded check");
    assert!(
        out.llvm_ir.contains("@HEAD = internal global i64"),
        "expected internal linkage on HEAD:\n{}",
        out.llvm_ir
    );
    assert!(
        out.llvm_ir.contains("@IDX = internal global i64"),
        "expected internal linkage on IDX:\n{}",
        out.llvm_ir
    );
    assert!(
        out.llvm_ir.contains("!{i64 0, i64 64}"),
        "expected !range [0, 64) for HEAD:\n{}",
        out.llvm_ir
    );
    assert!(
        out.llvm_ir.contains("!{i64 0, i64 32}"),
        "expected !range [0, 32) for IDX:\n{}",
        out.llvm_ir
    );
    assert!(
        out.llvm_ir
            .contains("load atomic i64, ptr @HEAD acquire, align 8, !range !"),
        "expected !range attached to atomic load:\n{}",
        out.llvm_ir
    );
    assert!(
        out.llvm_ir.contains("load i64, ptr @IDX, !range !"),
        "expected !range attached to static load:\n{}",
        out.llvm_ir
    );

    // 2. Combined `--debug` + `!range`: metadata IDs must not collide!
    let mut fm = FileMap::new();
    fm.add_file("bounded.mantle", bounded_src.to_owned());
    let dbg_ir = emit_llvm_ir(&out.mir, &rv.target_triple, rv.ptr_bits, false, Some(&fm));
    assert!(dbg_ir.contains("!{i64 0, i64 64}"));
    assert!(dbg_ir.contains("!dbg !"));
    assert!(dbg_ir.contains(", !range !"));
    let mut seen_md_ids = std::collections::HashSet::new();
    for line in dbg_ir.lines() {
        if let Some(rest) = line.strip_prefix('!')
            && let Some((num_str, _)) = rest.split_once(" = ")
            && let Ok(num) = num_str.parse::<u32>()
        {
            assert!(
                seen_md_ids.insert(num),
                "duplicate LLVM metadata ID !{num} when combining --debug and !range"
            );
        }
    }
    let tmp = std::env::temp_dir().join(format!("mantle_dbg_range_{}.mantle", std::process::id()));
    std::fs::write(&tmp, bounded_src).unwrap();
    let dbg_out = check_file_with_debug(&tmp, &rv, true).expect("check_file_with_debug");
    let _ = std::fs::remove_file(&tmp);
    assert!(dbg_out.llvm_ir.contains("!range !") && dbg_out.llvm_ir.contains("!dbg !"));

    // 3. Negative safety guards: MUST NOT emit `!range` when escaped, unbounded, RMW-added, sectioned, or open-world!
    let negative_cases = [
        (
            "address_taken",
            r#"
static mut X: usize = 0;
@entry
fn kmain() -> ! {
    let p: *usize = &mut X;
    *p = 999;
    let _ = X;
    loop { asm("wfi"); }
}
"#,
        ),
        (
            "unbounded_store",
            r#"
static mut X: usize = 0;
@entry
fn kmain() -> ! {
    X = X +% 1;
    let _ = X;
    loop { asm("wfi"); }
}
"#,
        ),
        (
            "atomic_add_unbounded",
            r#"
static X: AtomicUsize = 0;
@entry
fn kmain() -> ! {
    let _ = X.add(1);
    let _ = X.load();
    loop { asm("wfi"); }
}
"#,
        ),
        (
            "custom_section",
            r#"
@section(".shared")
static mut X: usize = 0;
@entry
fn kmain() -> ! {
    X = (X +% 1) & 15;
    let _ = X;
    loop { asm("wfi"); }
}
"#,
        ),
        (
            "open_world_extern_fn",
            r#"
extern fn ext_touch();
static mut X: usize = 0;
@entry
fn kmain() -> ! {
    ext_touch();
    X = (X +% 1) & 15;
    let _ = X;
    loop { asm("wfi"); }
}
"#,
        ),
    ];
    for (label, src) in negative_cases {
        let res = check_source(label, src, &rv).unwrap_or_else(|d| panic!("{label}: {d:?}"));
        assert!(
            !res.llvm_ir.contains("!range"),
            "safety violation: '{label}' must NOT emit !range:\n{}",
            res.llvm_ir
        );
    }
}

#[test]
fn perf_safe_riscv_critical_exit_and_conservative_fallbacks() {
    use mantle::driver::check_source;
    use mantle::layout::BoardProfile;

    let rv = BoardProfile::riscv64_qemu_virt();
    let rv_fp = BoardProfile::riscv64_qemu_virt_fp();

    // 1. Pure integer nested critical -> safe `csrw mstatus, $0`
    let pure_src = r#"
static mut A: u32 = 0;
@entry
fn kmain() -> ! {
    critical {
        A +%= 1;
        critical {
            A +%= 2;
        }
    }
    loop { asm("wfi"); }
}
"#;
    let out = check_source("pure_crit.mantle", pure_src, &rv).unwrap();
    assert!(out.llvm_ir.contains("csrw mstatus, $0"));
    assert!(!out.llvm_ir.contains("csrs mstatus, $0"));

    // 2. Direct `asm` inside critical -> conservative `and` + `csrs`
    let asm_src = r#"
@entry
fn kmain() -> ! {
    critical {
        asm("nop");
    }
    loop { asm("wfi"); }
}
"#;
    let out = check_source("asm_crit.mantle", asm_src, &rv).unwrap();
    assert!(out.llvm_ir.contains("csrs mstatus, $0"));
    assert!(!out.llvm_ir.contains("csrw mstatus, $0"));

    // 3. Transitive `asm` via callee inside critical -> conservative `csrs`
    let trans_asm_src = r#"
fn helper() { asm("nop"); }
@entry
fn kmain() -> ! {
    critical { helper(); }
    loop { asm("wfi"); }
}
"#;
    let out = check_source("trans_asm.mantle", trans_asm_src, &rv).unwrap();
    assert!(out.llvm_ir.contains("csrs mstatus, $0"));
    assert!(!out.llvm_ir.contains("csrw mstatus, $0"));

    // 4. `extern fn` inside critical -> conservative `csrs`
    let ext_src = r#"
extern fn ext_work();
@entry
fn kmain() -> ! {
    critical { ext_work(); }
    loop { asm("wfi"); }
}
"#;
    let out = check_source("ext_crit.mantle", ext_src, &rv).unwrap();
    assert!(out.llvm_ir.contains("csrs mstatus, $0"));
    assert!(!out.llvm_ir.contains("csrw mstatus, $0"));

    // 5. Hardware FP inside critical on RV64-FP -> conservative `csrs` (protects mstatus.FS!)
    let fp_src = r#"
static mut ACC: f64 = 1.0;
@entry
fn kmain() -> ! {
    critical { ACC = ACC + 2.5; }
    loop { asm("wfi"); }
}
"#;
    let out = check_source("fp_crit.mantle", fp_src, &rv_fp).unwrap();
    assert!(out.llvm_ir.contains("csrs mstatus, $0"));
    assert!(!out.llvm_ir.contains("csrw mstatus, $0"));

    // 6. Pure integer critical even on RV64-FP (no FP inside critical) -> safe `csrw`
    let int_on_fp = r#"
static mut ACC: u64 = 0;
@entry
fn kmain() -> ! {
    critical { ACC +%= 1; }
    loop { asm("wfi"); }
}
"#;
    let out = check_source("int_on_fp.mantle", int_on_fp, &rv_fp).unwrap();
    assert!(out.llvm_ir.contains("csrw mstatus, $0"));
}

#[test]
fn perf_word_width_array_ops_oz_minsize_and_dead_test_pruning() {
    use mantle::codegen_llvm::{emit_llvm_ir_with_opt, emit_test_llvm_ir};
    use mantle::diag::FileMap;
    use mantle::driver::check_source;
    use mantle::layout::BoardProfile;

    let rv = BoardProfile::riscv64_qemu_virt();

    // 1. Word-width `[val; N]` init (zero, non-zero const, dynamic signed i8 zero-extended) + Oz minsize + dead @test pruning
    let src = r#"
static mut SRC: [u8; 64] = [0x5A; 64];

fn init_checks(dyn_signed: i8) -> u8 {
    let z: [u8; 64] = [0; 64];
    let p: [u8; 20] = [0x5A; 20];
    let s: [i8; 16] = [dyn_signed; 16];
    let c: [u8; 64] = SRC;
    return z[0] +% p[19] +% (s[15] as u8) +% c[63];
}

fn vol_copy(vp: *volatile [u8; 16]) -> u8 {
    let local: [u8; 16] = *vp;
    return local[0];
}

@test
fn unit_test_pruned_in_prod() {
    assert_eq(init_checks(-1), 0);
}

@entry
fn kmain() -> ! {
    let _ = init_checks(-3);
    let _ = vol_copy(0x1000_0000 as *volatile [u8; 16]);
    loop { asm("wfi"); }
}
"#;
    let out = check_source("word_ops.mantle", src, &rv).expect("word_ops check");
    // Word-aligned allocas & word stores
    assert!(
        out.llvm_ir.contains("alloca [64 x i8], align 8"),
        "expected word-aligned [64 x i8] alloca:\n{}",
        out.llvm_ir
    );
    assert!(
        out.llvm_ir.contains("store i64 0, ptr"),
        "expected 64-bit word zero store:\n{}",
        out.llvm_ir
    );
    assert!(
        out.llvm_ir.contains("store i64 6510615555426900570, ptr"),
        "expected splatted 0x5A5A5A5A5A5A5A5A word store:\n{}",
        out.llvm_ir
    );
    // Dynamic signed i8 splat must zero-extend (zext), never sign-extend (sext)!
    assert!(
        out.llvm_ir.contains("mul i64") && out.llvm_ir.contains("72340172838076673"),
        "expected dynamic 0x0101010101010101 splat multiply:\n{}",
        out.llvm_ir
    );
    assert!(
        !out.llvm_ir.contains("sext i8"),
        "signed i8 splat must zero-extend, not sign-extend:\n{}",
        out.llvm_ir
    );
    // Volatile copy must NOT widen!
    assert!(
        out.llvm_ir.contains("load volatile i8, ptr"),
        "volatile array copy must preserve exact byte loads:\n{}",
        out.llvm_ir
    );
    assert!(
        !out.llvm_ir.contains("load volatile i64"),
        "volatile byte array must never widen to volatile i64"
    );
    // Dead `@test` function pruned in production build, retained in test build!
    assert!(
        !out.llvm_ir.contains("@unit_test_pruned_in_prod("),
        "unused @test function should be pruned in non-test whole-program IR"
    );
    let mut fm = FileMap::new();
    fm.add_file("word_ops.mantle", src.to_owned());
    let test_ir = emit_test_llvm_ir(&out.mir, &rv.target_triple, rv.ptr_bits, false, None, &fm);
    assert!(test_ir.contains("@unit_test_pruned_in_prod("));

    // `--opt z` emits `minsize optsize` on `#0` and `#4`
    let oz_ir = emit_llvm_ir_with_opt(&out.mir, &rv.target_triple, rv.ptr_bits, false, true, None);
    assert!(oz_ir.contains("attributes #0 = { minsize optsize nounwind nobuiltin"));
    assert!(oz_ir.contains("attributes #4 = { minsize optsize nounwind nobuiltin"));

    // `x86_64` auto-reset uses word-width `rep stosq` + `rep stosb`
    let x86 = BoardProfile::x86_64_freestanding();
    let x86_out = check_source(
        "x86_reset.mantle",
        "@entry\nfn kmain() -> ! { loop { asm(\"nop\"); } }\n",
        &x86,
    )
    .unwrap();
    assert!(x86_out.llvm_ir.contains("rep stosq") && x86_out.llvm_ir.contains("rep stosb"));
    assert!(!x86_out.llvm_ir.contains("movb %al"));
}

#[test]
fn perf_json_parser_utf8_and_filemap_indexed_line_col() {
    use mantle::diag::{FileMap, Span};
    use mantle::lsp::{JsonVal, parse_json};

    // 1. JSON string parser: multi-byte UTF-8, escapes, \uXXXX, and large 100 KB payload
    let payload = "let x = \"héllo 🚀 世界\";\n".repeat(4000);
    let json = JsonVal::Obj(vec![
        ("text".into(), JsonVal::Str(payload.clone())),
        ("esc".into(), JsonVal::Str("a\"b\\c\nd\te\r/f".into())),
    ])
    .serialize();
    let parsed = parse_json(&json).expect("parse_json large UTF-8 payload");
    assert_eq!(
        parsed.get("text").and_then(|v| v.as_str()),
        Some(payload.as_str())
    );
    assert_eq!(
        parsed.get("esc").and_then(|v| v.as_str()),
        Some("a\"b\\c\nd\te\r/f")
    );
    let uni = parse_json(r#"{"u":"\u0041\u00e9"}"#).expect("parse \\uXXXX");
    assert_eq!(uni.get("u").and_then(|v| v.as_str()), Some("Aé"));

    // 2. FileMap indexed line/col lookups across LF, CRLF, empty, and multi-file spans
    let mut fm = FileMap::new();
    let b0 = fm.add_file("a.mantle", "abc\ndef\r\nghi".to_owned());
    let b1 = fm.add_file("empty.mantle", String::new());
    let b2 = fm.add_file("b.mantle", "line1\nline2\n".to_owned());

    assert_eq!(
        fm.resolve_line_col(Span::new(b0, b0 + 1)),
        Some(("a.mantle", 1, 1))
    );
    assert_eq!(
        fm.resolve_line_col(Span::new(b0 + 3, b0 + 4)),
        Some(("a.mantle", 1, 4))
    );
    assert_eq!(
        fm.resolve_line_col(Span::new(b0 + 4, b0 + 5)),
        Some(("a.mantle", 2, 1))
    );
    assert_eq!(
        fm.resolve_line_col(Span::new(b0 + 9, b0 + 12)),
        Some(("a.mantle", 3, 1))
    );
    assert_eq!(
        fm.resolve_zero_based_range(Span::new(b0 + 4, b0 + 7)),
        Some(("a.mantle", (1, 0), (1, 3)))
    );
    assert_eq!(
        fm.resolve_line_col(Span::new(b1, b1)),
        Some(("empty.mantle", 1, 1))
    );
    assert_eq!(
        fm.resolve_line_col(Span::new(b2 + 6, b2 + 11)),
        Some(("b.mantle", 2, 1))
    );
    assert_eq!(
        fm.resolve_zero_based_range(Span::new(b2 + 6, b2 + 11)),
        Some(("b.mantle", (1, 0), (1, 5)))
    );
}

#[test]
fn perf_noreturn_compact_reset_and_closed_world_elision() {
    use mantle::codegen_llvm::{CodegenOptions, emit_llvm_ir_with_options};

    let cm4 = BoardProfile::arm_cortex_m4();
    let rv = BoardProfile::riscv64_qemu_virt();

    // 1. Non-naked `-> !` functions get LLVM `noreturn` (`#7`), with `minsize optsize` under `Oz`,
    //    and Cortex-M4 `__mantle_reset` uses compact `ldr rN, =sym` + `ldmia`/`stmia` (no `movw`/`movt`).
    let src_bss_only = r#"
static TICKS: AtomicU32 = 0;
fn halt() -> ! { loop { asm("wfi"); } }
@entry
fn kmain() -> ! {
    let _ = TICKS.load();
    halt();
}
"#;
    let out_cm4 = check_source("cm4_nr.mantle", src_bss_only, &cm4).unwrap();
    assert!(
        out_cm4
            .llvm_ir
            .contains("define dso_local void @kmain() #7")
    );
    assert!(out_cm4.llvm_ir.contains("define internal void @halt() #7"));
    assert!(
        out_cm4
            .llvm_ir
            .contains("attributes #7 = { noreturn nounwind nobuiltin \"no-builtins\" }")
    );
    assert!(out_cm4.llvm_ir.contains("ldr r0, =__data_load"));
    assert!(out_cm4.llvm_ir.contains("ldmia r0!, {r3}"));
    assert!(out_cm4.llvm_ir.contains("stmia r1!, {r3}"));
    assert!(out_cm4.llvm_ir.contains("stmia r0!, {r2}"));
    assert!(!out_cm4.llvm_ir.contains("movw r0, #:lower16:__data_load"));

    // With `elide_empty_reset_sections: true` + `opt_for_size: true`, empty `.data` is elided
    // while non-empty `.bss` (`TICKS`) is preserved, and `#7` carries `minsize optsize noreturn`.
    let elided_cm4 = emit_llvm_ir_with_options(
        &out_cm4.mir,
        &cm4.target_triple,
        cm4.ptr_bits,
        true,
        CodegenOptions {
            opt_for_size: true,
            elide_empty_reset_sections: true,
            ..CodegenOptions::default()
        },
        None,
    );
    assert!(elided_cm4.contains(
        "attributes #7 = { minsize optsize noreturn nounwind nobuiltin \"no-builtins\" }"
    ));
    assert!(
        !elided_cm4.contains("__data_load"),
        "empty .data copy should be elided in closed-world build"
    );
    assert!(
        elided_cm4.contains("__bss_start"),
        "non-empty .bss (AtomicU32 TICKS) must still be zeroed"
    );

    // 2. Conservative safety guard: `-0.0` float static has non-zero sign bit -> MUST NOT elide `.data`!
    let cm4f = BoardProfile::arm_cortex_m4f();
    let neg_zero_out = check_source(
        "neg_zero.mantle",
        "static mut NZ: f32 = -0.0;\n@entry\nfn kmain() -> ! { NZ = NZ; loop { asm(\"wfi\"); } }\n",
        &cm4f,
    )
    .unwrap();
    let neg_zero_ir = emit_llvm_ir_with_options(
        &neg_zero_out.mir,
        &cm4f.target_triple,
        cm4f.ptr_bits,
        true,
        CodegenOptions {
            opt_for_size: true,
            elide_empty_reset_sections: true,
            ..CodegenOptions::default()
        },
        None,
    );
    assert!(
        neg_zero_ir.contains("__data_load"),
        "-0.0 static mut has non-zero bit pattern and must keep .data copy loop"
    );

    // 3. Conservative safety guard: `extern fn` disables empty-section elision (linked object may own .data/.bss)
    let ext_out = check_source(
        "ext_reset.mantle",
        "extern fn c_init();\n@entry\nfn kmain() -> ! { c_init(); loop { asm(\"wfi\"); } }\n",
        &cm4,
    )
    .unwrap();
    let ext_ir = emit_llvm_ir_with_options(
        &ext_out.mir,
        &cm4.target_triple,
        cm4.ptr_bits,
        true,
        CodegenOptions {
            opt_for_size: true,
            elide_empty_reset_sections: true,
            ..CodegenOptions::default()
        },
        None,
    );
    assert!(
        ext_ir.contains("__data_load") && ext_ir.contains("__bss_start"),
        "extern fn must disable closed-world reset elision"
    );

    // 4. RISC-V smart 4x-unroll threshold: small `.bss` (< 128 B) emits compact scalar loop (no `bgtu`),
    //    large `.bss` (>= 128 B) emits 4x-unrolled loop using RVC-compressible `a0`..`a4` registers!
    let small_bss = check_source(
        "small_bss.mantle",
        "static mut X: u64 = 0;\n@entry\nfn kmain() -> ! { X = 1; loop { asm(\"wfi\"); } }\n",
        &rv,
    )
    .unwrap();
    assert!(small_bss.llvm_ir.contains("sd a2, 0(a0)"));
    assert!(
        !small_bss.llvm_ir.contains("bgtu a0, a2"),
        "small .bss (< 128 B) should not emit 4x-unrolled reset loop"
    );

    let big_bss = check_source(
        "big_bss.mantle",
        "static mut BIG: [u8; 512] = [0; 512];\n@entry\nfn kmain() -> ! { BIG[0] = 1; loop { asm(\"wfi\"); } }\n",
        &rv,
    )
    .unwrap();
    assert!(
        big_bss.llvm_ir.contains("bgtu a0, a2") && big_bss.llvm_ir.contains("sd a4, 24(a0)"),
        "large .bss (>= 128 B) should emit 4x-unrolled RVC reset loop"
    );
}

#[test]
fn perf_pass2_embedded_arrays_dead_fn_pruning_ssa_fmt_svd_and_lsp() {
    use mantle::fmt::format_source;
    use mantle::lsp::{JsonVal, LspServer};
    use mantle::svd::svd_to_mantle;

    let rv = BoardProfile::riscv64_qemu_virt();

    // 1. Embedded array in aligned struct lowers `[0; 64]` at word width (store i64)
    //    AND copies without a runtime alignment branch; `@packed` struct stays byte-safe!
    let struct_arr_src = r#"
struct Packet {
    hdr: u64,
    payload: [u8; 64],
}
@packed
struct PackedPkt {
    tag: u8,
    payload: [u8; 16],
}
static mut SRC_PKT: Packet = Packet { hdr: 7, payload: [0x22; 64] };

fn init_aligned() -> u8 {
    let p: Packet = Packet { hdr: 1, payload: [0; 64] };
    let cp: Packet = SRC_PKT;
    return p.payload[0] +% cp.payload[63];
}
fn init_packed() -> u8 {
    let pp: PackedPkt = PackedPkt { tag: 1, payload: [0x5A; 16] };
    return pp.payload[15];
}
"#;
    let struct_out = check_source("struct_arr.mantle", struct_arr_src, &rv).unwrap();
    let init_aligned_ir = struct_out
        .llvm_ir
        .split("define dso_local i8 @init_aligned()")
        .nth(1)
        .unwrap()
        .split("\n}\n")
        .next()
        .unwrap();
    assert!(
        init_aligned_ir.contains("store i64 0, ptr"),
        "expected word-width zero-init inside aligned struct:\n{init_aligned_ir}"
    );
    assert!(
        !init_aligned_ir.contains("and i64"),
        "aligned struct field copy should not emit runtime alignment guard:\n{init_aligned_ir}"
    );
    let init_packed_ir = struct_out
        .llvm_ir
        .split("define dso_local i8 @init_packed()")
        .nth(1)
        .unwrap()
        .split("\n}\n")
        .next()
        .unwrap();
    assert!(
        init_packed_ir.contains("store i8 90, ptr")
            && !init_packed_ir.contains("6510615555426900570"),
        "@packed struct field must stay byte-safe (no unaligned word store):\n{init_packed_ir}"
    );

    // 2. Small tagged enum copy (`<= 4` words) unrolls straight-line (no MIR copy loop)
    //    and safe constant div/rem skips trap check while `x / 0` & signed `x / -1` keep traps!
    let enum_div_src = r#"
enum Msg { None, Tick(u64), Pair(u64) }
fn copy_enum(x: u64) -> u64 {
    let m: Msg = Msg::Tick(x);
    let m2: Msg = m;
    return match m2 {
        Msg::None => 0,
        Msg::Tick(v) => v / 10,
        Msg::Pair(v) => v % 7,
    };
}
fn signed_neg1(x: i64) -> i64 { return x / -1; }
fn div_zero(x: u64) -> u64 { return x / 0; }
"#;
    let ed_out = check_source("enum_div.mantle", enum_div_src, &rv).unwrap();
    let copy_enum_ir = ed_out
        .llvm_ir
        .split("define dso_local i64 @copy_enum(")
        .nth(1)
        .unwrap()
        .split("\n}\n")
        .next()
        .unwrap();
    assert!(
        !copy_enum_ir.contains("@llvm.trap()"),
        "unsigned div/rem by non-zero constants 10 and 7 should skip dead trap checks:\n{copy_enum_ir}"
    );
    assert!(
        !copy_enum_ir.contains("%l0 = alloca")
            && !copy_enum_ir.contains("store i64 %arg.0, ptr %l0"),
        "immutable scalar param x should be SSA-promoted directly without alloca/store:\n{copy_enum_ir}"
    );
    let neg1_ir = ed_out
        .llvm_ir
        .split("define dso_local i64 @signed_neg1(")
        .nth(1)
        .unwrap()
        .split("\n}\n")
        .next()
        .unwrap();
    assert!(
        neg1_ir.contains("@llvm.trap()"),
        "signed division by -1 must retain INT_MIN/-1 trap check:\n{neg1_ir}"
    );
    let div0_ir = ed_out
        .llvm_ir
        .split("define dso_local i64 @div_zero(")
        .nth(1)
        .unwrap()
        .split("\n}\n")
        .next()
        .unwrap();
    assert!(
        div0_ir.contains("@llvm.trap()"),
        "division by 0 must retain trap check:\n{div0_ir}"
    );

    // 3. Whole-program dead-function pruning + expanded SSA (`CheckedArith` + `CriticalEnter` + params):
    //    unreachable internal helpers are pruned from `.ll` (while still typechecked by `sema`!),
    //    whereas `@no_mangle`, `@irq`, and `asm`-referenced helpers are preserved.
    let prune_src = r#"
static mut ACC: u64 = 0;
fn unused_hal_helper(a: u64, b: u64) -> u64 { return a + b; }
fn live_helper(a: u64, b: u64) -> u64 { return a + b; }
@no_mangle
fn exported_cb(x: u64) -> u64 { return x +% 1; }
@irq
fn on_irq() { ACC = ACC +% 1; }
@entry
fn kmain() -> ! {
    let v: u64 = live_helper(3, 4);
    critical { ACC = v; }
    loop { asm("wfi"); }
}
"#;
    let prune_out = check_source("prune.mantle", prune_src, &rv).unwrap();
    assert!(
        !prune_out.llvm_ir.contains("@unused_hal_helper"),
        "unreachable internal helper should be pruned in whole-program IR"
    );
    assert!(
        prune_out
            .llvm_ir
            .contains("define internal i64 @live_helper")
    );
    assert!(
        prune_out
            .llvm_ir
            .contains("define dso_local i64 @exported_cb")
    );
    assert!(prune_out.llvm_ir.contains("define dso_local void @on_irq"));
    let live_ir = prune_out
        .llvm_ir
        .split("define internal i64 @live_helper(")
        .nth(1)
        .unwrap()
        .split("\n}\n")
        .next()
        .unwrap();
    assert!(
        !live_ir.contains("alloca"),
        "live_helper(a, b) {{ return a + b; }} should need ZERO allocas with expanded SSA:\n{live_ir}"
    );
    // Unreachable dead function MUST STILL be typechecked by `sema`!
    check_err_code(
        "fn dead_bug() -> u32 { return true; }\n@entry\nfn kmain() -> ! { loop { asm(\"wfi\"); } }\n",
        "E0073",
    );

    // 4. Single-pass zero-copy formatter rejects lexical errors identically and formats cleanly
    assert!(format_source("fn f() { let s = \"unterminated;\n}").is_err());
    assert!(format_source("/* unterminated comment").is_err());
    let fmt_ok = format_source("fn f(x:u32)->u32{\nreturn x+1;\n}\n").unwrap();
    assert_eq!(fmt_ok, "fn f(x: u32) -> u32 {\n    return x + 1;\n}\n");
    assert_eq!(format_source(&fmt_ok).unwrap(), fmt_ok);

    // 5. Single-pass SVD parser preserves comments, hex/bin/underscore ints, clusters, enums, interrupts
    let svd_xml = r#"<?xml version="1.0"?>
<!-- top comment -->
<device><peripherals>
  <peripheral>
    <name>TIM0</name>
    <baseAddress>0x4000_1000</baseAddress>
    <interrupt><name>TIM0_IRQ</name><value>5</value></interrupt>
    <registers>
      <register>
        <name>CR</name>
        <addressOffset>0x00</addressOffset>
        <size>32</size>
        <access>read-write</access>
        <fields>
          <field>
            <name>EN</name>
            <bitOffset>0</bitOffset>
            <bitWidth>1</bitWidth>
            <enumeratedValues>
              <enumeratedValue><name>OFF</name><value>0</value></enumeratedValue>
              <enumeratedValue><name>ON</name><value>#1</value></enumeratedValue>
            </enumeratedValues>
          </field>
        </fields>
      </register>
    </registers>
  </peripheral>
</peripherals></device>"#;
    let svd_out = svd_to_mantle(svd_xml).expect("svd_to_mantle failed");
    assert!(svd_out.contains("const IRQ_TIM0_IRQ: u32 = 5;"));
    assert!(svd_out.contains("mmio TIM0 @ 0x40001000"));
    assert!(svd_out.contains("en: bit 0,"));
    assert!(svd_out.contains("ON = 0x1,"));

    // 6. Monotonic-cursor LSP semanticTokens handles ASCII + multi-byte UTF-8 + multi-line comments
    let mut srv = LspServer::default();
    let uri = "file:///tmp/semtok_utf8.mantle";
    let src =
        "// héllo 🚀\n/* line1\n   line2 */\nfn add(x: u32) -> u32 {\n    return x +% 1;\n}\n";
    let open = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("method".into(), JsonVal::Str("textDocument/didOpen".into())),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![
                    ("uri".into(), JsonVal::Str(uri.into())),
                    ("text".into(), JsonVal::Str(src.into())),
                ]),
            )]),
        ),
    ]);
    let _ = srv.handle_message(&open);
    let req = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("id".into(), JsonVal::Num(99)),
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
    let (resps, _) = srv.handle_message(&req);
    let data = resps[0]
        .get("result")
        .and_then(|r| r.get("data"))
        .and_then(|d| match d {
            JsonVal::Arr(v) => Some(v),
            _ => None,
        })
        .expect("semanticTokens data missing");
    assert!(!data.is_empty() && data.len() % 5 == 0);
    // First token is `// héllo 🚀`: UTF-16 length is 11 (9 BMP chars + 2 surrogate pair units for 🚀)
    assert_eq!(data[0].as_i64(), Some(0)); // line 0
    assert_eq!(data[1].as_i64(), Some(0)); // col 0
    assert_eq!(data[2].as_i64(), Some(11)); // UTF-16 len
}

#[test]
fn rejects_mismatched_numeric_and_bool_bitwise_ops() {
    let rv = mantle::layout::BoardProfile::riscv64_qemu_virt();

    // Regression: `status & FLAG == 0` parses as `u32 & bool`; unify_numeric returned Ty::Error
    // without emitting a diagnostic, letting invalid `and i32 %a, i1 %b` reach LLVM IR.
    let bitand_bool = r#"
fn bad(status: u32) -> bool {
    if (status & 8 == 0) {
        return true;
    }
    return false;
}
"#;
    let err = mantle::driver::check_source("bitand_bool.mantle", bitand_bool, &rv)
        .expect_err("expected E0071 for u32 & bool");
    assert!(
        err.items().iter().any(|d| d.code == "E0071"),
        "expected E0071 diagnostic, got: {err:?}"
    );

    // Mismatched integer widths in arithmetic/bitwise must also error cleanly in sema.
    let width_mismatch = r#"
fn bad(a: u32, b: u64) -> u32 {
    return a + b;
}
"#;
    let err = mantle::driver::check_source("width_mismatch.mantle", width_mismatch, &rv)
        .expect_err("expected E0071 for u32 + u64");
    assert!(
        err.items().iter().any(|d| d.code == "E0071"),
        "expected E0071 diagnostic, got: {err:?}"
    );

    // Mismatched range `for` bounds must emit E0056.
    let bad_range = r#"
fn bad(a: u32, b: u64) {
    for i in a..b {}
}
"#;
    let err = mantle::driver::check_source("bad_range.mantle", bad_range, &rv)
        .expect_err("expected E0056 for u32..u64");
    assert!(
        err.items().iter().any(|d| d.code == "E0056"),
        "expected E0056 diagnostic, got: {err:?}"
    );

    // Mismatched `rotl` operand types must emit E0071.
    let bad_rot = r#"
fn bad(a: u32, b: u64) -> u32 {
    return rotl(a, b);
}
"#;
    let err = mantle::driver::check_source("bad_rot.mantle", bad_rot, &rv)
        .expect_err("expected E0071 for rotl(u32, u64)");
    assert!(
        err.items().iter().any(|d| d.code == "E0071"),
        "expected E0071 diagnostic, got: {err:?}"
    );
}

#[test]
fn flat_struct_layout_transparent_and_endian_attrs() {
    // 1. `@repr(C)` is removed and rejected as an unknown attribute (E0017).
    check_err_code(
        r#"
@repr(C)
struct Legacy { x: u32 }
"#,
        "E0017",
    );

    // 2. `@transparent` lowers directly to the inner LLVM type with identical ABI and layout.
    let trans_ir = check_ok(
        r#"
@transparent
struct PhysAddr {
    raw: u64,
}

@transparent
struct PageAddr {
    addr: PhysAddr,
}

impl PhysAddr {
    fn offset(&self, delta: u64) -> PhysAddr {
        return PhysAddr { raw: self.raw + delta };
    }
}

static BASE: PhysAddr = PhysAddr { raw: 0x8000_0000 };
extern "C" fn c_remap(p: PhysAddr) -> PhysAddr;

static_assert(size_of(PhysAddr) == 8);
static_assert(align_of(PhysAddr) == 8);
static_assert(offset_of(PhysAddr, raw) == 0);
static_assert(size_of(PageAddr) == 8);
static_assert(align_of(PageAddr) == 8);

fn pass_through(p: PageAddr) -> PhysAddr {
    let shifted = p.addr.offset(16);
    let _ = BASE.raw;
    return c_remap(shifted);
}
"#,
    );
    assert!(
        !trans_ir.contains("%struct.PhysAddr") && !trans_ir.contains("%struct.PageAddr"),
        "@transparent structs must not emit wrapper LLVM struct types:\n{trans_ir}"
    );
    assert!(
        trans_ir.contains("declare dso_local i64 @c_remap(i64)"),
        "@transparent extern \"C\" ABI must match inner type:\n{trans_ir}"
    );
    assert!(
        trans_ir.contains("define dso_local i64 @pass_through(i64 %arg.0)"),
        "@transparent fn signature must match inner type:\n{trans_ir}"
    );

    // 3. `@transparent` validation errors (E0014).
    check_err_code("@transparent\nstruct Empty {}\n", "E0014");
    check_err_code("@transparent\nstruct Two { a: u32, b: u32 }\n", "E0014");
    check_err_code("@transparent\nstruct Zst { u: () }\n", "E0014");
    check_err_code("@transparent\n@packed\nstruct Bad { a: u32 }\n", "E0014");
    check_err_code("@transparent\n@align(16)\nstruct Bad { a: u32 }\n", "E0014");
    check_err_code(
        "@transparent\n@big_endian\nstruct Bad { a: u32 }\n",
        "E0014",
    );
    check_err_code(
        "@transparent\n@little_endian\nstruct Bad { a: u32 }\n",
        "E0014",
    );
    check_err_code(
        "@transparent\n@bitfield(u32)\nstruct Bad { a: bit 0 }\n",
        "E0014",
    );
    check_err_code("@transparent\nfn bad() {}\n", "E0014");
    check_err_code("@transparent\nstatic X: u32 = 1;\n", "E0014");

    // 4. `@big_endian` / `@little_endian` codegen & valid combinations.
    let endian_ir = check_ok(
        r#"
enum EtherType: u16 {
    Ipv4 = 0x0800,
    Arp = 0x0806,
}

struct MacAddr {
    bytes: [u8; 6],
}

@packed
@big_endian
struct EthHdr {
    dst: MacAddr,
    ethertype: EtherType,
    len: u16,
    seq: u32,
    ts: u64,
    ports: [u16; 2],
}

@big_endian
@bitfield(u16)
struct TcpFlags {
    fin: bit 0,
    syn: bit 1,
    data_off: bits 12..=15,
}

@packed
@little_endian
struct LeHdr {
    tag: u8,
    val: u32,
}

static DEFAULT_ETH: EthHdr = EthHdr {
    dst: MacAddr { bytes: [1, 2, 3, 4, 5, 6] },
    ethertype: EtherType::Ipv4,
    len: 0x1234,
    seq: 0x0102_0304,
    ts: 0x0102_0304_0506_0708,
    ports: [0x0050, 0x01BB],
};

static DEFAULT_LE: LeHdr = LeHdr { tag: 9, val: 0x1122_3344 };

static_assert(size_of(EthHdr) == 26);
static_assert(align_of(EthHdr) == 1);

fn use_be(h: *EthHdr, f: *TcpFlags) -> u64 {
    // Allowed address-of: whole struct, single-byte fields, byte-only nested struct, byte slices
    let _whole: *const EthHdr = h;
    let _mac: *const MacAddr = &h.dst;
    let _b0: *const u8 = &h.dst.bytes[0];
    let _sl: []const u8 = h.dst.bytes[0..4];

    h.len += 4;
    h.ports[0] = 443;
    f.syn = true;
    let _ = DEFAULT_ETH.len;
    let _ = DEFAULT_LE.val;
    return (h.len as u64) + (h.seq as u64) + h.ts + (h.ethertype as u64) + (f.data_off as u64);
}

fn use_le(h: *LeHdr) -> u32 {
    h.val = 0xAABB_CCDD;
    return h.val;
}
"#,
    );
    assert!(
        endian_ir.contains("declare i16 @llvm.bswap.i16(i16)"),
        "expected i16 bswap decl:\n{endian_ir}"
    );
    assert!(
        endian_ir.contains("declare i32 @llvm.bswap.i32(i32)"),
        "expected i32 bswap decl:\n{endian_ir}"
    );
    assert!(
        endian_ir.contains("declare i64 @llvm.bswap.i64(i64)"),
        "expected i64 bswap decl:\n{endian_ir}"
    );
    // Static BE initializer must store byte-swapped constants:
    // 0x0800 -> 0x0008 (8), 0x1234 -> 0x3412 (13330), 0x01020304 -> 0x04030201 (67305985)
    assert!(
        endian_ir.contains("i16 8, i16 13330, i32 67305985"),
        "expected byte-swapped static constants in DEFAULT_ETH:\n{endian_ir}"
    );
    // `@little_endian` function on LE target must NOT emit bswap calls
    let use_le_ir = endian_ir
        .split("define dso_local i32 @use_le(")
        .nth(1)
        .expect("missing use_le");
    let use_le_ir = use_le_ir.split("\n}\n").next().unwrap_or(use_le_ir);
    assert!(
        !use_le_ir.contains("llvm.bswap"),
        "@little_endian on LE target should not emit bswap:\n{use_le_ir}"
    );

    // 5. `@big_endian` / `@little_endian` error cases (E0014).
    check_err_code(
        "@big_endian\n@little_endian\nstruct Both { x: u32 }\n",
        "E0014",
    );
    check_err_code("@big_endian\nstruct PtrField { p: *const u8 }\n", "E0014");
    check_err_code("@big_endian\nstruct UsizeField { n: usize }\n", "E0014");
    check_err_code(
        "enum Tagged { A, B(u16) }\n@big_endian\nstruct Bad { e: Tagged }\n",
        "E0014",
    );
    check_err_code(
        "@big_endian\nstruct AtomicField { a: AtomicU32 }\n",
        "E0014",
    );
    check_err_code(
        "struct Unannotated { x: u16 }\n@big_endian\nstruct Outer { u: Unannotated }\n",
        "E0014",
    );
    check_err_code("@big_endian\nfn bad() {}\n", "E0014");
    check_err_code("@little_endian\nstatic X: u32 = 1;\n", "E0014");

    // Taking pointer or slice of multi-byte field inside endian struct is forbidden (E0014).
    check_err_code(
        r#"
@big_endian
struct Hdr { len: u16, ports: [u16; 2] }
fn bad(h: *Hdr) -> *const u16 { return &h.len; }
"#,
        "E0014",
    );
    check_err_code(
        r#"
@little_endian
struct Hdr { len: u16, ports: [u16; 2] }
fn bad(h: *Hdr) -> *u16 { return &mut h.len; }
"#,
        "E0014",
    );
    check_err_code(
        r#"
@big_endian
struct Hdr { len: u16, ports: [u16; 2] }
fn bad(h: *Hdr) -> *const u16 { return &h.ports[0]; }
"#,
        "E0014",
    );
    check_err_code(
        r#"
@big_endian
struct Hdr { len: u16, ports: [u16; 2] }
fn bad(h: *Hdr) -> []const u16 { return h.ports[0..2]; }
"#,
        "E0014",
    );
    check_err_code(
        r#"
@big_endian
@bitfield(u16)
struct Flags { syn: bit 1 }
fn bad(f: *Flags) -> *const u16 { return &f.raw; }
"#,
        "E0014",
    );
}

#[test]
fn phase1_pub_visibility_rules_and_fmt() {
    let dir = std::env::temp_dir().join(format!("mantle_pub_vis_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let lib_src = r#"pub const MAX: u32 = 64;
const SECRET_CONST: u32 = 7;

pub struct Boxed {
    pub tag: u32,
    secret: u32,
}

impl Boxed {
    pub fn new(t: u32, s: u32) -> Self {
        return Boxed { tag: t, secret: s };
    }
    pub fn read_secret(&self) -> u32 {
        return self.internal();
    }
    fn internal(&self) -> u32 {
        return self.secret + SECRET_CONST;
    }
}

fn helper() -> u32 {
    return 100;
}

pub fn run_ok() -> u32 {
    return helper();
}
"#;
    std::fs::write(dir.join("lib.mantle"), lib_src).unwrap();

    // 1. Positive: pub items, pub field, pub methods, and local helper shadowing private helper
    let ok_path = dir.join("ok.mantle");
    std::fs::write(
        &ok_path,
        r#"import lib from "lib.mantle";
import "lib.mantle";

fn helper() -> u32 {
    return 1;
}

fn main_ok() -> u32 {
    let b: lib.Boxed = lib.Boxed::new(3, 5);
    return b.tag + b.read_secret() + lib.MAX + lib.run_ok() + helper();
}
"#,
    )
    .unwrap();
    let board = mantle::layout::BoardProfile::riscv64_qemu_virt();
    mantle::driver::check_file(&ok_path, &board).expect("valid pub usage should pass");

    // 2. Negative cases: private fn, private const, private field, struct lit with private field, private method, offset_of private field
    let bad_cases = [
        (
            "import lib from \"lib.mantle\";\nfn f() -> u32 { return lib.SECRET_CONST; }\n",
            "private const",
        ),
        (
            "import lib from \"lib.mantle\";\nfn f() -> u32 { return lib.helper(); }\n",
            "private fn",
        ),
        (
            "import lib from \"lib.mantle\";\nfn f() -> u32 { let b: lib.Boxed = lib.Boxed::new(1, 2); return b.secret; }\n",
            "private field read",
        ),
        (
            "import lib from \"lib.mantle\";\nfn f() -> lib.Boxed { return lib.Boxed { tag: 1, secret: 2 }; }\n",
            "struct lit with private field",
        ),
        (
            "import lib from \"lib.mantle\";\nfn f() -> u32 { let b: lib.Boxed = lib.Boxed::new(1, 2); return b.internal(); }\n",
            "private method",
        ),
        (
            "import lib from \"lib.mantle\";\nfn f() -> usize { return offset_of(lib.Boxed, secret); }\n",
            "offset_of private field",
        ),
    ];
    for (i, (src, desc)) in bad_cases.iter().enumerate() {
        let p = dir.join(format!("bad_{i}.mantle"));
        std::fs::write(&p, src).unwrap();
        let err = mantle::driver::check_file(&p, &board)
            .expect_err(&format!("expected E0085 for {desc}"));
        assert!(
            err.contains("E0085"),
            "expected E0085 for {desc}, got:\n{err}"
        );
    }

    // 3. Formatter round-trip on `pub` syntax
    let formatted = mantle::fmt::format_source(lib_src).expect("format failed");
    assert_eq!(
        formatted, lib_src,
        "pub syntax should format cleanly and idempotently"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn phase1_minimal_generics_frontend_effects_and_errors() {
    // 1. Generic struct + const N + static_assert + generic enum + nested `>>` + generic fn + type alias
    let src = r#"struct Ring<T, const N: usize> {
    buf: [T; N],
    len: usize,
}

impl<T, const N: usize> Ring<T, N> {
    fn new(zero: T) -> Self {
        static_assert(N > 0 && (N & (N - 1)) == 0, "power of two required");
        return Ring { buf: [zero; N], len: 0 };
    }
    fn push(&mut self, v: T) -> bool {
        if self.len >= N {
            return false;
        }
        self.buf[self.len] = v;
        self.len += 1;
        return true;
    }
    fn cap(&self) -> usize {
        return N;
    }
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

type IoRes<T> = Result<T, u8>;

fn id<T>(x: T) -> T {
    return x;
}

fn byte_size<T>() -> usize {
    return size_of(T);
}

@irq_safe
fn irq_demo() -> usize {
    let mut r: Ring<u8, 8> = Ring::new(0);
    let _ = r.push(42);
    let nested: Option<Option<u8>> = Option::Some(Option::Some(7));
    let _ok: bool = nested.is_some();
    let res: IoRes<u32> = Result::Ok(id::<u32>(9));
    let v: u32 = match res {
        Result::Ok(x) => x,
        Result::Err(_) => 0,
    };
    return r.cap() + byte_size::<u64>() + (v as usize);
}
"#;
    let ir = check_ok(src);
    assert!(ir.contains("Ring__u8__8__push"));
    assert!(ir.contains("id__u32"));

    // Formatter preserves generic angle brackets cleanly
    let formatted = mantle::fmt::format_source(src).expect("format generics failed");
    assert!(formatted.contains("struct Ring<T, const N: usize>"));
    assert!(formatted.contains("Option<Option<u8>>"));
    assert!(formatted.contains("id::<u32>(9)"));

    // 2. Conditional effect inference on FPU board: Ring<u8, 4> works in @irq_safe, Ring<f32, 4> works in main,
    //    but calling Ring<f32, 4>::push inside @irq_safe is rejected with E0303!
    let fp_board = mantle::layout::BoardProfile::riscv64_qemu_virt_fp();
    let fp_ok = r#"
struct Boxed<T> { val: T }
impl<T> Boxed<T> {
    fn set(&mut self, v: T) { self.val = v; }
}
@irq_safe
fn irq_ok() {
    let mut b: Boxed<u32> = Boxed { val: 1 };
    b.set(2);
}
fn main_fp() {
    let mut b: Boxed<f32> = Boxed { val: 1.0 };
    b.set(2.5);
}
"#;
    assert!(
        mantle::driver::check_source("fp_ok.mantle", fp_ok, &fp_board).is_ok(),
        "generic method on f32 in main + u32 in @irq_safe should succeed"
    );

    let fp_bad = r#"
struct Boxed<T> { val: T }
impl<T> Boxed<T> {
    fn set(&mut self, v: T) { self.val = v; }
}
@irq_safe
fn irq_bad(b: *Boxed<f32>) {
    b.set(2.5);
}
"#;
    let fp_err = mantle::driver::check_source("fp_bad.mantle", fp_bad, &fp_board)
        .expect_err("expected E0303/E0304 calling f32 generic method from @irq_safe");
    let rendered = fp_err.render_all("fp_bad.mantle", fp_bad);
    assert!(
        rendered.contains("E0303") || rendered.contains("E0304"),
        "got:\n{rendered}"
    );

    // 3. Error cases: wrong arity, missing args, static_assert failure on const N, uninferrable type
    check_err_code(
        r#"
struct Ring<T, const N: usize> { buf: [T; N] }
fn bad(r: Ring<u8>) {}
"#,
        "E0039",
    );
    check_err_code(
        r#"
struct Ring<T, const N: usize> { buf: [T; N] }
impl<T, const N: usize> Ring<T, N> {
    fn new(z: T) -> Self {
        static_assert((N & (N - 1)) == 0);
        return Ring { buf: [z; N] };
    }
}
fn bad() -> Ring<u8, 6> { return Ring::new(0); }
"#,
        "E0504",
    );
    check_err_code(
        r#"
enum Option<T> { None, Some(T) }
fn bad() { let _x = Option::None; }
"#,
        "E0039",
    );
}

#[test]
fn phase1_maybe_uninit_storage_ir_and_errors() {
    let ir = check_ok(
        r#"
struct Desc { addr: u64, len: u16 }

struct Ring<T, const N: usize> {
    buf: [MaybeUninit<T>; N],
    len: usize,
}

impl<T, const N: usize> Ring<T, N> {
    fn new() -> Self {
        return Ring {
            buf: [MaybeUninit::uninit(); N],
            len: 0,
        };
    }
    fn push(&mut self, v: T) {
        self.buf[self.len].write(v);
        self.len += 1;
    }
    fn get(&self, i: usize) -> T {
        return self.buf[i].assume_init();
    }
}

static mut STATIC_RING: Ring<Desc, 8> = Ring {
    buf: [MaybeUninit::uninit(); 8],
    len: 0,
};

fn demo() -> u16 {
    let mut r: Ring<Desc, 4> = Ring::new();
    r.push(Desc { addr: 0x1000, len: 64 });
    let z: MaybeUninit<Desc> = MaybeUninit::zeroed();
    let p: *const Desc = z.as_ptr();
    let d: Desc = r.get(0);
    return d.len + p.len + STATIC_RING.len as u16;
}
"#,
    );
    // Static MaybeUninit array emits zeroinitializer in .bss (0 image bytes)
    assert!(
        ir.contains("@STATIC_RING = ") && ir.contains("%struct.Ring__Desc__8 zeroinitializer"),
        "expected zeroinitializer for STATIC_RING:\n{ir}"
    );
    assert!(ir.contains("size_of") || ir.contains("Ring__Desc__4__new"));

    // Immutable MaybeUninit rejects .write() and .as_mut_ptr()
    check_err_code(
        r#"
fn bad() {
    let slot: MaybeUninit<u32> = MaybeUninit::uninit();
    slot.write(1);
}
"#,
        "E0061",
    );
    check_err_code(
        r#"
fn bad() {
    let slot: MaybeUninit<u32> = MaybeUninit::uninit();
    let _p: *u32 = slot.as_mut_ptr();
}
"#,
        "E0061",
    );
    check_err_code(
        r#"
fn bad() {
    let _x = MaybeUninit::uninit();
}
"#,
        "E0039",
    );
}

#[test]
fn phase1_try_question_operator_errors_and_fmt() {
    let src = r#"enum Option<T> {
    None,
    Some(T),
}

enum Result<T, E> {
    Ok(T),
    Err(E),
}

fn step(x: u32) -> Result<u32, u8> {
    if x == 0 {
        return Result::Err(1);
    }
    return Result::Ok(x + 1);
}

fn chain(x: u32) -> Result<u32, u8> {
    let a: u32 = step(x)?;
    let b: u32 = step(a)?;
    return Result::Ok(b);
}
"#;
    let _ir = check_ok(src);
    let formatted = mantle::fmt::format_source(src).expect("format ? failed");
    assert!(formatted.contains("step(x)?;"));

    // Mismatched error type
    check_err_code(
        r#"
enum Result<T, E> { Ok(T), Err(E) }
fn inner() -> Result<u32, u8> { return Result::Err(1); }
fn outer() -> Result<u32, u16> {
    let v: u32 = inner()?;
    return Result::Ok(v);
}
"#,
        "E0079",
    );
    // `?` in non-Result/Option function
    check_err_code(
        r#"
enum Option<T> { None, Some(T) }
fn inner() -> Option<u32> { return Option::None; }
fn outer() -> u32 { return inner()?; }
"#,
        "E0079",
    );
    // `?` forbidden inside defer
    check_err_code(
        r#"
enum Option<T> { None, Some(T) }
fn inner() -> Option<u32> { return Option::None; }
fn outer() -> Option<u32> {
    defer { let _ = inner()?; }
    return Option::Some(1);
}
"#,
        "E0057",
    );
}

#[test]
fn phase2_atomic_orderings_cpu_relax_and_cache_intrinsics() {
    let src = r#"
static CNT: AtomicU32 = 0;

fn spin_and_sync(addr: usize, len: usize) -> u32 {
    let v: u32 = CNT.load(Order::Relaxed);
    CNT.store(v +% 1, Order::SeqCst);
    let _ = CNT.add(1, Order::Relaxed);
    let _ = CNT.swap(2, Order::AcqRel);
    let _ = CNT.cas(2, 3, Order::SeqCst, Order::Relaxed);
    cpu_relax();
    dcache_clean(addr, len);
    dcache_invalidate(addr, len);
    dcache_clean_invalidate(addr, len);
    icache_invalidate(addr, len);
    return CNT.load(Order::Acquire);
}
"#;
    let rv_ir = check_ok(src);
    assert!(rv_ir.contains("load atomic i32, ptr @CNT monotonic"));
    assert!(rv_ir.contains("store atomic i32") && rv_ir.contains("seq_cst"));
    assert!(rv_ir.contains("atomicrmw add ptr @CNT, i32 1 monotonic"));
    assert!(rv_ir.contains("atomicrmw xchg ptr @CNT, i32 2 acq_rel"));
    assert!(rv_ir.contains("cmpxchg ptr @CNT, i32 2, i32 3 seq_cst monotonic"));
    assert!(rv_ir.contains(".insn i 0x0f, 0, x0, x0, 0x010"));
    assert!(rv_ir.contains("fence.i"));

    let a64_ir = check_source("test.mantle", src, &BoardProfile::aarch64_qemu_virt())
        .expect("aarch64 cache/relax check failed")
        .llvm_ir;
    assert!(a64_ir.contains("yield"));
    assert!(a64_ir.contains("dc cvac"));
    assert!(a64_ir.contains("dc ivac"));
    assert!(a64_ir.contains("dc civac"));
    assert!(a64_ir.contains("ic ivau"));

    let x64_ir = check_source("test.mantle", src, &BoardProfile::x86_64_freestanding())
        .expect("x86_64 cache/relax check failed")
        .llvm_ir;
    assert!(x64_ir.contains("pause"));
    assert!(x64_ir.contains("clflush"));

    // Invalid atomic orderings rejected with E0607
    check_err_code(
        "static A: AtomicU32 = 0;\nfn f() -> u32 { return A.load(Order::Release); }\n",
        "E0607",
    );
    check_err_code(
        "static A: AtomicU32 = 0;\nfn f() { A.store(1, Order::Acquire); }\n",
        "E0607",
    );
    check_err_code(
        "static A: AtomicU32 = 0;\nfn f() -> bool { return A.cas(0, 1, Order::AcqRel, Order::Release); }\n",
        "E0607",
    );
}

#[test]
fn phase2_smp_per_core_no_alloc_and_memory_regions() {
    // 1. `@no_alloc` + `@alloc` transitive call-graph enforcement (`E0303`)
    check_ok(
        r#"
@alloc
fn pool_alloc() -> u32 { return 1; }

fn wrapper() -> u32 { return pool_alloc(); }

@no_alloc
fn pure_helper(x: u32) -> u32 { return x +% 1; }

@no_alloc
fn fast_path() -> u32 { return pure_helper(4); }

fn init() -> u32 { return wrapper() +% fast_path(); }
"#,
    );
    // Direct and transitive `@alloc` calls from `@no_alloc` or `@irq` fail with E0303
    check_err_code(
        r#"
@alloc
fn pool_alloc() -> u32 { return 1; }

fn middle() -> u32 { return pool_alloc(); }

@no_alloc
fn bad() -> u32 { return middle(); }
"#,
        "E0303",
    );
    check_err_code(
        r#"
@alloc
@no_alloc
fn contradictory() -> u32 { return 1; }
"#,
        "E0303",
    );

    // 2. Under `[target] smp = true`, `critical { ... }` guards `@per_core` statics,
    //    but does NOT guard global `static mut`s shared with `@irq` (`E0601`).
    let mut smp_board = BoardProfile::riscv64_qemu_virt();
    smp_board.smp = true;

    let smp_bad = r#"
static mut GLOBAL: u32 = 0;

@irq
fn isr() { GLOBAL = 1; }

@entry
fn main() -> ! {
    critical { GLOBAL = 2; }
    loop {}
}
"#;
    let err = check_source("smp_bad.mantle", smp_bad, &smp_board).unwrap_err();
    assert!(
        err.items().iter().any(|d| d.code == "E0601"),
        "expected E0601 under smp=true for global static in critical: {:?}",
        err.items()
    );

    let smp_ok = r#"
@per_core
static mut LOCAL_TICK: u32 = 0;

@irq
fn isr() { LOCAL_TICK +%= 1; }

@entry
fn main() -> ! {
    let mut x: u32 = 0;
    critical { x = LOCAL_TICK; }
    let _ = x;
    loop {}
}
"#;
    let smp_ir = check_source("smp_ok.mantle", smp_ok, &smp_board)
        .expect("@per_core static should be guarded by local critical under smp=true")
        .llvm_ir;
    assert!(
        smp_ir.contains("section \".percpu\""),
        "expected .percpu section on @per_core static:\n{smp_ir}"
    );

    // 3. Multi-region `[memory.<name>]` in `mantle.toml` generates MEMORY/SECTIONS + linker symbols
    let dir = std::env::temp_dir().join(format!("mantle_phase2_regions_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("mantle.toml"),
        r#"[package]
name = "regions"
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
perms = "rw"
noload = true
sections = [".dma"]
"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("src/main.mantle"),
        r#"extern symbol __dma_start;
extern symbol __dma_end;
extern symbol __percpu_start;

@section(".dma")
static mut DMA_POOL: [u8; 256] = [0; 256];

@entry
fn main() -> ! {
    let _a: usize = __dma_start + __dma_end + __percpu_start;
    DMA_POOL[0] = 1;
    loop {}
}
"#,
    )
    .unwrap();
    let manifest = mantle::project::load_manifest(&dir.join("mantle.toml")).unwrap();
    assert!(manifest.board.smp);
    assert_eq!(manifest.board.extra_regions.len(), 1);
    let ld = manifest.board.generate_linker_script("__mantle_reset");
    assert!(ld.contains("DMA (rw) : ORIGIN = 0x84000000, LENGTH = 0x400000"));
    assert!(ld.contains(".dma (NOLOAD) : ALIGN(8)"));
    assert!(ld.contains("__dma_start = .;"));
    assert!(ld.contains(".percpu (NOLOAD)"));
    let out = mantle::driver::check_file(&manifest.entry, &manifest.board).unwrap();
    assert!(
        !out.diags.has_warnings(),
        "expected zero W0003 warnings for __dma_start/__percpu_start: {:?}",
        out.diags.items()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn phase3_fn_ptrs_effects_indirect_safety_and_tasks() {
    // 1. Effect-typed fn pointers, sound widening, static vtables, dispatch tables, and `@task`
    let ir = check_ok(
        r#"
struct DriverOps {
    apply: @no_fp fn(u32) -> u32,
}

@irq_safe
fn fast_inc(x: u32) -> u32 { return x +% 1; }

@no_fp
fn fast_dbl(x: u32) -> u32 { return x *% 2; }

static OPS: DriverOps = DriverOps { apply: fast_inc };
static TABLE: [@no_fp fn(u32) -> u32; 2] = [fast_inc, fast_dbl];

fn register_c(cb: extern "C" fn(u32) -> u32) -> u32 {
    return cb(10);
}

@task(stack = "4K")
fn worker() -> ! {
    loop {}
}

@no_fp
fn spawn(entry: fn() -> !) -> usize {
    return entry as usize;
}

@no_fp
fn run(idx: usize, x: u32) -> u32 {
    let cb: @no_fp fn(u32) -> u32 = fast_inc; // @irq_safe widens to @no_fp
    let a: u32 = cb(x);
    let b: u32 = OPS.apply(a);
    let c: u32 = TABLE[idx](b);
    let _ = spawn(worker);
    return c;
}

fn call_c() -> u32 {
    return register_c(fast_dbl);
}
"#,
    );
    assert!(ir.contains("@OPS = ") && ir.contains("@fast_inc"));
    assert!(ir.contains("call i32 %"));
    assert!(ir.contains("section \".text.task\""));

    // 2. Effect narrowing rejected (`E0303`)
    check_err_code(
        r#"
fn plain(x: u32) -> u32 { return x; }
fn bad() {
    let _f: @irq_safe fn(u32) -> u32 = plain;
}
"#,
        "E0303",
    );
    // Calling non-@irq_safe fn ptr from @irq_safe rejected (`E0303`)
    check_err_code(
        r#"
@irq_safe
fn bad(cb: fn(u32) -> u32) -> u32 {
    return cb(1);
}
"#,
        "E0303",
    );

    // 3. Sound indirect recursion detection (`E0401`)
    check_err_code(
        r#"
fn b(x: u32) -> u32 { return a(x); }
fn a(x: u32) -> u32 {
    let f: fn(u32) -> u32 = b;
    return f(x);
}
"#,
        "E0401",
    );

    // 4. Sound indirect IRQ shared-state race detection (`E0601`)
    check_err_code(
        r#"
static mut SHARED: u32 = 0;

@irq_safe
fn writer() { SHARED = 1; }

static CB: @irq_safe fn() = writer;

@irq
fn timer_isr() {
    CB();
}

@entry
fn main() -> ! {
    let _x: u32 = SHARED;
    loop {}
}
"#,
        "E0601",
    );

    // 5. `@task` must return `!` (`E0302`)
    check_err_code(
        r#"
@task(stack = "4K")
fn bad_task() -> u32 { return 0; }
"#,
        "E0302",
    );
}

#[test]
fn target_privilege_mode_manifest_validation_and_ir() {
    use mantle::codegen_llvm::{CodegenOptions, emit_test_llvm_ir_with_options};
    use mantle::diag::FileMap;
    use mantle::layout::PrivilegeMode;
    use mantle::project::load_manifest;
    use mantle::qemu::qemu_args;
    use std::path::Path;

    // 1. PrivilegeMode parsing and architecture validation
    assert_eq!(
        PrivilegeMode::parse("supervisor"),
        Some(PrivilegeMode::Supervisor)
    );
    assert_eq!(PrivilegeMode::parse("el2"), Some(PrivilegeMode::El2));
    assert_eq!(PrivilegeMode::parse("invalid"), None);

    let mut rv_s = BoardProfile::riscv64_qemu_virt_fp();
    rv_s.privilege = PrivilegeMode::Supervisor;
    assert!(rv_s.validate_privilege().is_ok());
    // RISC-V supervisor keeps `-bios none` untouched in QEMU args
    let rv_args = qemu_args(&rv_s, Path::new("kernel.elf"));
    assert!(rv_args.windows(2).any(|w| w == ["-bios", "none"]));

    let mut bad_rv = BoardProfile::riscv64_qemu_virt();
    bad_rv.privilege = PrivilegeMode::El2;
    assert!(bad_rv.validate_privilege().is_err());

    let mut aa64_el2 = BoardProfile::aarch64_qemu_virt();
    aa64_el2.privilege = PrivilegeMode::El2;
    aa64_el2.smp = true;
    assert!(aa64_el2.validate_privilege().is_ok());
    let aa64_args = qemu_args(&aa64_el2, Path::new("boot.elf"));
    assert!(
        aa64_args
            .windows(2)
            .any(|w| w == ["-machine", "virt,virtualization=on"]),
        "expected virtualization=on for AArch64 EL2: {aa64_args:?}"
    );

    let mut bad_aa64 = BoardProfile::aarch64_qemu_virt();
    bad_aa64.privilege = PrivilegeMode::Supervisor;
    assert!(bad_aa64.validate_privilege().is_err());

    // 2. Manifest `[target] privilege = ...` parsing & error rejection
    let tmp = std::env::temp_dir().join(format!("mantle_priv_manifest_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("src")).unwrap();
    std::fs::write(
        tmp.join("src/main.mantle"),
        "@entry\nfn kmain() -> ! { loop { cpu_wait(); } }\n",
    )
    .unwrap();
    std::fs::write(
        tmp.join("mantle.toml"),
        "[package]\nname = \"s_kern\"\nentry = \"src/main.mantle\"\n[target]\nboard = \"riscv64-qemu-virt\"\nprivilege = \"supervisor\"\n",
    )
    .unwrap();
    let m = load_manifest(&tmp.join("mantle.toml")).expect("valid supervisor manifest");
    assert_eq!(m.board.privilege, PrivilegeMode::Supervisor);

    std::fs::write(
        tmp.join("mantle.toml"),
        "[package]\nname = \"bad\"\nentry = \"src/main.mantle\"\n[target]\nboard = \"x86_64-pvh\"\nprivilege = \"supervisor\"\n",
    )
    .unwrap();
    assert!(load_manifest(&tmp.join("mantle.toml")).is_err());
    let _ = std::fs::remove_dir_all(&tmp);

    // 3. RISC-V Supervisor IR: `"interrupt"="supervisor"`, `sstatus` in critical & FPU init, `stvec`/`sepc`/`sret` in test harness
    let rv_src = r#"
static mut COUNT: u64 = 0;

@irq
fn s_irq() {
    COUNT +%= 1;
}

fn read_safe() -> u64 {
    let mut v: u64 = 0;
    critical {
        v = COUNT;
    }
    return v;
}

fn read_with_asm() -> u64 {
    let mut v: u64 = 0;
    critical {
        asm("nop");
        v = COUNT;
    }
    return v;
}

@test
fn t_ok() {
    assert_eq(1 + 1, 2);
}

@entry
fn kmain() -> ! {
    let _ = read_safe() +% read_with_asm();
    loop { cpu_wait(); }
}
"#;
    let rv_out = check_source("rv_s.mantle", rv_src, &rv_s).unwrap();
    assert!(rv_out.llvm_ir.contains("\"interrupt\"=\"supervisor\""));
    assert!(rv_out.llvm_ir.contains("csrrci $0, sstatus, 2"));
    assert!(rv_out.llvm_ir.contains("csrw sstatus, $0"));
    assert!(rv_out.llvm_ir.contains("and i64 %"));
    assert!(rv_out.llvm_ir.contains("csrs sstatus, $0"));
    assert!(rv_out.llvm_ir.contains("csrs sstatus, a0"));
    assert!(!rv_out.llvm_ir.contains("mstatus"));

    let mut fm = FileMap::new();
    fm.add_file("rv_s.mantle", rv_src.into());
    let rv_test_ir = emit_test_llvm_ir_with_options(
        &rv_out.mir,
        &rv_s.target_triple,
        rv_s.ptr_bits,
        false,
        CodegenOptions {
            privilege: PrivilegeMode::Supervisor,
            ..CodegenOptions::default()
        },
        None,
        &fm,
        None,
    );
    assert!(rv_test_ir.contains("csrw stvec, t0"));
    assert!(rv_test_ir.contains("csrw sepc, t0"));
    assert!(rv_test_ir.contains("sret"));
    assert!(!rv_test_ir.contains("csrw mtvec"));

    // 4. AArch64 EL2 IR: `cptr_el2`, `vbar_el2`, `tlbi alle2is`, `tlbi vae2is`, test harness `vbar_el2`/`elr_el2`
    let aa64_src = r#"
@irq(vector = "irq")
fn el2_irq() {}

@test
fn t_el2() { assert(true); }

@entry
fn kmain() -> ! {
    tlb_invalidate();
    tlb_invalidate_addr(0x4000_0000);
    loop { cpu_wait(); }
}
"#;
    let aa64_out = check_source("aa64_el2.mantle", aa64_src, &aa64_el2).unwrap();
    assert!(aa64_out.llvm_ir.contains("cptr_el2"));
    assert!(aa64_out.llvm_ir.contains("msr vbar_el2"));
    assert!(!aa64_out.llvm_ir.contains("cpacr_el1"));
    assert!(!aa64_out.llvm_ir.contains("vbar_el1"));
    assert!(aa64_out.llvm_ir.contains("tlbi alle2is"));
    assert!(aa64_out.llvm_ir.contains("tlbi vae2is, $0"));

    let mut fm2 = FileMap::new();
    fm2.add_file("aa64_el2.mantle", aa64_src.into());
    let aa64_test_ir = emit_test_llvm_ir_with_options(
        &aa64_out.mir,
        &aa64_el2.target_triple,
        aa64_el2.ptr_bits,
        false,
        CodegenOptions {
            privilege: PrivilegeMode::El2,
            smp: true,
            ..CodegenOptions::default()
        },
        None,
        &fm2,
        None,
    );
    assert!(aa64_test_ir.contains("msr vbar_el2"));
    assert!(aa64_test_ir.contains("msr elr_el2"));
}

#[test]
fn boot_arg_preserving_entry_params_validation_and_ir() {
    let rv = BoardProfile::riscv64_qemu_virt();
    let aa64 = BoardProfile::aarch64_qemu_virt();
    let pvh = BoardProfile::x86_64_pvh();
    let x64 = BoardProfile::x86_64_freestanding();
    let cm4 = BoardProfile::arm_cortex_m4();

    // 1. Valid `@entry` with 1..4 scalar/pointer/@transparent params
    let src_rv = r#"
@transparent
struct PhysAddr { raw: usize }
static mut BIG: [u8; 256] = [0; 256];

@entry
fn boot(hartid: usize, dtb: PhysAddr, arg2: *const u8, arg3: u32) -> ! {
    BIG[0] = (hartid +% dtb.raw +% (arg2 as usize) +% (arg3 as usize)) as u8;
    loop { cpu_wait(); }
}
"#;
    let out_rv = check_source("boot_rv.mantle", src_rv, &rv).unwrap();
    assert!(
        out_rv.llvm_ir.contains(
            "define dso_local void @boot(i64 %arg.0, i64 %arg.1, ptr %arg.2, i32 %arg.3)"
        )
    );
    assert!(
        out_rv.llvm_ir.contains("la t0, __bss_start") && out_rv.llvm_ir.contains("sd t4, 24(t0)"),
        "RISC-V __mantle_reset with boot args must use t0..t6 instead of clobbering a0..a5"
    );

    let src_simple = r#"
static mut X: u64 = 0;
@entry
fn boot(dtb: *const u8) -> ! {
    X = dtb as usize as u64;
    loop { cpu_wait(); }
}
"#;
    let out_aa64 = check_source("boot_aa64.mantle", src_simple, &aa64).unwrap();
    assert!(out_aa64.llvm_ir.contains("adrp x9, __stack_top"));
    assert!(out_aa64.llvm_ir.contains("adrp x9, __bss_start"));

    let out_pvh = check_source("boot_pvh.mantle", src_simple, &pvh).unwrap();
    assert!(out_pvh.llvm_ir.contains("movl %ebx, %edi"));

    let out_x64 = check_source("boot_x64.mantle", src_simple, &x64).unwrap();
    assert!(out_x64.llvm_ir.contains("movq %rdi, %r12"));
    assert!(out_x64.llvm_ir.contains("movq %r12, %rdi"));

    let src_cm4 = r#"
static mut X: u32 = 0;
@entry
fn boot(a0: u32, a1: *const u8) -> ! {
    X = a0 +% (a1 as usize as u32);
    loop { cpu_wait(); }
}
"#;
    let out_cm4 = check_source("boot_cm4.mantle", src_cm4, &cm4).unwrap();
    assert!(out_cm4.llvm_ir.contains("push {r0-r3}"));
    assert!(out_cm4.llvm_ir.contains("pop {r0-r3}"));

    // Zero-arg Cortex-M `@entry` should NOT emit push/pop overhead
    let out_cm4_zero = check_source(
        "zero_cm4.mantle",
        "@entry\nfn kmain() -> ! { loop { cpu_wait(); } }\n",
        &cm4,
    )
    .unwrap();
    assert!(!out_cm4_zero.llvm_ir.contains("push {r0-r3}"));

    // 2. Reject invalid `@entry` parameter forms (`E0302`)
    // `@entry @naked` with params
    check_err_code(
        "@entry\n@naked\nfn _start(x: usize) -> ! { asm(\"j _start\", options(noreturn)); }\n",
        "E0302",
    );
    // > 4 params
    check_err_code(
        "@entry\nfn boot(a: usize, b: usize, c: usize, d: usize, e: usize) -> ! { loop {} }\n",
        "E0302",
    );
    // Non-scalar struct param
    check_err_code(
        "struct Pair { a: u32, b: u32 }\n@entry\nfn boot(p: Pair) -> ! { loop {} }\n",
        "E0302",
    );
    // Slice param
    check_err_code("@entry\nfn boot(s: []const u8) -> ! { loop {} }\n", "E0302");
    // 64-bit integer param on 32-bit target (doesn't fit single GPR)
    let cm4_bad = check_source(
        "bad_cm4_u64.mantle",
        "@entry\nfn boot(x: u64) -> ! { loop {} }\n",
        &cm4,
    );
    let err_diags = cm4_bad.unwrap_err();
    assert!(
        err_diags.items().iter().any(|d| d.code == "E0302"),
        "expected E0302 for u64 @entry param on 32-bit target"
    );
}

#[test]
fn pinned_asm_register_operands_validation_fmt_and_ir() {
    use mantle::fmt::format_source;

    let rv = BoardProfile::riscv64_qemu_virt();

    // 1. Positive: `in("a7")`, `in("a6")`, `in("a0")` + `lateout("a0")`, `inout("a1")`, `out("t0")`
    let src = r#"
fn sbi_call(eid: usize, fid: usize, a0: usize, a1: usize) -> usize {
    let mut err: usize = 0;
    let mut val: usize = a1;
    let mut tmp: usize = 0;
    asm(
        "ecall",
        in("a7") eid,
        in("a6") fid,
        in("a0") a0,
        lateout("a0") err,
        inout("a1") val,
        out("t0") tmp,
    );
    return err +% val +% tmp;
}

fn handoff(hartid: usize, dtb: usize) -> ! {
    asm(
        "mret",
        in("a0") hartid,
        in("a1") dtb,
        options(noreturn),
    );
}
"#;
    let out = check_source("pinned_asm.mantle", src, &rv).unwrap();
    assert!(
        out.llvm_ir
            .contains("\"={a0},={a1},=&{t0},{a7},{a6},{a0},{a1}\""),
        "unexpected pinned asm constraints:\n{}",
        out.llvm_ir
    );
    assert!(
        out.llvm_ir
            .contains("asm sideeffect \"mret\", \"{a0},{a1}\""),
        "unexpected mret pinned constraints:\n{}",
        out.llvm_ir
    );

    // Formatter round-trip with pinned asm operands
    let fmt_in = "fn f(h: usize, d: usize) -> ! {\n    asm(\"mret\", in(\"a0\") h, in(\"a1\") d, options(noreturn));\n}\n";
    let fmt_out = format_source(fmt_in).expect("fmt pinned asm");
    assert_eq!(format_source(&fmt_out).expect("fmt idempotent"), fmt_out);

    // 2. Negative: invalid register names and conflicts (`E0310`)
    check_err_code("fn f(x: u64) { asm(\"nop\", in(\"\") x); }\n", "E0310");
    check_err_code("fn f(x: u64) { asm(\"nop\", in(\"a0,r\") x); }\n", "E0310");
    check_err_code(
        "fn f(x: u64, y: u64) { asm(\"nop\", in(\"a0\") x, in(\"a0\") y); }\n",
        "E0310",
    );
    check_err_code(
        "fn f() { let mut a: u64 = 0; let mut b: u64 = 0; asm(\"nop\", out(\"a0\") a, lateout(\"a0\") b); }\n",
        "E0310",
    );
    check_err_code(
        "fn f(x: u64) { let mut y: u64 = 0; asm(\"nop\", in(\"a0\") x, out(\"a0\") y); }\n",
        "E0310",
    );
    check_err_code(
        "fn f(x: u64) { let mut y: u64 = 0; asm(\"nop\", inout(\"a0\") y, in(\"a0\") x); }\n",
        "E0310",
    );
    check_err_code(
        "fn f(x: u64) { asm(\"nop\", in(\"a0\") x, clobber(\"a0\")); }\n",
        "E0310",
    );
}

#[test]
fn cpu_wait_and_tlb_invalidate_intrinsics_and_lsp() {
    use mantle::lsp::LspServer;

    let src = r#"
@irq_safe
fn do_ops(va: usize) {
    tlb_invalidate();
    tlb_invalidate_addr(va);
    critical {
        cpu_wait();
    }
}
"#;
    // RISC-V
    let rv_out = check_source("tlb_rv.mantle", src, &BoardProfile::riscv64_qemu_virt()).unwrap();
    assert!(rv_out.llvm_ir.contains("\"sfence.vma\""));
    assert!(rv_out.llvm_ir.contains("\"sfence.vma $0, zero\""));
    assert!(rv_out.llvm_ir.contains("\"wfi\""));

    // AArch64 EL1 non-SMP vs SMP
    let aa64_up = check_source("tlb_aa64.mantle", src, &BoardProfile::aarch64_qemu_virt()).unwrap();
    assert!(aa64_up.llvm_ir.contains("tlbi vmalle1\\0Adsb sy\\0Aisb"));
    assert!(aa64_up.llvm_ir.contains("lshr i64"));
    assert!(aa64_up.llvm_ir.contains("tlbi vaae1, $0\\0Adsb sy\\0Aisb"));
    assert!(aa64_up.llvm_ir.contains("\"wfi\""));

    let mut aa64_smp = BoardProfile::aarch64_qemu_virt();
    aa64_smp.smp = true;
    let aa64_smp_out = check_source("tlb_aa64_smp.mantle", src, &aa64_smp).unwrap();
    assert!(
        aa64_smp_out
            .llvm_ir
            .contains("tlbi vmalle1is\\0Adsb ish\\0Aisb")
    );
    assert!(
        aa64_smp_out
            .llvm_ir
            .contains("tlbi vaae1is, $0\\0Adsb ish\\0Aisb")
    );

    // x86_64
    let x64_out = check_source("tlb_x64.mantle", src, &BoardProfile::x86_64_pvh()).unwrap();
    assert!(x64_out.llvm_ir.contains("movq %cr3, $0\\0Amovq $0, %cr3"));
    assert!(x64_out.llvm_ir.contains("invlpg ($0)"));
    assert!(x64_out.llvm_ir.contains("\"hlt\""));

    // ARM Cortex-M4
    let cm4_out = check_source("tlb_cm4.mantle", src, &BoardProfile::arm_cortex_m4()).unwrap();
    assert!(cm4_out.llvm_ir.contains("\"dsb sy\\0Aisb\""));
    assert!(cm4_out.llvm_ir.contains("\"wfi\""));

    // Arity / type errors
    check_err_code("fn f() { cpu_wait(1); }\n", "E0066");
    check_err_code("fn f() { tlb_invalidate(0); }\n", "E0066");
    check_err_code("fn f() { tlb_invalidate_addr(); }\n", "E0066");
    check_err_code("fn f() { tlb_invalidate_addr(true); }\n", "E0073");

    // LSP completions expose the new intrinsics
    let mut srv = LspServer::new(BoardProfile::riscv64_qemu_virt());
    let init =
        mantle::lsp::parse_json(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
            .unwrap();
    let _ = srv.handle_message(&init);
    let open = mantle::lsp::parse_json(
        r#"{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":"file:///t.mantle","languageId":"mantle","version":1,"text":"fn f() {\n    tlb_\n}\n"}}}"#,
    )
    .unwrap();
    let _ = srv.handle_message(&open);
    let comp_req = mantle::lsp::parse_json(
        r#"{"jsonrpc":"2.0","id":2,"method":"textDocument/completion","params":{"textDocument":{"uri":"file:///t.mantle"},"position":{"line":1,"character":8}}}"#,
    )
    .unwrap();
    let (resps, _) = srv.handle_message(&comp_req);
    let resp = resps[0].serialize();
    assert!(resp.contains("tlb_invalidate"), "{resp}");
    assert!(resp.contains("tlb_invalidate_addr"), "{resp}");
}

#[test]
fn cli_lsp_accepts_stdio_flag_and_handles_initialize_shutdown_exit() {
    use mantle::lsp::{JsonVal, parse_json};
    use std::io::Write;
    use std::process::{Command, Stdio};

    fn frame(body: &str) -> String {
        format!("Content-Length: {}\r\n\r\n{body}", body.len())
    }

    fn decode_frames(mut bytes: &[u8]) -> Vec<JsonVal> {
        let mut msgs = Vec::new();
        while !bytes.is_empty() {
            let header_end = bytes
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .expect("missing LSP header terminator in stdout");
            let headers = std::str::from_utf8(&bytes[..header_end]).expect("UTF-8 LSP headers");
            let len = headers
                .lines()
                .find_map(|line| {
                    let trimmed = line.trim();
                    trimmed
                        .strip_prefix("Content-Length:")
                        .or_else(|| trimmed.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .expect("missing Content-Length header");
            let body_start = header_end + 4;
            let body_end = body_start + len;
            assert!(
                body_end <= bytes.len(),
                "truncated LSP body: expected {len} bytes, got {}",
                bytes.len() - body_start
            );
            let body = std::str::from_utf8(&bytes[body_start..body_end]).expect("UTF-8 LSP body");
            msgs.push(parse_json(body).expect("valid JSON-RPC payload"));
            bytes = &bytes[body_end..];
        }
        msgs
    }

    let mut child = Command::new(env!("CARGO_BIN_EXE_mantle"))
        .args(["lsp", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn `mantle lsp --stdio`");

    {
        let mut stdin = child.stdin.take().expect("piped stdin");
        let input = [
            frame(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#),
            frame(r#"{"jsonrpc":"2.0","id":2,"method":"shutdown","params":null}"#),
            frame(r#"{"jsonrpc":"2.0","method":"exit","params":null}"#),
        ]
        .concat();
        stdin
            .write_all(input.as_bytes())
            .expect("failed to write LSP frames to stdin");
    }

    let output = child
        .wait_with_output()
        .expect("failed to wait for `mantle lsp --stdio`");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_ne!(
        output.status.code(),
        Some(2),
        "`mantle lsp --stdio` rejected --stdio with exit code 2: {stderr}"
    );
    assert!(
        output.status.success(),
        "`mantle lsp --stdio` failed with {:?}: {stderr}",
        output.status.code()
    );

    let responses = decode_frames(&output.stdout);
    assert_eq!(responses.len(), 2, "unexpected responses: {responses:?}");

    let init_resp = &responses[0];
    assert_eq!(init_resp.get("jsonrpc"), Some(&JsonVal::Str("2.0".into())));
    assert_eq!(init_resp.get("id"), Some(&JsonVal::Num(1)));
    let result = init_resp
        .get("result")
        .expect("initialize response missing result");
    assert!(
        matches!(result.get("capabilities"), Some(JsonVal::Obj(_))),
        "initialize response missing capabilities: {init_resp:?}"
    );
    assert_eq!(
        result.get("serverInfo").and_then(|s| s.get("name")),
        Some(&JsonVal::Str("mantle-lsp".into()))
    );

    let shutdown_resp = &responses[1];
    assert_eq!(
        shutdown_resp.get("jsonrpc"),
        Some(&JsonVal::Str("2.0".into()))
    );
    assert_eq!(shutdown_resp.get("id"), Some(&JsonVal::Num(2)));
    assert_eq!(shutdown_resp.get("result"), Some(&JsonVal::Null));
}

#[test]
fn signed_enum_discriminants_validation_ir_fmt_and_lsp() {
    // 1. Positive cases: i8/i32/i64 signed enums with negative discriminants, auto-increment,
    //    static init, comparisons, sign-extending casts, and exhaustive/wildcard match.
    let src = r#"pub enum ErrorCode: i32 {
    Ok = 0,
    InvalidOp = -1,
    InvalidArg = -2,
}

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
    Max = 9223372036854775807,
}

static DEFAULT_ERR: ErrorCode = ErrorCode::InvalidOp;

fn widen_err(e: ErrorCode) -> i64 {
    return e as i64;
}

fn widen_small(s: SmallErr) -> i32 {
    return s as i32;
}

fn check_err(e: ErrorCode, s: SmallErr, b: BigErr) -> i64 {
    let same: bool = e == DEFAULT_ERR;
    let diff: bool = e != ErrorCode::Ok;
    let m1: i32 = match e {
        ErrorCode::Ok => 0,
        ErrorCode::InvalidOp => -10,
        ErrorCode::InvalidArg => -20,
    };
    let m2: i32 = match s {
        SmallErr::Min => -128,
        SmallErr::AfterMin => -127,
        _ => widen_small(s),
    };
    let m3: i64 = match b {
        BigErr::Min => -1,
        BigErr::AfterMin => -2,
        BigErr::NegOne => -3,
        BigErr::Ok => 0,
        BigErr::Max => 1,
    };
    if same && diff {
        return widen_err(e) + (m1 as i64) + (m2 as i64) + m3;
    }
    return m3;
}
"#;
    let ir = check_ok(src);
    assert!(
        ir.contains("sext i32") && ir.contains("to i64"),
        "expected sign-extension for i32-backed enum cast to i64:\n{ir}"
    );
    assert!(
        ir.contains("sext i8") && ir.contains("to i32"),
        "expected sign-extension for i8-backed enum cast to i32:\n{ir}"
    );
    assert!(
        ir.contains("switch i32") && ir.contains("switch i8") && ir.contains("switch i64"),
        "expected signed-enum switches:\n{ir}"
    );

    // 2. Formatter round-trip preserves negative enum discriminants cleanly
    let formatted = mantle::fmt::format_source(src).expect("format signed enum source");
    assert_eq!(
        formatted, src,
        "formatted signed enum source should be canonical and idempotent"
    );
    assert_eq!(
        mantle::fmt::format_source(&formatted).unwrap(),
        formatted,
        "formatter idempotency failed"
    );

    // 3. Negative diagnostics: unsigned backing types and default (unspecified) backing type
    for backing in ["u8", "u16", "u32", "u64", "usize"] {
        let bad = format!("enum Bad: {backing} {{ Neg = -1 }}");
        check_err_code(&bad, "E0041");
    }
    check_err_code("enum DefaultUnsigned { Neg = -1 }", "E0041");

    // 4. Out-of-range discriminants and auto-increment overflow
    check_err_code("enum BadI8Low: i8 { A = -129 }", "E0041");
    check_err_code("enum BadI8High: i8 { A = 128 }", "E0041");
    check_err_code("enum BadI8Auto: i8 { Max = 127, Over }", "E0041");
    check_err_code("enum BadI64Low: i64 { A = -9223372036854775809 }", "E0041");
    check_err_code("enum BadI64High: i64 { A = 9223372036854775808 }", "E0041");
    check_err_code(
        "enum BadI64Auto: i64 { Max = 9223372036854775807, Over }",
        "E0041",
    );

    // 5. Duplicate discriminants (explicit and via auto-increment from negative)
    check_err_code("enum DupExplicit: i32 { A = -1, B = -1 }", "E0036");
    check_err_code("enum DupAuto: i32 { Ok = 0, Neg = -1, Collide }", "E0036");
    check_err_code("enum DupUnsigned: u8 { A = 2, B = 2 }", "E0036");

    // 6. LSP `::` completion shows signed negative values cleanly
    let mut server = mantle::lsp::LspServer::new(mantle::layout::BoardProfile::riscv64_qemu_virt());
    let uri = "file:///signed_enum.mantle";
    let lsp_src = "enum ErrorCode: i32 {\n    Ok = 0,\n    InvalidOp = -1,\n    InvalidArg = -2,\n}\nfn f() {\n    let e = ErrorCode::\n}\n";
    let open = mantle::lsp::JsonVal::Obj(vec![
        ("jsonrpc".into(), mantle::lsp::JsonVal::Str("2.0".into())),
        (
            "method".into(),
            mantle::lsp::JsonVal::Str("textDocument/didOpen".into()),
        ),
        (
            "params".into(),
            mantle::lsp::JsonVal::Obj(vec![(
                "textDocument".into(),
                mantle::lsp::JsonVal::Obj(vec![
                    ("uri".into(), mantle::lsp::JsonVal::Str(uri.into())),
                    ("text".into(), mantle::lsp::JsonVal::Str(lsp_src.into())),
                ]),
            )]),
        ),
    ]);
    let _ = server.handle_message(&open);
    let comp_req = mantle::lsp::JsonVal::Obj(vec![
        ("jsonrpc".into(), mantle::lsp::JsonVal::Str("2.0".into())),
        ("id".into(), mantle::lsp::JsonVal::Num(1)),
        (
            "method".into(),
            mantle::lsp::JsonVal::Str("textDocument/completion".into()),
        ),
        (
            "params".into(),
            mantle::lsp::JsonVal::Obj(vec![
                (
                    "textDocument".into(),
                    mantle::lsp::JsonVal::Obj(vec![(
                        "uri".into(),
                        mantle::lsp::JsonVal::Str(uri.into()),
                    )]),
                ),
                (
                    "position".into(),
                    mantle::lsp::JsonVal::Obj(vec![
                        ("line".into(), mantle::lsp::JsonVal::Num(6)),
                        ("character".into(), mantle::lsp::JsonVal::Num(23)),
                    ]),
                ),
            ]),
        ),
    ]);
    let (resps, _) = server.handle_message(&comp_req);
    let comp_str = resps[0].serialize();
    assert!(
        comp_str.contains("InvalidOp")
            && comp_str.contains("= -1")
            && comp_str.contains("InvalidArg")
            && comp_str.contains("= -2"),
        "expected negative discriminant details in LSP completion: {comp_str}"
    );
}

#[test]
fn const_ident_match_patterns_cross_module_ranges_and_errors() {
    let dir = std::env::temp_dir().join(format!("mantle_const_match_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let abi_src = r#"pub const OP_MEM_ALLOC: u16 = 0x0100;
pub const OP_RANGE_LO: u16 = 0x0200;
pub const OP_RANGE_HI: u16 = 0x020F;
const PRIVATE_OP: u16 = 0x0300;

pub enum AbiMode: u8 {
    Slow = 0,
    Fast = 1,
}
"#;
    std::fs::write(dir.join("abi.mantle"), abi_src).unwrap();

    // 1. Positive: bare consts, cross-module ns.CONST, mixed ranges, signed negative const ranges,
    //    exhaustive const ranges on u8, partial overlap, generic const param, and enum patterns.
    let ok_src = r#"import abi from "abi.mantle";

pub const OP_NOP: u16 = 0x0000;
const OP_MIN: u16 = 0x0010;
const OP_MAX: u16 = OP_MIN + 7;
const ERR_LO: i32 = -10;
const ERR_HI: i32 = -1;
const BYTE_LO: u8 = 0;
const BYTE_MID: u8 = 127;
const BYTE_HI: u8 = 255;

fn match_generic<const K: usize>(x: usize) -> u8 {
    return match x {
        K => 1,
        _ => 0,
    };
}

fn dispatch(op: u16, err: i32, b: u8, mode: abi.AbiMode) -> i32 {
    let a: i32 = match op {
        OP_NOP => 0,
        abi.OP_MEM_ALLOC => 1,
        OP_MIN..=OP_MAX => 2,
        0x0020..=0x0025 | abi.OP_RANGE_LO..=abi.OP_RANGE_HI => 3,
        0x0001..=OP_MIN => 4,
        _ => -1,
    };
    let e: i32 = match err {
        ERR_LO..=ERR_HI => -1,
        0 => 0,
        1..=10 => 1,
        _ => 2,
    };
    let c: i32 = match b {
        BYTE_LO..=BYTE_MID => 10,
        128..=BYTE_HI => 20,
    };
    let m: i32 = match mode {
        abi.AbiMode::Slow => 1,
        abi.AbiMode::Fast => 2,
    };
    return a + e + c + m + (match_generic::<7>(7) as i32);
}
"#;
    let ok_path = dir.join("ok.mantle");
    std::fs::write(&ok_path, ok_src).unwrap();
    let board = mantle::layout::BoardProfile::riscv64_qemu_virt();
    mantle::driver::check_file(&ok_path, &board).expect("valid const match patterns should pass");

    // 2. Formatter round-trip on const match patterns & ranges
    let formatted = mantle::fmt::format_source(ok_src).expect("format const match source");
    assert_eq!(
        formatted, ok_src,
        "const match source should format cleanly"
    );
    assert_eq!(
        mantle::fmt::format_source(&formatted).unwrap(),
        formatted,
        "formatter idempotency failed"
    );

    // 3. Cross-module visibility error (E0085) & unknown cross-module const (E0060) & unknown ns (E0081)
    let cross_bad_cases = [
        (
            "import abi from \"abi.mantle\";\nfn f(op: u16) -> u8 { return match op { abi.PRIVATE_OP => 1, _ => 0 }; }\n",
            "E0085",
        ),
        (
            "import abi from \"abi.mantle\";\nfn f(op: u16) -> u8 { return match op { abi.MISSING => 1, _ => 0 }; }\n",
            "E0060",
        ),
        (
            "fn f(op: u16) -> u8 { return match op { ghost.OP_NOP => 1, _ => 0 }; }\n",
            "E0081",
        ),
        (
            "import abi from \"abi.mantle\";\nfn f(op: u16) -> u8 { return match op { 0..=abi.PRIVATE_OP => 1, _ => 0 }; }\n",
            "E0085",
        ),
    ];
    for (i, (src, code)) in cross_bad_cases.iter().enumerate() {
        let p = dir.join(format!("cross_bad_{i}.mantle"));
        std::fs::write(&p, src).unwrap();
        let err = mantle::driver::check_file(&p, &board)
            .expect_err(&format!("case {i} should fail with {code}"));
        assert!(err.contains(code), "case {i} expected {code}, got:\n{err}");
    }

    // 4. Local negative diagnostics: non-const identifiers, non-integer consts, out-of-range,
    //    duplicates/overlaps, inverted ranges, and mismatched scrutinee types
    check_err_code(
        "fn f(x: u32) -> u8 { let y: u32 = 1; return match x { y => 1, _ => 0 }; }",
        "E0093",
    );
    check_err_code(
        "static S: u32 = 1;\nfn f(x: u32) -> u8 { return match x { S => 1, _ => 0 }; }",
        "E0093",
    );
    check_err_code(
        "mmio Uart @ 0x1000_0000 { r: ro u32 @ 0x0 }\nfn f(x: u32) -> u8 { return match x { Uart => 1, _ => 0 }; }",
        "E0093",
    );
    check_err_code(
        "mmio Uart { r: ro u32 @ 0x0 }\nconst U0: Uart = Uart @ 0x1000_0000;\nfn f(x: u64) -> u8 { return match x { U0 => 1, _ => 0 }; }",
        "E0093",
    );
    check_err_code(
        "struct Foo { a: u8 }\nfn f(x: u32) -> u8 { return match x { Foo => 1, _ => 0 }; }",
        "E0093",
    );
    check_err_code(
        "enum Mode: u8 { A }\nfn f(x: u8) -> u8 { return match x { Mode => 1, _ => 0 }; }",
        "E0093",
    );
    check_err_code(
        "fn helper() -> u8 { return 1; }\nfn f(x: u8) -> u8 { return match x { helper => 1, _ => 0 }; }",
        "E0093",
    );
    check_err_code(
        "fn f(x: u8) -> u8 { return match x { NO_SUCH_CONST => 1, _ => 0 }; }",
        "E0060",
    );
    // Out-of-range const against scrutinee type
    check_err_code(
        "const BIG: u16 = 300;\nfn f(x: u8) -> u8 { return match x { BIG => 1, _ => 0 }; }",
        "E0041",
    );
    check_err_code(
        "const NEG: i8 = -1;\nfn f(x: u16) -> u8 { return match x { NEG => 1, _ => 0 }; }",
        "E0041",
    );
    check_err_code(
        "const BIG: u16 = 300;\nfn f(x: u8) -> u8 { return match x { 0..=BIG => 1, _ => 0 }; }",
        "E0041",
    );
    // Duplicate / unreachable / overlap const arms
    check_err_code(
        "const A: u16 = 5;\nconst B: u16 = 5;\nfn f(x: u16) -> u8 { return match x { A => 1, B => 2, _ => 0 }; }",
        "E0092",
    );
    check_err_code(
        "const LO: u16 = 10;\nconst HI: u16 = 20;\nconst MID: u16 = 15;\nfn f(x: u16) -> u8 { return match x { LO..=HI => 1, MID => 2, _ => 0 }; }",
        "E0092",
    );
    check_err_code(
        "const LO: u8 = 0;\nconst HI: u8 = 255;\nfn f(x: u8) -> u8 { return match x { LO..=HI => 1, _ => 2 }; }",
        "E0092",
    );
    // Inverted range with consts
    check_err_code(
        "const LO: u16 = 20;\nconst HI: u16 = 10;\nfn f(x: u16) -> u8 { return match x { LO..=HI => 1, _ => 0 }; }",
        "E0093",
    );
    // Const pattern against non-integer scrutinee
    check_err_code(
        "const ONE: u8 = 1;\nfn f(b: bool) -> u8 { return match b { ONE => 1, _ => 0 }; }",
        "E0093",
    );

    // 5. LSP hover, goto-definition, and semantic tokens on const inside match arm
    let mut server = mantle::lsp::LspServer::new(mantle::layout::BoardProfile::riscv64_qemu_virt());
    let uri = "file:///const_match.mantle";
    let lsp_src = "const OP_NOP: u16 = 0;\nfn f(op: u16) -> u8 {\n    return match op {\n        OP_NOP => 1,\n        _ => 0,\n    };\n}\n";
    let open = mantle::lsp::JsonVal::Obj(vec![
        ("jsonrpc".into(), mantle::lsp::JsonVal::Str("2.0".into())),
        (
            "method".into(),
            mantle::lsp::JsonVal::Str("textDocument/didOpen".into()),
        ),
        (
            "params".into(),
            mantle::lsp::JsonVal::Obj(vec![(
                "textDocument".into(),
                mantle::lsp::JsonVal::Obj(vec![
                    ("uri".into(), mantle::lsp::JsonVal::Str(uri.into())),
                    ("text".into(), mantle::lsp::JsonVal::Str(lsp_src.into())),
                ]),
            )]),
        ),
    ]);
    let _ = server.handle_message(&open);

    // Hover on `OP_NOP` at line 3, char 10
    let hover_req = mantle::lsp::JsonVal::Obj(vec![
        ("jsonrpc".into(), mantle::lsp::JsonVal::Str("2.0".into())),
        ("id".into(), mantle::lsp::JsonVal::Num(1)),
        (
            "method".into(),
            mantle::lsp::JsonVal::Str("textDocument/hover".into()),
        ),
        (
            "params".into(),
            mantle::lsp::JsonVal::Obj(vec![
                (
                    "textDocument".into(),
                    mantle::lsp::JsonVal::Obj(vec![(
                        "uri".into(),
                        mantle::lsp::JsonVal::Str(uri.into()),
                    )]),
                ),
                (
                    "position".into(),
                    mantle::lsp::JsonVal::Obj(vec![
                        ("line".into(), mantle::lsp::JsonVal::Num(3)),
                        ("character".into(), mantle::lsp::JsonVal::Num(10)),
                    ]),
                ),
            ]),
        ),
    ]);
    let (hres, _) = server.handle_message(&hover_req);
    assert!(
        hres[0].serialize().contains("const OP_NOP"),
        "expected const hover in match arm: {}",
        hres[0].serialize()
    );

    // Goto-definition on `OP_NOP` at line 3, char 10 -> line 0
    let def_req = mantle::lsp::JsonVal::Obj(vec![
        ("jsonrpc".into(), mantle::lsp::JsonVal::Str("2.0".into())),
        ("id".into(), mantle::lsp::JsonVal::Num(2)),
        (
            "method".into(),
            mantle::lsp::JsonVal::Str("textDocument/definition".into()),
        ),
        (
            "params".into(),
            mantle::lsp::JsonVal::Obj(vec![
                (
                    "textDocument".into(),
                    mantle::lsp::JsonVal::Obj(vec![(
                        "uri".into(),
                        mantle::lsp::JsonVal::Str(uri.into()),
                    )]),
                ),
                (
                    "position".into(),
                    mantle::lsp::JsonVal::Obj(vec![
                        ("line".into(), mantle::lsp::JsonVal::Num(3)),
                        ("character".into(), mantle::lsp::JsonVal::Num(10)),
                    ]),
                ),
            ]),
        ),
    ]);
    let (dres, _) = server.handle_message(&def_req);
    assert!(
        dres[0].serialize().contains("\"line\":0"),
        "expected goto-def on match pattern const to jump to line 0: {}",
        dres[0].serialize()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn match_first_arm_wins_large_range_before_overlapping_small_range() {
    let src = r#"
fn match_u32(x: u32) -> u8 {
    return match x {
        0..=100 => 1,
        95..=105 => 2,
        _ => 3,
    };
}

fn match_i32(x: i32) -> u8 {
    return match x {
        -100..=0 => 1,
        -5..=5 => 2,
        _ => 3,
    };
}

fn match_i8_neg(x: i8) -> u8 {
    return match x {
        -100..=-10 => 1,
        -15..=-5 => 2,
        _ => 3,
    };
}

fn match_isize(x: isize) -> u8 {
    return match x {
        -100..=0 => 1,
        -5..=5 => 2,
        _ => 3,
    };
}

fn match_interleaved(x: u32) -> u8 {
    return match x {
        0..=5 => 1,
        0..=100 => 2,
        95..=105 => 3,
        _ => 4,
    };
}
"#;

    let board = BoardProfile::riscv64_qemu_virt();
    let out = check_source("match_order.mantle", src, &board)
        .expect("partially overlapping match ranges should compile cleanly");

    let switch_vals = |fn_name: &str| -> Vec<u128> {
        let f = out
            .mir
            .functions
            .iter()
            .find(|f| f.name == fn_name)
            .unwrap_or_else(|| panic!("missing MIR function '{fn_name}'"));
        for bb in &f.blocks {
            if let mantle::mir::Terminator::Switch { targets, .. } = &bb.term {
                return targets.iter().map(|(v, _)| *v).collect();
            }
        }
        panic!("missing Switch terminator in '{fn_name}'");
    };

    // Only uncovered tail values 101..=105 should be in the switch; 95..=100 must fall through
    // to otherwise_bb so arm 0 (0..=100) wins first.
    assert_eq!(switch_vals("match_u32"), vec![101, 102, 103, 104, 105]);

    // Signed i32: -5..=0 are covered by earlier large range -100..=0; only 1..=5 remain.
    assert_eq!(switch_vals("match_i32"), vec![1, 2, 3, 4, 5]);

    // Signed i8: -15..=-10 are covered by -100..=-10; only -9..=-5 (u8 two's complement 247..=251) remain.
    assert_eq!(switch_vals("match_i8_neg"), vec![247, 248, 249, 250, 251]);

    // Signed isize: -5..=0 are covered by -100..=0; only 1..=5 remain.
    assert_eq!(switch_vals("match_isize"), vec![1, 2, 3, 4, 5]);

    // Interleaved small (0..=5), large (0..=100), overlapping small (95..=105):
    // 0..=5 must stay in switch (arm 0 wins over arm 1), 95..=100 must be omitted (arm 1 wins over arm 2),
    // and 101..=105 must be in switch (arm 2).
    assert_eq!(
        switch_vals("match_interleaved"),
        vec![0, 1, 2, 3, 4, 5, 101, 102, 103, 104, 105]
    );
}

#[test]
fn enum_discriminant_overflow_suppresses_cascading_e0041() {
    let board = BoardProfile::riscv64_qemu_virt();

    let count_codes = |src: &str| -> (usize, usize) {
        let diags = check_source("enum_overflow.mantle", src, &board)
            .expect_err("expected enum discriminant diagnostics");
        let e0041 = diags.items().iter().filter(|d| d.code == "E0041").count();
        let e0036 = diags.items().iter().filter(|d| d.code == "E0036").count();
        (e0041, e0036)
    };

    // Cascading unvalued variants after max_v overflow emit only a single E0041.
    assert_eq!(
        count_codes("enum BadI8: i8 { Max = 127, Over1, Over2, Over3 }"),
        (1, 0)
    );
    assert_eq!(
        count_codes("enum BadU8: u8 { Max = 255, Over1, Over2, Over3 }"),
        (1, 0)
    );
    assert_eq!(
        count_codes("enum BadI64: i64 { Max = 9223372036854775807, Over1, Over2, Over3 }"),
        (1, 0)
    );

    // Explicit discriminant resets overflow suppression and still checks duplicates and explicit out-of-range values.
    assert_eq!(
        count_codes(
            "enum ResetI8: i8 { Max = 127, Over1, Over2, Reset = 10, Ok11, Dup = 10, ExplicitHigh = 200, AfterHigh1, AfterHigh2 }"
        ),
        (2, 1)
    );

    // A second auto-increment overflow after an explicit reset reports one E0041 for the new overflow run
    // while still flagging duplicate discriminants cleanly.
    assert_eq!(
        count_codes(
            "enum TwoRuns: i8 { Max = 127, Over1, Over2, Reset = 126, HitMax, Over3, Over4 }"
        ),
        (2, 1)
    );
}

#[test]
fn mir_field_method_calls_and_rvalue_field_chains() {
    let ir = check_ok(
        r#"
enum ErrorCode: u8 {
    Ok = 0,
    Invalid = 1,
}

impl ErrorCode {
    fn is_ok(self) -> bool {
        return self == ErrorCode::Ok;
    }

    fn is_ok_ref(&self) -> bool {
        return *self == ErrorCode::Ok;
    }
}

@bitfield(u32)
struct Flags {
    enable: bit 0,
    mode: bits 4..=7,
}

struct Inner {
    status: ErrorCode,
    val: u32,
    buf: [u8; 32],
}

impl Inner {
    fn sum(self) -> u32 {
        return self.val + (self.buf[0] as u32);
    }

    fn bump(&mut self) {
        self.val +%= 1;
    }

    fn read_val(&self) -> u32 {
        return self.val;
    }
}

struct DeriveResult {
    status: ErrorCode,
    inner: Inner,
    data: []const u8,
}

struct Outer {
    inner: Inner,
    inner_ptr: *const Inner,
    arr: [Inner; 2],
    flags: Flags,
}

static GLOBAL_INNER: Inner = Inner {
    status: ErrorCode::Ok,
    val: 77,
    buf: [3; 32],
};

fn make_res() -> DeriveResult {
    return DeriveResult {
        status: ErrorCode::Ok,
        inner: GLOBAL_INNER,
        data: "hello",
    };
}

fn make_outer() -> Outer {
    return Outer {
        inner: GLOBAL_INNER,
        inner_ptr: &GLOBAL_INNER,
        arr: [GLOBAL_INNER, GLOBAL_INNER],
        flags: Flags { enable: true, mode: 5 },
    };
}

fn make_ptr(p: *const DeriveResult) -> *const DeriveResult {
    return p;
}

fn test_all(
    res_in: DeriveResult,
    ptr: *const DeriveResult,
    mptr: *DeriveResult,
    vptr: *volatile DeriveResult,
) -> u32 {
    let mut res = res_in;
    let a = res.status.is_ok();
    let b = res.status.is_ok_ref();
    let c = ptr.status.is_ok();
    let d = ptr.status.is_ok_ref();
    let e = (*ptr).status.is_ok();
    res.inner.bump();
    mptr.inner.bump();

    let f = make_res().status;
    let g = make_res().status.is_ok();
    let h = make_outer().inner.val;
    let i = make_outer().inner.status.is_ok();
    let j = make_outer().inner.sum();
    let k = make_outer().arr[1].status.is_ok();
    let extracted: Inner = make_outer().inner;
    let l = make_ptr(ptr).status.is_ok();
    let m = make_ptr(ptr).status.is_ok_ref();
    let n = make_outer().inner_ptr.status.is_ok_ref();
    let slen = res.data.len + make_res().data.len;
    let fl_en = make_outer().flags.enable;
    let fl_raw = make_outer().flags.raw;

    wait vptr.status.is_ok();

    let mut total: u32 = h + j + extracted.read_val() + (slen as u32) + fl_raw;
    if a && b && c && d && e && (f == ErrorCode::Ok) && g && i && k && l && m && n && fl_en {
        total +%= 1;
    }
    return total;
}
"#,
    );
    assert!(
        ir.contains("@ErrorCode__is_ok"),
        "missing value method:\n{ir}"
    );
    assert!(
        ir.contains("@ErrorCode__is_ok_ref"),
        "missing ref method:\n{ir}"
    );
    assert!(
        ir.contains("load volatile i8"),
        "expected volatile load for wait vptr.status.is_ok():\n{ir}"
    );
    assert!(
        !ir.contains("@llvm.memcpy") && !ir.contains("call void @memcpy"),
        "rvalue struct field copy must not emit stealth memcpy:\n{ir}"
    );

    // Calling `&self` on a temporary rvalue field auto-materializes an immutable temporary slot,
    // while `&mut self` on a temporary rvalue field is still cleanly rejected with a single E0061.
    let board = BoardProfile::riscv64_qemu_virt();
    let ok_rvalue_ref = check_source(
        "rvalue_ref_field.mantle",
        r#"
enum ErrorCode: u8 { Ok = 0 }
impl ErrorCode { fn is_ok_ref(&self) -> bool { return *self == ErrorCode::Ok; } }
struct Res { status: ErrorCode }
fn make_res() -> Res { return Res { status: ErrorCode::Ok }; }
fn ok() -> bool { return make_res().status.is_ok_ref(); }
"#,
        &board,
    )
    .expect("expected &self on temporary rvalue field to auto-materialize");
    assert!(
        ok_rvalue_ref.llvm_ir.contains("@ErrorCode__is_ok_ref"),
        "expected &self call on materialized rvalue field:\n{}",
        ok_rvalue_ref.llvm_ir
    );

    let diags_rvalue_mut = check_source(
        "rvalue_mut_field.mantle",
        r#"
enum ErrorCode: u8 { Ok = 0 }
impl ErrorCode { fn set_ok(&mut self) { *self = ErrorCode::Ok; } }
struct Res { status: ErrorCode }
fn make_res() -> Res { return Res { status: ErrorCode::Ok }; }
fn bad() { make_res().status.set_ok(); }
"#,
        &board,
    )
    .expect_err("expected E0061 for &mut self on temporary rvalue field");
    let e0061_count = diags_rvalue_mut
        .items()
        .iter()
        .filter(|d| d.code == "E0061")
        .count();
    assert_eq!(e0061_count, 1, "diags: {:?}", diags_rvalue_mut.items());

    // Calling `&self` on a `*volatile` pointer field is rejected with E0073.
    check_err_code(
        r#"
enum ErrorCode: u8 { Ok = 0 }
impl ErrorCode { fn is_ok_ref(&self) -> bool { return *self == ErrorCode::Ok; } }
struct Res { status: ErrorCode }
fn bad(p: *volatile Res) -> bool { return p.status.is_ok_ref(); }
"#,
        "E0073",
    );

    // Missing field as method receiver emits only a single E0063 (no duplicate diagnostics).
    let diags_missing = check_source(
        "missing_field_recv.mantle",
        r#"
struct Res { x: u32 }
fn bad(r: Res) -> bool { return r.missing.is_ok(); }
"#,
        &board,
    )
    .expect_err("expected E0063 for missing field receiver");
    let e0063_count = diags_missing
        .items()
        .iter()
        .filter(|d| d.code == "E0063")
        .count();
    assert_eq!(e0063_count, 1, "diags: {:?}", diags_missing.items());

    // Volatile pointer-field and index derefs feeding `&self` methods propagate volatility
    // into `expr_volatile` and `fn_reads_volatile` (for both direct `wait` and polling helpers).
    let vol_ir = check_ok(
        r#"
struct Inner {
    val: u32,
}

impl Inner {
    fn read_val(&self) -> u32 {
        return self.val;
    }
}

struct Outer {
    inner_ptr: *const Inner,
}

fn get_vptr(vp: *volatile Outer) -> *volatile Outer {
    return vp;
}

fn poll_field(vp: *volatile Outer) -> u32 {
    return vp.inner_ptr.read_val();
}

fn poll_rvalue_field(vp: *volatile Outer) -> u32 {
    return get_vptr(vp).inner_ptr.read_val();
}

fn poll_ptr_index(p: *volatile *const Inner) -> u32 {
    return p[0].read_val();
}

fn poll_slice_index(s: []volatile *const Inner) -> u32 {
    return s[0].read_val();
}

fn wait_all(
    vp: *volatile Outer,
    p: *volatile *const Inner,
    s: []volatile *const Inner,
) {
    wait vp.inner_ptr.read_val() == 1;
    wait get_vptr(vp).inner_ptr.read_val() == 1;
    wait p[0].read_val() == 1;
    wait s[0].read_val() == 1;
    wait poll_field(vp) == 1;
    wait poll_rvalue_field(vp) == 1;
    wait poll_ptr_index(p) == 1;
    wait poll_slice_index(s) == 1;
}
"#,
    );
    assert!(
        vol_ir.contains("load volatile ptr"),
        "expected volatile pointer loads:\n{vol_ir}"
    );

    // Non-volatile pointer-field `&self` method call must still fail `check_wait_volatility` (E0201).
    check_err_code(
        r#"
struct Inner { val: u32 }
impl Inner { fn read_val(&self) -> u32 { return self.val; } }
struct Outer { inner_ptr: *const Inner }
fn bad_wait(p: *const Outer) {
    wait p.inner_ptr.read_val() == 1;
}
"#,
        "E0201",
    );
    check_err_code(
        r#"
struct Inner { val: u32 }
impl Inner { fn read_val(&self) -> u32 { return self.val; } }
fn bad_wait_idx(p: *const *const Inner) {
    wait p[0].read_val() == 1;
}
"#,
        "E0201",
    );
}

#[test]
fn large_aggregate_sret_nrvo_and_abi_boundaries() {
    let ir = check_ok(
        r#"
struct SmallPair {
    a: u64,
    b: u64,
}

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
            kind: 0,
            split_dir: 0,
            flags: 0,
            parent: -1,
            left: -1,
            right: -1,
            window_id: 0,
            x: 0,
            y: 0,
            w: 0,
            h: 0,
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

    fn new_nrvo(cur: u32) -> LayoutManager {
        let mut lm = LayoutManager::new();
        lm.current = cur;
        return lm;
    }

    fn choose(flag: bool) -> LayoutManager {
        return if flag {
            LayoutManager::new()
        } else {
            LayoutManager::new_nrvo(2)
        };
    }
}

enum BigResult {
    Ok(Node),
    Err(u32),
}

fn try_node(ok: bool) -> BigResult {
    if ok {
        return BigResult::Ok(Node::empty());
    }
    return BigResult::Err(7);
}

fn propagate_node(ok: bool) -> BigResult {
    let n = try_node(ok)?;
    return BigResult::Ok(n);
}

fn make_small() -> SmallPair {
    return SmallPair { a: 1, b: 2 };
}

extern "C" fn extern_make_node() -> Node;

@no_mangle
fn exported_make_node() -> Node {
    return Node::empty();
}

@section(".custom.init")
fn sectioned_make_node() -> Node {
    return Node::empty();
}

fn addr_taken_make_node() -> Node {
    return Node::empty();
}

fn caller(flag: bool) -> u32 {
    let lm = LayoutManager::choose(flag);
    let sp = make_small();
    let en = extern_make_node();
    let fp: fn() -> Node = addr_taken_make_node;
    let fn_n = fp();
    let res = propagate_node(flag);
    let tag: u32 = match res {
        BigResult::Ok(n) => n.ratio_den as u32,
        BigResult::Err(e) => e,
    };
    return lm.next_win + sp.a as u32 + en.ratio_num as u32 + fn_n.ratio_den as u32 + tag;
}
"#,
    );

    // Large internal aggregates use `sret` and emit zero giant SSA loads/stores/returns.
    assert!(
        ir.contains("define dso_local void @Node__empty(ptr noalias sret(%struct.Node)"),
        "expected sret on Node__empty:\n{ir}"
    );
    assert!(
        ir.contains("define dso_local void @Workspace__empty(ptr noalias sret(%struct.Workspace)"),
        "expected sret on Workspace__empty:\n{ir}"
    );
    assert!(
        ir.contains(
            "define dso_local void @LayoutManager__new(ptr noalias sret(%struct.LayoutManager)"
        ),
        "expected sret on LayoutManager__new:\n{ir}"
    );
    assert!(
        ir.contains("define dso_local void @try_node(ptr noalias sret(%enum.BigResult)"),
        "expected sret on tagged enum BigResult:\n{ir}"
    );
    assert!(
        !ir.contains("load %struct.LayoutManager")
            && !ir.contains("store %struct.LayoutManager")
            && !ir.contains("ret %struct.LayoutManager"),
        "must not emit giant LayoutManager SSA load/store/ret:\n{ir}"
    );
    assert!(
        !ir.contains("load %struct.Workspace")
            && !ir.contains("store %struct.Workspace")
            && !ir.contains("ret %struct.Workspace"),
        "must not emit giant Workspace SSA load/store/ret:\n{ir}"
    );
    assert!(
        !ir.contains("@llvm.memcpy")
            && !ir.contains("@llvm.memset")
            && !ir.contains("call void @memcpy")
            && !ir.contains("call void @memset"),
        "must never emit stealth memcpy/memset:\n{ir}"
    );

    // NRVO: `LayoutManager__new_nrvo` must NOT allocate a local `%struct.LayoutManager`.
    let nrvo_start = ir
        .find("define dso_local void @LayoutManager__new_nrvo(")
        .expect("missing LayoutManager__new_nrvo");
    let nrvo_body = &ir[nrvo_start..];
    let nrvo_end = nrvo_body.find("\n}\n").expect("missing function end");
    let nrvo_fn = &nrvo_body[..nrvo_end];
    assert!(
        !nrvo_fn.contains("alloca %struct.LayoutManager"),
        "NRVO function should construct directly in sret without local alloca:\n{nrvo_fn}"
    );

    // ABI boundaries: small <=16B structs, `extern "C"`, `@no_mangle`, and address-taken fns
    // must keep standard non-sret signatures.
    assert!(
        ir.contains("define dso_local %struct.SmallPair @make_small()"),
        "small <=16B struct should stay direct register return:\n{ir}"
    );
    assert!(
        ir.contains("declare dso_local %struct.Node @extern_make_node()"),
        "extern C fn must not be rewritten to sret:\n{ir}"
    );
    assert!(
        ir.contains("define dso_local %struct.Node @exported_make_node()"),
        "@no_mangle fn must not be rewritten to sret:\n{ir}"
    );
    assert!(
        ir.contains("define dso_local %struct.Node @sectioned_make_node()"),
        "@section fn must not be rewritten to sret:\n{ir}"
    );
    assert!(
        ir.contains("define dso_local %struct.Node @addr_taken_make_node()"),
        "address-taken fn must not be rewritten to sret:\n{ir}"
    );
}

#[test]
fn rvalue_self_ref_materialization_and_safety() {
    let ir = check_ok(
        r#"
mmio Reg @ 0x1000_0000 {
    status: ro u32 @ 0x00,
}

struct Field {
    val: u64,
}

impl Field {
    fn as_u64(&self) -> u64 {
        return self.val;
    }
}

struct Record {
    x: u64,
}

impl Record {
    fn find(&self, key: []const u8) -> Field {
        return Field { val: self.x + key.len as u64 };
    }
}

struct Outer {
    base: u64,
}

impl Outer {
    fn inner(&self) -> Field {
        return Field { val: self.base + 5 };
    }
}

struct Dev {
    tag: u32,
}

impl Dev {
    fn is_ready(&self) -> bool {
        return (Reg.status & self.tag) != 0;
    }
}

enum Code: u8 {
    Ok = 0,
    Err = 1,
}

impl Code {
    fn is_ok_ref(&self) -> bool {
        return *self == Code::Ok;
    }
}

fn make_outer(v: u64) -> Outer {
    return Outer { base: v };
}

fn make_dev() -> Dev {
    return Dev { tag: 1 };
}

fn read_status_field() -> Field {
    return Field { val: Reg.status as u64 };
}

fn poll_all(rr: *const Record) -> u64 {
    wait (Field { val: Reg.status as u64 }).as_u64() == 1;
    wait read_status_field().as_u64() == 1;
    wait make_dev().is_ready();
    let ok = Code::Ok.is_ok_ref();
    let a = rr.find("hello").as_u64();
    let b = make_outer(10).inner().as_u64();
    let c = (Field { val: 7 }).as_u64();
    return a + b + c + (if ok { 1 } else { 0 });
}
"#,
    );
    assert!(
        ir.contains("@Field__as_u64"),
        "expected &self method call on materialized rvalue:\n{ir}"
    );
    assert!(
        ir.contains("@Code__is_ok_ref"),
        "expected &self method call on enum constant rvalue:\n{ir}"
    );

    // `&mut self` on temporary rvalues must STILL be rejected with E0061.
    check_err_code(
        r#"
struct Field { val: u64 }
impl Field { fn inc(&mut self) { self.val += 1; } }
fn make() -> Field { return Field { val: 1 }; }
fn bad() { make().inc(); }
"#,
        "E0061",
    );
    check_err_code(
        r#"
struct Field { val: u64 }
impl Field { fn inc(&mut self) { self.val += 1; } }
fn bad() { (Field { val: 1 }).inc(); }
"#,
        "E0061",
    );
    check_err_code(
        r#"
struct Field { val: u64 }
impl Field { fn inc(&mut self) { self.val += 1; } }
fn make_arr() -> [Field; 2] { return [Field { val: 1 }, Field { val: 2 }]; }
fn bad() { make_arr()[0].inc(); }
"#,
        "E0061",
    );

    // Non-volatile rvalue `&self` call must STILL fail `check_wait_volatility` (E0201).
    check_err_code(
        r#"
struct Field { val: u64 }
impl Field { fn as_u64(&self) -> u64 { return self.val; } }
fn make() -> Field { return Field { val: 1 }; }
fn bad_wait() { wait make().as_u64() == 1; }
"#,
        "E0201",
    );

    // Volatile places / pointers must STILL reject non-volatile `&self` with E0073.
    check_err_code(
        r#"
struct Field { val: u64 }
impl Field { fn as_u64(&self) -> u64 { return self.val; } }
fn bad(vp: *volatile Field) -> u64 { return vp.as_u64(); }
"#,
        "E0073",
    );
    check_err_code(
        r#"
struct Field { val: u64 }
impl Field { fn as_u64(&self) -> u64 { return self.val; } }
fn bad(vp: *volatile Field) -> u64 { return (*vp).as_u64(); }
"#,
        "E0073",
    );
    check_err_code(
        r#"
struct Field { val: u64 }
impl Field { fn as_u64(&self) -> u64 { return self.val; } }
struct Outer { f: Field }
fn get_vptr(vp: *volatile Outer) -> *volatile Outer { return vp; }
fn bad(vp: *volatile Outer) -> u64 { return get_vptr(vp).f.as_u64(); }
"#,
        "E0073",
    );
}

#[test]
fn linear_types_positive_semantics_ir_fmt_and_lsp() {
    use mantle::fmt::format_source;
    use mantle::lsp::{JsonVal, LspServer, parse_json};

    // 1. Zero-overhead LLVM IR equivalence: `@linear @transparent` emits identical IR to `@transparent`.
    let plain_src = r#"
@transparent
struct Frame { paddr: usize }
impl Frame {
    fn new(p: usize) -> Self { return Frame { paddr: p }; }
    fn addr(&self) -> usize { return self.paddr; }
    fn free(self) -> usize {
        let Frame { paddr } = self;
        return paddr;
    }
}
fn roundtrip(p: usize) -> usize {
    let f = Frame::new(p);
    let a = f.addr();
    return a + f.free();
}
"#;
    let linear_src = format!("@linear\n{}", plain_src.trim_start());
    let plain_ir = check_ok(plain_src);
    let linear_ir = check_ok(&linear_src);
    assert_eq!(
        plain_ir, linear_ir,
        "@linear must emit identical zero-overhead LLVM IR to a normal struct"
    );

    // 2. Comprehensive positive patterns:
    //    - `@linear @transparent` handle, generic `@linear struct Guard<T>`, nested `@linear struct`
    //    - `@linear` tagged & unit enums, `Option<PhysFrame>` / `Result<PhysFrame, u32>` + `?`
    //    - `&self` / `&mut self` / `&x` / `&mut x` borrows without consuming
    //    - `defer` consumption (normal exit, early return, `?`, loop-local `continue`/`break`,
    //      borrowing after `defer`, and LIFO borrow-before-consume)
    //    - `let mut` re-init, `f = step(f)`, `while` invariance, `loop` break consumption, shadowing
    //    - `@linear @bitfield(u32)` and zero-field `@linear struct`
    let full_src = r#"
@linear
@transparent
pub struct PhysFrame {
    paddr: usize,
}

impl PhysFrame {
    pub fn alloc(paddr: usize) -> Self {
        return PhysFrame { paddr: paddr };
    }

    pub fn paddr(&self) -> usize {
        return self.paddr;
    }

    pub fn step(self) -> Self {
        let PhysFrame { paddr } = self;
        return PhysFrame { paddr: paddr + 4096 };
    }

    pub fn free(self) {
        let PhysFrame { paddr: _ } = self;
    }
}

@linear
pub struct Guard<T> {
    lock: *AtomicBool,
    data: *T,
}

impl<T> Guard<T> {
    pub fn read(&self) -> T {
        return *self.data;
    }

    pub fn write(&mut self, val: T) {
        *self.data = val;
    }

    pub fn unlock(self) {
        let Guard { lock, data: _ } = self;
        lock.store(false, Order::Release);
    }
}

@linear
struct DmaBuf {
    frame: PhysFrame,
    len: usize,
}

impl DmaBuf {
    fn into_frame(self) -> PhysFrame {
        let DmaBuf { frame, len: _ } = self;
        return frame;
    }
}

@linear
enum Resource {
    Empty,
    Frame(PhysFrame),
}

@linear
enum CapToken: u8 {
    Root = 1,
    User = 2,
}

@linear
@bitfield(u32)
struct IrqTicket {
    level: bits 0..=7,
}

@linear
struct UnitCap {}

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

fn inspect_ref(f: *const PhysFrame) -> usize {
    return f.paddr();
}

fn try_alloc(ok: bool) -> Result<PhysFrame, u32> {
    if ok {
        return Result::Ok(PhysFrame::alloc(0x1000));
    }
    return Result::Err(1);
}

fn fallible_step(ok: bool) -> Result<u32, u32> {
    if ok {
        return Result::Ok(7);
    }
    return Result::Err(9);
}

fn pass_linear<T>(x: T) -> T {
    return x;
}

fn free_fn(f: PhysFrame) {
    f.free();
}

fn use_guard_with_defer(lock: *AtomicBool, data: *u32, ok: bool) -> Result<u32, u32> {
    let mut g = Guard { lock: lock, data: data };
    defer g.unlock();
    defer {
        let _ = g.read();
    }
    let v = fallible_step(ok)?;
    g.write(v + 1);
    return Result::Ok(g.read());
}

fn test_all_linear_patterns(flag: bool, n: usize) -> Result<usize, u32> {
    // Borrow via `&x`, `&self`, field read, then consume by value
    let f = PhysFrame::alloc(0x2000);
    let a = inspect_ref(&f) + f.paddr() + f.paddr;
    f.free();

    // Nested linear struct + destructure
    let mut buf = DmaBuf {
        frame: PhysFrame::alloc(0x3000),
        len: 64,
    };
    buf.len = 128;
    let f2 = buf.into_frame();
    f2.free();

    // `?` unwrapping linear Result<PhysFrame, u32>
    let f3 = try_alloc(flag)?;
    defer f3.free();

    // `Option<PhysFrame>` tag-only `&self` borrow + by-value `match`
    let opt: Option<PhysFrame> = if flag {
        Option::Some(PhysFrame::alloc(0x4000))
    } else {
        Option::None
    };
    let had = opt.is_some();
    let extra: usize = match opt {
        Option::Some(fr) => {
            let p = fr.paddr();
            fr.free();
            p
        }
        Option::None => 0,
    };

    // Tagged & unit linear enums
    let res = Resource::Frame(PhysFrame::alloc(0x5000));
    match res {
        Resource::Empty => {}
        Resource::Frame(fr) => fr.free(),
    }
    let cap = CapToken::Root;
    let cap_val: usize = match cap {
        CapToken::Root => 1,
        CapToken::User => 2,
    };

    // `@linear @bitfield(u32)` and zero-field `@linear struct`
    let ticket = IrqTicket { level: 3 };
    let IrqTicket { raw } = ticket;
    let uc = UnitCap {};
    let UnitCap {} = uc;

    // `let mut` re-init + `while` invariance + `loop` break consumption
    let mut cur = PhysFrame::alloc(0x6000);
    let mut i: usize = 0;
    while i < n {
        cur = cur.step();
        let tmp = PhysFrame::alloc(0x7000);
        defer tmp.free();
        i += 1;
        if i == 1 {
            continue;
        }
        if i == 3 {
            break;
        }
    }
    loop {
        if cur.paddr() >= 0x6000 {
            cur.free();
            break;
        }
        cur = cur.step();
    }

    // Shadowing outer linear variable cleanly
    let sh = PhysFrame::alloc(0x8000);
    if flag {
        let sh = PhysFrame::alloc(0x9000);
        sh.free();
    }
    sh.free();

    // Generic pass-through function & indirect fn-ptr consumption + `defer` in `match` expr block
    let f_gen = pass_linear(PhysFrame::alloc(0xa000));
    let cb: fn(PhysFrame) = free_fn;
    cb(f_gen);
    let m_val: usize = match flag {
        true => {
            let fm = PhysFrame::alloc(0xb000);
            defer fm.free();
            fm.paddr()
        }
        false => 0,
    };

    let mut total = a + extra + cap_val + (raw as usize) + m_val;
    if had {
        total += 1;
    }
    return Result::Ok(total);
}
"#;
    let _ = check_ok(full_src);

    // 3. `mantle fmt` round-trip idempotency for `@linear` & struct destructuring
    let formatted = format_source(full_src).expect("format linear source");
    assert_eq!(
        format_source(&formatted).expect("re-format linear source"),
        formatted,
        "mantle fmt must be idempotent on @linear code"
    );

    // 4. `mantle lsp` hover & diagnostics for `@linear`
    let mut srv = LspServer::new(BoardProfile::riscv64_qemu_virt());
    let init = parse_json(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#).unwrap();
    let _ = srv.handle_message(&init);
    let lsp_src = "@linear\nstruct PhysFrame {\n    paddr: usize,\n}\n\n@linear\nenum Cap: u8 {\n    Root,\n}\n\nfn leak() {\n    let f = PhysFrame { paddr: 0 };\n}\n";
    let open = JsonVal::Obj(vec![
        ("jsonrpc".into(), JsonVal::Str("2.0".into())),
        ("method".into(), JsonVal::Str("textDocument/didOpen".into())),
        (
            "params".into(),
            JsonVal::Obj(vec![(
                "textDocument".into(),
                JsonVal::Obj(vec![
                    ("uri".into(), JsonVal::Str("file:///linear.mantle".into())),
                    ("languageId".into(), JsonVal::Str("mantle".into())),
                    ("version".into(), JsonVal::Num(1)),
                    ("text".into(), JsonVal::Str(lsp_src.into())),
                ]),
            )]),
        ),
    ]);
    let (notifs, _) = srv.handle_message(&open);
    let notif_str: String = notifs.iter().map(|n| n.serialize()).collect();
    assert!(
        notif_str.contains("E0704"),
        "expected LSP diagnostic E0704 for leaked linear var:\n{notif_str}"
    );

    // Hover on `@linear` struct `PhysFrame` (line 1, col 8)
    let hover_struct = parse_json(
        r#"{"jsonrpc":"2.0","id":2,"method":"textDocument/hover","params":{"textDocument":{"uri":"file:///linear.mantle"},"position":{"line":1,"character":8}}}"#,
    )
    .unwrap();
    let (resps, _) = srv.handle_message(&hover_struct);
    let hover_txt = resps[0].serialize();
    assert!(
        hover_txt.contains("@linear") && hover_txt.contains("PhysFrame"),
        "expected @linear in struct hover:\n{hover_txt}"
    );

    // Hover on `@linear` enum `Cap` (line 6, col 6)
    let hover_enum = parse_json(
        r#"{"jsonrpc":"2.0","id":3,"method":"textDocument/hover","params":{"textDocument":{"uri":"file:///linear.mantle"},"position":{"line":6,"character":6}}}"#,
    )
    .unwrap();
    let (resps2, _) = srv.handle_message(&hover_enum);
    let hover_enum_txt = resps2[0].serialize();
    assert!(
        hover_enum_txt.contains("@linear") && hover_enum_txt.contains("Cap"),
        "expected @linear in enum hover:\n{hover_enum_txt}"
    );
}

#[test]
fn linear_types_negative_diagnostics_and_module_encapsulation() {
    let hdr = r#"
@linear
@transparent
struct PhysFrame { paddr: usize }
impl PhysFrame {
    fn alloc() -> Self { return PhysFrame { paddr: 0x1000 }; }
    fn paddr(&self) -> usize { return self.paddr; }
    fn touch(&mut self) { self.paddr += 1; }
    fn free(self) { let PhysFrame { paddr: _ } = self; }
}
@linear
struct DmaBuf { frame: PhysFrame, len: usize }
enum Option<T> { None, Some(T) }
enum Result<T, E> { Ok(T), Err(E) }
fn fallible() -> Result<u32, u32> { return Result::Err(1); }
fn take_two(a: PhysFrame, b: PhysFrame) { a.free(); b.free(); }
"#;

    // E0014: invalid attribute targets
    check_err_code("@linear fn bad() {}\n", "E0014");
    check_err_code("@linear static X: u32 = 0;\n", "E0014");
    check_err_code("@packed enum Bad: u8 { A }\n", "E0014");

    // E0701: containing struct/enum missing `@linear`
    check_err_code(
        &format!("{hdr}\nstruct BadWrap {{ f: PhysFrame }}\n"),
        "E0701",
    );
    check_err_code(
        &format!("{hdr}\nenum BadEnum {{ None, Has(PhysFrame) }}\n"),
        "E0701",
    );
    check_err_code(
        &format!(
            "{hdr}\nstruct BadGen<T> {{ f: PhysFrame, x: T }}\nfn f(b: BadGen<u32>) {{ let BadGen {{ f, x: _ }} = b; f.free(); }}\n"
        ),
        "E0701",
    );

    // E0702: forbidden linear contexts (static, extern fn, extern "C" fn ptr, MaybeUninit, arrays, cast, eq, asm)
    check_err_code(
        &format!("{hdr}\nstatic BAD_S: PhysFrame = PhysFrame {{ paddr: 0 }};\n"),
        "E0702",
    );
    check_err_code(
        &format!("{hdr}\nstatic mut BAD_SM: PhysFrame = PhysFrame {{ paddr: 0 }};\n"),
        "E0702",
    );
    check_err_code(
        &format!("{hdr}\nextern \"C\" fn bad_ffi(f: PhysFrame);\n"),
        "E0702",
    );
    check_err_code(
        &format!("{hdr}\nextern \"C\" fn bad_ffi_ret() -> PhysFrame;\n"),
        "E0702",
    );
    check_err_code(
        &format!("{hdr}\ntype BadCb = extern \"C\" fn(PhysFrame);\n"),
        "E0702",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad() {{ let m: MaybeUninit<PhysFrame> = MaybeUninit::uninit(); let _ = m; }}\n"
        ),
        "E0702",
    );
    check_err_code(
        &format!("{hdr}\nfn bad(a: [PhysFrame; 2]) {{ let _ = a; }}\n"),
        "E0702",
    );
    check_err_code(
        &format!("{hdr}\nfn bad() {{ let f = PhysFrame::alloc(); let a = [f; 2]; let _ = a; }}\n"),
        "E0702",
    );
    check_err_code(
        "@linear enum Cap: u8 { A, B }\nfn bad(c: Cap) -> u8 { return c as u8; }\n",
        "E0702",
    );
    check_err_code(
        "@linear enum Cap: u8 { A, B }\nfn bad(a: Cap, b: Cap) -> bool { let r = a == b; match a { Cap::A => {}, Cap::B => {} } match b { Cap::A => {}, Cap::B => {} } return r; }\n",
        "E0702",
    );
    check_err_code(
        "@linear enum Cap: u8 { A, B }\nfn bad(c: Cap) { asm(\"nop\", in(reg) c); }\n",
        "E0702",
    );

    // E0703: use-after-move, double move, moving deferred variable, defer borrow after move
    check_err_code(
        &format!("{hdr}\nfn bad() {{ let f = PhysFrame::alloc(); f.free(); f.free(); }}\n"),
        "E0703",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad() {{ let f = PhysFrame::alloc(); f.free(); let _ = f.paddr(); }}\n"
        ),
        "E0703",
    );
    check_err_code(
        &format!("{hdr}\nfn bad() {{ let f = PhysFrame::alloc(); f.free(); let _ = &f; }}\n"),
        "E0703",
    );
    check_err_code(
        &format!("{hdr}\nfn bad() {{ let f = PhysFrame::alloc(); take_two(f, f); }}\n"),
        "E0703",
    );
    check_err_code(
        &format!("{hdr}\nfn bad() {{ let f = PhysFrame::alloc(); defer f.free(); f.free(); }}\n"),
        "E0703",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad() -> PhysFrame {{ let f = PhysFrame::alloc(); defer f.free(); return f; }}\n"
        ),
        "E0703",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad() {{ let f = PhysFrame::alloc(); defer f.free(); defer f.free(); }}\n"
        ),
        "E0703",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad() {{ let f = PhysFrame::alloc(); defer {{ let _ = f.paddr(); }} f.free(); }}\n"
        ),
        "E0703",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad() {{ let f = PhysFrame::alloc(); defer {{ let _ = f.paddr(); }} defer f.free(); }}\n"
        ),
        "E0703",
    );

    // E0704: leak on normal exit, parameter leak, early return, `?`, unused expr, `let _`,
    //        discarded destructure field, discarded match payload, temporary rvalue borrow
    check_err_code(
        &format!("{hdr}\nfn bad() {{ let f = PhysFrame::alloc(); let _ = f.paddr(); }}\n"),
        "E0704",
    );
    check_err_code(
        &format!("{hdr}\nfn bad(f: PhysFrame) {{ let _ = f.paddr(); }}\n"),
        "E0704",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad(c: bool) {{ let f = PhysFrame::alloc(); if c {{ return; }} f.free(); }}\n"
        ),
        "E0704",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad() -> Result<u32, u32> {{ let f = PhysFrame::alloc(); let v = fallible()?; f.free(); return Result::Ok(v); }}\n"
        ),
        "E0704",
    );
    check_err_code(
        &format!("{hdr}\nfn bad() {{ PhysFrame::alloc(); }}\n"),
        "E0704",
    );
    check_err_code(
        &format!("{hdr}\nfn bad() {{ let _ = PhysFrame::alloc(); }}\n"),
        "E0704",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad(b: DmaBuf) {{ let DmaBuf {{ frame: _, len }} = b; let _ = len; }}\n"
        ),
        "E0704",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad(o: Option<PhysFrame>) {{ match o {{ Option::Some(_) => {{}}, Option::None => {{}} }} }}\n"
        ),
        "E0704",
    );
    check_err_code(
        &format!("{hdr}\nfn bad(o: Option<PhysFrame>) {{ match o {{ _ => {{}} }} }}\n"),
        "E0704",
    );
    check_err_code(
        &format!("{hdr}\nfn bad() -> usize {{ return PhysFrame::alloc().paddr(); }}\n"),
        "E0704",
    );
    check_err_code(
        &format!("{hdr}\nfn bad() -> usize {{ return PhysFrame::alloc().paddr; }}\n"),
        "E0704",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad() {{ let mut f = PhysFrame::alloc(); f.free(); defer {{ f = PhysFrame::alloc(); }} }}\n"
        ),
        "E0704",
    );

    // E0705: overwriting live / deferred linear variable or linear field / pointer target
    check_err_code(
        &format!(
            "{hdr}\nfn bad() {{ let mut f = PhysFrame::alloc(); f = PhysFrame::alloc(); f.free(); }}\n"
        ),
        "E0705",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad() {{ let mut f = PhysFrame::alloc(); defer f.free(); f = PhysFrame::alloc(); }}\n"
        ),
        "E0705",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad(b0: DmaBuf) {{ let mut b = b0; b.frame = PhysFrame::alloc(); let DmaBuf {{ frame, len: _ }} = b; frame.free(); }}\n"
        ),
        "E0705",
    );
    check_err_code(
        &format!("{hdr}\nfn bad(p: *PhysFrame) {{ *p = PhysFrame::alloc(); }}\n"),
        "E0705",
    );

    // E0706: branch mismatch (`if`, `match`, `&&`, `defer` in branch) & loop consumption without re-init
    check_err_code(
        &format!("{hdr}\nfn bad(c: bool) {{ let f = PhysFrame::alloc(); if c {{ f.free(); }} }}\n"),
        "E0706",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad(c: bool) {{ let f = PhysFrame::alloc(); if c {{ f.free(); }} else {{ let _ = f.paddr(); }} }}\n"
        ),
        "E0706",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad(c: bool) {{ let f = PhysFrame::alloc(); if c {{ defer f.free(); }} }}\n"
        ),
        "E0706",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad(x: u8) {{ let f = PhysFrame::alloc(); match x {{ 0 => f.free(), _ => {{}} }} }}\n"
        ),
        "E0706",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn consume_bool(f: PhysFrame) -> bool {{ f.free(); return true; }}\nfn bad(c: bool) {{ let f = PhysFrame::alloc(); let _ = c && consume_bool(f); }}\n"
        ),
        "E0706",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad(c: bool) {{ let f = PhysFrame::alloc(); while c {{ f.free(); }} }}\n"
        ),
        "E0706",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn consume_bool(f: PhysFrame) -> bool {{ f.free(); return false; }}\nfn bad() {{ let f = PhysFrame::alloc(); while consume_bool(f) {{}} }}\n"
        ),
        "E0706",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad(c: bool) {{ let f = PhysFrame::alloc(); loop {{ f.free(); if c {{ break; }} }} }}\n"
        ),
        "E0706",
    );

    // E0707: moving linear field out of struct, moving out of `*ptr`, slice index, or `for`
    check_err_code(
        &format!(
            "{hdr}\nfn bad(b: DmaBuf) {{ b.frame.free(); let DmaBuf {{ frame, len: _ }} = b; frame.free(); }}\n"
        ),
        "E0707",
    );
    check_err_code(
        &format!("{hdr}\nfn bad(p: *const PhysFrame) {{ (*p).free(); }}\n"),
        "E0707",
    );
    check_err_code(
        &format!("{hdr}\nfn bad(s: []const PhysFrame) {{ s[0].free(); }}\n"),
        "E0707",
    );
    check_err_code(
        &format!("{hdr}\nfn bad(s: []const PhysFrame) {{ for f in s {{ f.free(); }} }}\n"),
        "E0707",
    );

    // Generic fn leaking linear type arg + generic/non-generic `self` method leaking `self` + multi-var return leak
    check_err_code(
        &format!(
            "{hdr}\nfn leak_gen<T>(x: T) {{ let _ = &x; }}\nfn bad() {{ leak_gen(PhysFrame::alloc()); }}\n"
        ),
        "E0704",
    );
    check_err_code(
        "@linear struct G<T> { v: T }\nimpl<T> G<T> { fn bad(self) {} }\nfn f() { let g = G::<u32> { v: 1 }; g.bad(); }\n",
        "E0704",
    );
    check_err_code(
        &format!(
            "{hdr}\nfn bad() -> PhysFrame {{ let a = PhysFrame::alloc(); let b = PhysFrame::alloc(); return a; }}\n"
        ),
        "E0704",
    );

    // E0085: Cross-module destructuring of a `@linear struct` with private fields is rejected,
    //        forcing callers to consume through the defining module's API.
    let dir = std::env::temp_dir().join(format!("mantle_test_linear_encap_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("frame.mantle"),
        r#"
@linear
@transparent
pub struct PhysFrame {
    paddr: usize,
}

impl PhysFrame {
    pub fn alloc(addr: usize) -> Self {
        return PhysFrame { paddr: addr };
    }
    pub fn paddr(&self) -> usize {
        return self.paddr;
    }
    pub fn free(self) {
        let PhysFrame { paddr: _ } = self;
    }
}
"#,
    )
    .unwrap();
    let main_bad = dir.join("main_bad.mantle");
    std::fs::write(
        &main_bad,
        r#"
import mem from "frame.mantle";
fn forge_drop(f: mem.PhysFrame) {
    let mem.PhysFrame { paddr: _ } = f;
}
"#,
    )
    .unwrap();
    let opts = mantle::driver::CompileOptions::default();
    let err = mantle::driver::check_file_frontend_only(&main_bad, &opts)
        .expect_err("cross-module destructuring of private linear field must fail with E0085");
    assert!(err.contains("E0085"), "expected E0085, got:\n{err}");

    let main_ok = dir.join("main_ok.mantle");
    std::fs::write(
        &main_ok,
        r#"
import mem from "frame.mantle";
fn good() -> usize {
    let f = mem.PhysFrame::alloc(0x8000_0000);
    let a = f.paddr();
    f.free();
    return a;
}
"#,
    )
    .unwrap();
    mantle::driver::check_file_frontend_only(&main_ok, &opts)
        .expect("cross-module API consumption of linear handle should succeed");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn custom_effects_forbid_and_effect_positive_and_negative() {
    // 1. Positive: clean unannotated helpers callable from @forbid, scoped @forbid, @irq + @forbid, methods & extern
    let ok_src = r#"
@effect(blocking)
extern fn ext_sleep(ms: u32);

@forbid(blocking)
extern fn ext_fast_tick() -> u32;

struct Queue {
    count: u32,
}

impl Queue {
    fn pure_inc(&mut self) -> u32 {
        self.count += 1;
        return self.count;
    }

    @effect(blocking, io)
    fn flush_blocking(&mut self) {
        ext_sleep(1);
    }
}

@irq_safe
fn pure_add(a: u32, b: u32) -> u32 {
    return a + b;
}

@forbid(blocking)
@forbid(io)
fn fast_path(q: *Queue) -> u32 {
    let t = ext_fast_tick();
    return pure_add(t, q.pure_inc());
}

@irq
@forbid(blocking)
fn timer_isr() {
    let _ = pure_add(1, 2);
}

fn mixed_fn(q: *Queue) {
    // Allowed outside @forbid block
    q.flush_blocking();
    @forbid(blocking) {
        let _ = pure_add(3, 4);
        let _ = q.pure_inc();
    }
    ext_sleep(5);
}
"#;
    check_ok(ok_src);

    // 2. Direct @forbid violation (E0712)
    check_err_code(
        r#"
@effect(blocking)
fn sleep_ms() {}

@forbid(blocking)
fn fast() {
    sleep_ms();
}
"#,
        "E0712",
    );

    // 3. Transitive @forbid violation with chain note (E0712)
    let trans_src = r#"
@effect(blocking)
fn sleep_ms() {}

fn mid() {
    sleep_ms();
}

@forbid(blocking)
fn isr_helper() {
    mid();
}
"#;
    let err = mantle::driver::check_source(
        "trans.mantle",
        trans_src,
        &mantle::layout::BoardProfile::riscv64_qemu_virt(),
    )
    .expect_err("expected E0712 for transitive @forbid violation");
    let rendered = err.render_all("trans.mantle", trans_src);
    assert!(rendered.contains("E0712"), "got:\n{rendered}");
    assert!(
        rendered.contains("mid -> sleep_ms"),
        "expected transitive effect chain note, got:\n{rendered}"
    );

    // 4. Scoped @forbid block catches direct and transitive violations (E0712)
    check_err_code(
        r#"
@effect(blocking)
fn sleep_ms() {}

fn helper() { sleep_ms(); }

fn outer() {
    @forbid(blocking) {
        helper();
    }
}
"#,
        "E0712",
    );

    // 5. Method with @effect called from @forbid function (E0712)
    check_err_code(
        r#"
struct Dev { x: u32 }
impl Dev {
    @effect(dma_init)
    fn reset(&mut self) { self.x = 0; }
}
@forbid(dma_init)
fn run(d: *Dev) {
    d.reset();
}
"#,
        "E0712",
    );

    // 6. @irq + @forbid(blocking) calling transitive blocking helper (E0712)
    check_err_code(
        r#"
@irq_safe
@effect(blocking)
fn yield_now() {}
@irq_safe
fn wake() { yield_now(); }
@irq
@forbid(blocking)
fn irq_handler() {
    wake();
}
"#,
        "E0712",
    );
}

#[test]
fn custom_effects_requires_and_provides_positive_and_negative() {
    // 1. Positive: @requires propagation, @provides fn/entry/irq discharge, scoped @provides + @forbid, defer, methods
    let ok_src = r#"
@requires(ring0)
extern fn write_cr3(val: u64);

struct RunQueue {
    len: u32,
}

impl RunQueue {
    @requires(sched_lock)
    fn enqueue(&mut self, tid: u32) {
        self.len +%= tid;
    }

    @requires(sched_lock, ring0)
    fn switch_to(&mut self, cr3: u64) {
        write_cr3(cr3);
        self.len +%= 1;
    }
}

@effect(blocking)
fn sleep_ms() {}

@requires(sched_lock)
fn enqueue_helper(q: *RunQueue, tid: u32) {
    q.enqueue(tid);
}

@requires(sched_lock)
fn unlock_assert() {}

@provides(sched_lock)
fn with_sched_lock(cb: @requires(sched_lock) @forbid(blocking) fn() -> u32) -> u32 {
    return cb();
}

@requires(sched_lock)
@forbid(blocking)
fn locked_work() -> u32 {
    return 42;
}

@entry
@provides(ring0)
fn kmain() -> ! {
    let mut q = RunQueue { len: 0 };
    write_cr3(0x8000_0000);
    @provides(sched_lock) @forbid(blocking) {
        defer {
            unlock_assert();
        }
        enqueue_helper(&mut q, 7);
        q.switch_to(0x8000_1000);
    }
    @forbid(blocking) @provides(sched_lock) {
        q.enqueue(1);
    }
    let _ = with_sched_lock(locked_work);
    sleep_ms();
    loop {}
}
"#;
    check_ok(ok_src);

    // 2. Calling @requires(sched_lock) without context -> E0713
    check_err_code(
        r#"
@requires(sched_lock)
fn enqueue() {}

fn caller() {
    enqueue();
}
"#,
        "E0713",
    );

    // 3. Calling @requires outside @provides block -> E0713
    check_err_code(
        r#"
@requires(sched_lock)
fn enqueue() {}

fn caller() {
    @provides(sched_lock) {
        enqueue();
    }
    enqueue();
}
"#,
        "E0713",
    );

    // 4. Multi-tag @requires missing one context -> E0713
    check_err_code(
        r#"
@requires(ring0, sched_lock)
fn switch_mm() {}

@provides(ring0)
fn caller() {
    switch_mm();
}
"#,
        "E0713",
    );

    // 5. Combined @provides + @forbid block rejects forbidden effect even while providing context -> E0712
    check_err_code(
        r#"
@requires(sched_lock)
@effect(blocking)
fn bad_locked_sleep() {}

fn caller() {
    @provides(sched_lock) @forbid(blocking) {
        bad_locked_sleep();
    }
}
"#,
        "E0712",
    );

    // 6. Calling @requires const fn in static initializer -> E0713
    check_err_code(
        r#"
struct S { v: u32 }
impl S {
    @requires(ring0)
    const fn new() -> Self { return S { v: 1 }; }
}
static G: S = S::new();
"#,
        "E0713",
    );
}

#[test]
fn custom_effects_generics_and_function_pointers() {
    // 1. Positive: generic inference for @requires and @forbid, fn-ptr subtyping, static fn-ptr tables
    let ok_src = r#"
@requires(sched_lock)
fn locked_add(x: u32) -> u32 {
    return x + 1;
}

@forbid(blocking)
fn fast_add(x: u32) -> u32 {
    return x + 2;
}

fn plain_add(x: u32) -> u32 {
    return x + 3;
}

// Unannotated generic wrapper infers custom effects per concrete instantiation
fn apply<F>(cb: F, x: u32) -> u32 {
    return cb(x);
}

// Generic lock guard inferring return type R from fn pointer argument
@provides(sched_lock)
fn with_lock<R>(cb: @requires(sched_lock) fn() -> R) -> R {
    return cb();
}

@requires(sched_lock)
fn read_sched() -> u64 {
    return 99;
}

static FAST_HOOK: @forbid(blocking) fn(u32) -> u32 = plain_add;
static LOCKED_HOOK: @requires(sched_lock) fn(u32) -> u32 = locked_add;

@forbid(blocking)
fn run_fast() -> u32 {
    let f1: @forbid(blocking) fn(u32) -> u32 = fast_add;
    let f2: @forbid(blocking) fn(u32) -> u32 = plain_add; // clean fn converts to @forbid fn ptr
    let a = apply(f1, 10);
    let b = apply(f2, 20);
    let c = FAST_HOOK(30);
    return a + b + c;
}

fn run_subtyping() -> u32 {
    // Covariant widening: @forbid(blocking) fn(...) -> fn(...)
    let f: @forbid(blocking) fn(u32) -> u32 = fast_add;
    let w: fn(u32) -> u32 = f;
    let a = apply(w, 1);

    // Contravariant widening: fn(...) -> @requires(sched_lock) fn(...)
    let req_cb: @requires(sched_lock) fn(u32) -> u32 = plain_add;
    let mut b: u32 = 0;
    @provides(sched_lock) {
        let locked_fp: @requires(sched_lock) fn(u32) -> u32 = locked_add;
        b = apply(locked_fp, 2) + apply(req_cb, 3) + LOCKED_HOOK(4);
    }
    let c = with_lock(read_sched) as u32;
    return a + b + c;
}
"#;
    let ir = check_ok(ok_src);
    // Verify distinct mangling for different effect-typed FnPtr instantiations of `apply<F>`
    assert!(ir.contains("apply__fn_fb_blocking_"), "got IR:\n{ir}");
    assert!(ir.contains("apply__fn_rq_sched_lock_"), "got IR:\n{ir}");

    // 2. Generic instantiation inferring @requires(sched_lock) fails when called without sched_lock -> E0713
    check_err_code(
        r#"
@requires(sched_lock)
fn locked_add(x: u32) -> u32 { return x + 1; }

fn apply<F>(cb: F, x: u32) -> u32 { return cb(x); }

fn bad() -> u32 {
    let f: @requires(sched_lock) fn(u32) -> u32 = locked_add;
    return apply(f, 10);
}
"#,
        "E0713",
    );

    // 3. Generic instantiation with unconstrained fn() fails when called from @forbid(blocking) -> E0712
    check_err_code(
        r#"
fn apply<F>(cb: F) { cb(); }

@forbid(blocking)
fn bad(cb: fn()) {
    apply(cb);
}
"#,
        "E0712",
    );

    // 4. Function pointer narrowing: fn() -> @forbid(blocking) fn() rejected -> E0714
    check_err_code(
        r#"
fn bad(p: fn()) {
    let _: @forbid(blocking) fn() = p;
}
"#,
        "E0714",
    );

    // 5. Function pointer requirement erasure: @requires(sched_lock) fn() -> fn() rejected -> E0714
    check_err_code(
        r#"
@requires(sched_lock)
fn locked() {}

fn bad() {
    let _: fn() = locked;
}
"#,
        "E0714",
    );

    // 6. Function pointer requirement narrowing: @requires(a, b) fn() -> @requires(a) fn() rejected -> E0714
    check_err_code(
        r#"
fn bad(p: @requires(a, b) fn()) {
    let _: @requires(a) fn() = p;
}
"#,
        "E0714",
    );

    // 7. Converting direct or transitive @effect(blocking) fn to @forbid(blocking) fn() -> E0714
    check_err_code(
        r#"
@effect(blocking)
fn sleep_ms() {}

fn mid() { sleep_ms(); }

fn bad() {
    let _: @forbid(blocking) fn() = mid;
}
"#,
        "E0714",
    );

    // 8. Generic struct method infers @requires per concrete instantiation (ok for plain fn(), E0713 for @requires fn())
    check_ok(
        r#"
struct Runner<F> { cb: F }
impl<F> Runner<F> {
    fn go(&self) { (self.cb)(); }
}
@requires(sched_lock)
fn locked() {}
fn plain() {}

fn run_plain() {
    let f: fn() = plain;
    let r = Runner { cb: f };
    r.go();
}
@provides(sched_lock)
fn run_locked() {
    let f: @requires(sched_lock) fn() = locked;
    let r = Runner { cb: f };
    r.go();
}
"#,
    );
    check_err_code(
        r#"
struct Runner<F> { cb: F }
impl<F> Runner<F> {
    fn go(&self) { (self.cb)(); }
}
@requires(sched_lock)
fn locked() {}

fn bad_locked() {
    let f: @requires(sched_lock) fn() = locked;
    let r = Runner { cb: f };
    r.go();
}
"#,
        "E0713",
    );

    // 9. Direct indirect call through plain fn() inside @forbid(blocking) -> E0712
    check_err_code(
        r#"
@forbid(blocking)
fn bad(cb: fn()) {
    cb();
}
"#,
        "E0712",
    );

    // 10. Direct indirect call through @requires(sched_lock) fn() without context -> E0713
    check_err_code(
        r#"
fn bad(cb: @requires(sched_lock) fn()) {
    cb();
}
"#,
        "E0713",
    );
}

#[test]
fn custom_effects_validation_zero_cost_fmt_and_lsp() {
    // 1. Reserved built-in effect names rejected with E0710
    for reserved in ["irq_safe", "no_fp", "no_alloc", "alloc"] {
        check_err_code(&format!("@effect({reserved})\nfn f() {{}}"), "E0710");
        check_err_code(&format!("@forbid({reserved})\nfn f() {{}}"), "E0710");
        check_err_code(&format!("@requires({reserved})\nfn f() {{}}"), "E0710");
        check_err_code(&format!("@provides({reserved})\nfn f() {{}}"), "E0710");
        check_err_code(
            &format!("fn f(cb: @forbid({reserved}) fn()) {{ let _ = cb; }}"),
            "E0710",
        );
        check_err_code(&format!("fn f() {{ @provides({reserved}) {{}} }}"), "E0710");
    }

    // 2. Empty effect tag list rejected with E0710
    check_err_code("@effect()\nfn f() {}", "E0710");
    check_err_code("@forbid()\nfn f() {}", "E0710");
    check_err_code("@requires()\nfn f() {}", "E0710");
    check_err_code("@provides()\nfn f() {}", "E0710");

    // 3. Contradictions and invalid placements rejected with E0711 / E0014
    check_err_code("@effect(blocking)\n@forbid(blocking)\nfn f() {}", "E0711");
    check_err_code("@requires(ring0)\n@provides(ring0)\nfn f() {}", "E0711");
    check_err_code(
        "@entry\n@requires(ring0)\nfn kmain() -> ! { loop {} }",
        "E0711",
    );
    check_err_code("@irq\n@requires(ring0)\nfn isr() {}", "E0711");
    check_err_code(
        "@task(stack = 1024)\n@requires(ring0)\nfn worker() -> ! { loop {} }",
        "E0711",
    );
    check_err_code("@test\n@requires(ring0)\nfn t() {}", "E0711");
    check_err_code("@provides(ring0)\nextern fn ext_f();", "E0711");
    check_err_code("@effect(io)\nstruct S { x: u32 }", "E0014");
    check_err_code("@forbid(io)\nenum E { A }", "E0014");
    check_err_code("@requires(ring0)\nstatic G: u32 = 0;", "E0014");

    // 4. Zero-cost LLVM IR proof: identical IR with and without custom effect annotations / scopes
    let plain_ir = check_ok(
        r#"
fn leaf(x: u32) -> u32 {
    return x + 1;
}
fn caller(x: u32) -> u32 {
    let mut y: u32 = x;
    y = leaf(y);
    return y;
}
"#,
    );
    let annotated_ir = check_ok(
        r#"
@requires(sched_lock)
@forbid(blocking)
fn leaf(x: u32) -> u32 {
    return x + 1;
}
@forbid(blocking)
fn caller(x: u32) -> u32 {
    let mut y: u32 = x;
    @provides(sched_lock) @forbid(io) {
        y = leaf(y);
    }
    return y;
}
"#,
    );
    assert_eq!(
        plain_ir, annotated_ir,
        "custom static effects must emit byte-for-byte identical LLVM IR"
    );

    // 5. Formatter preserves custom effect attributes, scoped blocks, and fn-ptr types idempotently
    let unformatted = r#"
@effect(blocking,io)
fn sleep_io(){}
@forbid(blocking)
@requires(sched_lock)
fn step(cb:@forbid(blocking)@requires(sched_lock)fn(u32)->u32,x:u32)->u32{
@provides(ring0)@forbid(io){
return cb(x);
}
}
"#;
    let formatted = mantle::fmt::format_source(unformatted).expect("format custom effects failed");
    assert!(
        formatted.contains("@effect(blocking, io)"),
        "got:\n{formatted}"
    );
    assert!(
        formatted.contains("cb: @forbid(blocking) @requires(sched_lock) fn(u32) -> u32"),
        "got:\n{formatted}"
    );
    assert!(
        formatted.contains("@provides(ring0) @forbid(io) {"),
        "got:\n{formatted}"
    );
    let reformatted = mantle::fmt::format_source(&formatted).expect("reformat failed");
    assert_eq!(formatted, reformatted, "formatter must be idempotent");

    // 6. LSP hover displays custom effect attributes & reports E0713 diagnostic
    let mut server = mantle::lsp::LspServer::new(mantle::layout::BoardProfile::riscv64_qemu_virt());
    let uri = "file:///custom_effects.mantle";
    let lsp_src = "@forbid(blocking)\n@requires(sched_lock)\nfn enqueue(x: u32) -> u32 {\n    return x + 1;\n}\nfn bad() -> u32 {\n    return enqueue(1);\n}\n";
    let open = mantle::lsp::JsonVal::Obj(vec![
        ("jsonrpc".into(), mantle::lsp::JsonVal::Str("2.0".into())),
        (
            "method".into(),
            mantle::lsp::JsonVal::Str("textDocument/didOpen".into()),
        ),
        (
            "params".into(),
            mantle::lsp::JsonVal::Obj(vec![(
                "textDocument".into(),
                mantle::lsp::JsonVal::Obj(vec![
                    ("uri".into(), mantle::lsp::JsonVal::Str(uri.into())),
                    ("text".into(), mantle::lsp::JsonVal::Str(lsp_src.into())),
                ]),
            )]),
        ),
    ]);
    let (open_msgs, _) = server.handle_message(&open);
    let open_json: String = open_msgs.iter().map(|m| m.serialize()).collect();
    assert!(
        open_json.contains("E0713"),
        "expected LSP publishDiagnostics to contain E0713, got:\n{open_json}"
    );

    // Hover on `enqueue` at line 2, char 4
    let hover_req = mantle::lsp::JsonVal::Obj(vec![
        ("jsonrpc".into(), mantle::lsp::JsonVal::Str("2.0".into())),
        ("id".into(), mantle::lsp::JsonVal::Num(1)),
        (
            "method".into(),
            mantle::lsp::JsonVal::Str("textDocument/hover".into()),
        ),
        (
            "params".into(),
            mantle::lsp::JsonVal::Obj(vec![
                (
                    "textDocument".into(),
                    mantle::lsp::JsonVal::Obj(vec![(
                        "uri".into(),
                        mantle::lsp::JsonVal::Str(uri.into()),
                    )]),
                ),
                (
                    "position".into(),
                    mantle::lsp::JsonVal::Obj(vec![
                        ("line".into(), mantle::lsp::JsonVal::Num(2)),
                        ("character".into(), mantle::lsp::JsonVal::Num(4)),
                    ]),
                ),
            ]),
        ),
    ]);
    let (hres, _) = server.handle_message(&hover_req);
    let hover_json = hres[0].serialize();
    assert!(
        hover_json.contains("@forbid(blocking)") && hover_json.contains("@requires(sched_lock)"),
        "expected hover to show custom effects, got:\n{hover_json}"
    );
}

#[test]
fn test_override_manifest_parsing_inheritance_and_lsp() {
    use mantle::driver::OptLevel;
    use mantle::layout::PrivilegeMode;
    use mantle::project::load_manifest;

    let tmp = std::env::temp_dir().join(format!(
        "mantle_test_override_manifest_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("user/netd");
    let abi = tmp.join("abi");
    let testkit = tmp.join("testkit");
    std::fs::create_dir_all(pkg.join("tests")).unwrap();
    std::fs::create_dir_all(&abi).unwrap();
    std::fs::create_dir_all(&testkit).unwrap();

    std::fs::write(abi.join("types.mantle"), "pub const MAGIC: u32 = 42;\n").unwrap();
    std::fs::write(
        testkit.join("kit.mantle"),
        "pub fn expect_magic(v: u32) -> bool { return v == 42; }\n",
    )
    .unwrap();
    std::fs::write(tmp.join("user/link.ld"), "ENTRY(_start)\n").unwrap();
    std::fs::write(
        pkg.join("main.mantle"),
        "import types from \"abi/types.mantle\";\n@entry\nfn kmain() -> ! {\n    let _ = types.MAGIC;\n    loop { cpu_wait(); }\n}\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("tests/tests.mantle"),
        "import types from \"abi/types.mantle\";\nimport kit from \"testkit/kit.mantle\";\n@test\nfn test_magic() {\n    assert(kit.expect_magic(types.MAGIC));\n}\n",
    )
    .unwrap();

    // 1. Board swap in `[test]`: clears base linker_script, extra_objects, smp, clang_flags
    std::fs::write(
        pkg.join("mantle.toml"),
        r#"[package]
name = "rix-netd"
entry = "main.mantle"

[target]
board = "x86_64-freestanding"
opt = "2"
smp = true
clang_flags = ["-DPROD"]
extra_objects = ["../crt0.o"]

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
stack = "128K"

[test.dependencies]
testkit = { path = "../../testkit" }
"#,
    )
    .unwrap();

    let m = load_manifest(&pkg.join("mantle.toml")).expect("load manifest with [test]");
    // Base target is untouched by [test]
    assert_eq!(m.name, "rix-netd");
    assert_eq!(m.entry, pkg.join("main.mantle"));
    assert_eq!(m.board.name, "x86_64-freestanding");
    assert!(!m.board.pvh_boot);
    assert_eq!(m.board.ram_origin, 0x0040_0000);
    assert_eq!(m.board.ram_length, 4 * 1024 * 1024);
    assert_eq!(m.board.stack_size, 64 * 1024);
    assert!(m.board.smp);
    assert_eq!(m.board.extra_clang_flags, vec!["-DPROD"]);
    assert_eq!(m.linker_script, Some(pkg.join("../link.ld")));
    assert_eq!(m.extra_objects, vec![pkg.join("../crt0.o")]);
    assert!(m.package_roots.contains_key("abi"));
    assert!(!m.package_roots.contains_key("testkit"));

    let base_opts = m.to_compile_options();
    assert_eq!(base_opts.build_dir, pkg.join(".mantle/build"));

    // Test profile swaps board, clears linker_script/extra_objects/smp/clang_flags, merges deps, isolates build_dir
    assert_eq!(m.test_entry(), pkg.join("tests/tests.mantle"));
    let test_opts = m.to_test_compile_options();
    assert_eq!(test_opts.board.name, "x86_64-pvh");
    assert!(test_opts.board.pvh_boot);
    assert_eq!(test_opts.board.ram_origin, 0x0010_0000);
    assert_eq!(test_opts.board.ram_length, 64 * 1024 * 1024);
    assert_eq!(test_opts.board.stack_size, 128 * 1024);
    assert!(!test_opts.board.smp);
    assert_eq!(
        test_opts.board.extra_clang_flags,
        BoardProfile::x86_64_pvh().extra_clang_flags
    );
    assert_eq!(test_opts.opt, OptLevel::O2);
    assert!(test_opts.linker_script.is_none());
    assert!(test_opts.extra_objects.is_empty());
    assert_eq!(test_opts.build_dir, pkg.join(".mantle/build/test"));
    assert!(test_opts.package_roots.contains_key("abi"));
    assert!(test_opts.package_roots.contains_key("testkit"));

    // mantle.lock uses portable POSIX-relative paths (les_72cc8d0c48fd39a6)
    let lock = std::fs::read_to_string(pkg.join("mantle.lock")).expect("mantle.lock written");
    assert!(
        lock.contains("source = \"path:../../abi\"")
            && lock.contains("source = \"path:../../testkit\""),
        "unexpected mantle.lock:\n{lock}"
    );
    assert!(
        !lock.contains(tmp.to_str().unwrap()),
        "mantle.lock must not contain absolute paths:\n{lock}"
    );

    // 2. LSP does not break on manifests with [test] & [test.dependencies] (both main and test files)
    let mut server = mantle::lsp::LspServer::new(BoardProfile::riscv64_qemu_virt());
    for (p, src_path) in [
        (pkg.join("main.mantle"), pkg.join("main.mantle")),
        (
            pkg.join("tests/tests.mantle"),
            pkg.join("tests/tests.mantle"),
        ),
    ] {
        let uri = format!("file://{}", p.display());
        let src_text = std::fs::read_to_string(&src_path).unwrap();
        let open = mantle::lsp::JsonVal::Obj(vec![
            ("jsonrpc".into(), mantle::lsp::JsonVal::Str("2.0".into())),
            (
                "method".into(),
                mantle::lsp::JsonVal::Str("textDocument/didOpen".into()),
            ),
            (
                "params".into(),
                mantle::lsp::JsonVal::Obj(vec![(
                    "textDocument".into(),
                    mantle::lsp::JsonVal::Obj(vec![
                        ("uri".into(), mantle::lsp::JsonVal::Str(uri)),
                        ("text".into(), mantle::lsp::JsonVal::Str(src_text)),
                    ]),
                )]),
            ),
        ]);
        let (msgs, _) = server.handle_message(&open);
        let json: String = msgs.iter().map(|msg| msg.serialize()).collect();
        assert!(
            json.contains("\"diagnostics\":[]"),
            "expected zero LSP diagnostics for {}, got:\n{json}",
            p.display()
        );
    }

    // 3. Same-board `[test]` inherits base board/linker_script/extra_objects and applies overrides
    std::fs::write(
        pkg.join("mantle.toml"),
        r#"[package]
name = "same-board"
entry = "main.mantle"

[target]
board = "riscv64-qemu-virt"
opt = "2"

[memory]
linker_script = "../link.ld"

[build]
extra_objects = ["../crt0.o"]

[test]
opt = "0"
stack = "256K"
privilege = "supervisor"
smp = true
clang_flags = ["-DTEST_MODE"]
runner = ["qemu-system-riscv64", "-kernel", "{elf}"]
"#,
    )
    .unwrap();
    let m2 = load_manifest(&pkg.join("mantle.toml")).expect("same-board [test]");
    let t2 = m2.to_test_compile_options();
    assert_eq!(t2.board.name, "riscv64-qemu-virt");
    assert_eq!(t2.opt, OptLevel::O0);
    assert_eq!(t2.board.stack_size, 256 * 1024);
    assert_eq!(t2.board.privilege, PrivilegeMode::Supervisor);
    assert!(t2.board.smp);
    assert_eq!(t2.board.extra_clang_flags, vec!["-DTEST_MODE"]);
    assert_eq!(
        t2.board.runner,
        Some(vec![
            "qemu-system-riscv64".to_owned(),
            "-kernel".to_owned(),
            "{elf}".to_owned()
        ])
    );
    assert_eq!(t2.linker_script, Some(pkg.join("../link.ld")));
    assert_eq!(t2.extra_objects, vec![pkg.join("../crt0.o")]);

    // 4. Explicit clearing of linker_script and extra_objects when keeping same board
    std::fs::write(
        pkg.join("mantle.toml"),
        r#"[package]
name = "clear-test"
entry = "main.mantle"
[target]
board = "riscv64-qemu-virt"
[memory]
linker_script = "../link.ld"
[build]
extra_objects = ["../crt0.o"]
[test]
linker_script = ""
extra_objects = []
"#,
    )
    .unwrap();
    let m3 = load_manifest(&pkg.join("mantle.toml")).expect("clear [test]");
    let t3 = m3.to_test_compile_options();
    assert!(t3.linker_script.is_none());
    assert!(t3.extra_objects.is_empty());

    // 5. Validation errors in [test]
    std::fs::write(
        pkg.join("mantle.toml"),
        "[package]\nname = \"bad\"\n[test]\nboard = \"x86_64-pvh\"\nprivilege = \"supervisor\"\n",
    )
    .unwrap();
    assert!(load_manifest(&pkg.join("mantle.toml")).is_err());

    std::fs::write(
        pkg.join("mantle.toml"),
        "[package]\nname = \"bad\"\n[test]\nstack = 0\n",
    )
    .unwrap();
    assert!(load_manifest(&pkg.join("mantle.toml")).is_err());

    std::fs::write(
        pkg.join("mantle.toml"),
        "[package]\nname = \"bad\"\n[test]\nunknown_key = \"x\"\n",
    )
    .unwrap();
    assert!(load_manifest(&pkg.join("mantle.toml")).is_err());

    // 6. LSP keeps base `[target]` board for `main.mantle` when `[test]` omits `entry`
    //    (arm-cortex-m4 is 32-bit so `@entry fn boot(a: u64)` triggers E0302, whereas x86_64-pvh would allow it)
    std::fs::write(
        pkg.join("mantle.toml"),
        r#"[package]
name = "ptr32-pkg"
entry = "main.mantle"

[target]
board = "arm-cortex-m4"

[test]
board = "x86_64-pvh"
"#,
    )
    .unwrap();
    let ptr32_src = "@entry\nfn boot(a: u64) -> ! {\n    let _ = a;\n    loop {}\n}\n";
    std::fs::write(pkg.join("main.mantle"), ptr32_src).unwrap();
    let mut lsp_32 = mantle::lsp::LspServer::new(BoardProfile::riscv64_qemu_virt());
    let main_uri = format!("file://{}", pkg.join("main.mantle").display());
    let open_main = mantle::lsp::JsonVal::Obj(vec![
        ("jsonrpc".into(), mantle::lsp::JsonVal::Str("2.0".into())),
        (
            "method".into(),
            mantle::lsp::JsonVal::Str("textDocument/didOpen".into()),
        ),
        (
            "params".into(),
            mantle::lsp::JsonVal::Obj(vec![(
                "textDocument".into(),
                mantle::lsp::JsonVal::Obj(vec![
                    ("uri".into(), mantle::lsp::JsonVal::Str(main_uri)),
                    ("text".into(), mantle::lsp::JsonVal::Str(ptr32_src.into())),
                ]),
            )]),
        ),
    ]);
    let (msgs_32, _) = lsp_32.handle_message(&open_main);
    let json_32: String = msgs_32.iter().map(|msg| msg.serialize()).collect();
    assert!(
        json_32.contains("E0302"),
        "LSP must use base arm-cortex-m4 (32-bit) board for main.mantle when [test].entry is omitted, got:\n{json_32}"
    );

    // 7. Broken `[test.dependencies]` must not break `load_manifest` or LSP for `main.mantle`,
    //    duplicate base+test deps reuse base resolution, and `try_to_test_compile_options()` surfaces the error.
    std::fs::write(
        pkg.join("main.mantle"),
        "import types from \"abi/types.mantle\";\n@entry\nfn kmain() -> ! {\n    let _ = types.MAGIC;\n    loop { cpu_wait(); }\n}\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("mantle.toml"),
        r#"[package]
name = "resilient-pkg"
entry = "main.mantle"

[target]
board = "riscv64-qemu-virt"

[dependencies]
abi = { path = "../../abi" }

[test]
board = "x86_64-pvh"

[test.dependencies]
abi = { path = "../../abi" }
missing = { path = "../../does_not_exist" }
"#,
    )
    .unwrap();
    let m_res = load_manifest(&pkg.join("mantle.toml"))
        .expect("broken [test.dependencies] must not fail load_manifest");
    assert!(m_res.package_roots.contains_key("abi"));
    let test_err = m_res
        .try_to_test_compile_options()
        .expect_err("try_to_test_compile_options must report missing [test.dependencies]");
    assert!(
        test_err.contains("missing"),
        "unexpected test dep error: {test_err}"
    );
    let mut lsp_res = mantle::lsp::LspServer::new(BoardProfile::arm_cortex_m4());
    let main_src_res = std::fs::read_to_string(pkg.join("main.mantle")).unwrap();
    let open_res = mantle::lsp::JsonVal::Obj(vec![
        ("jsonrpc".into(), mantle::lsp::JsonVal::Str("2.0".into())),
        (
            "method".into(),
            mantle::lsp::JsonVal::Str("textDocument/didOpen".into()),
        ),
        (
            "params".into(),
            mantle::lsp::JsonVal::Obj(vec![(
                "textDocument".into(),
                mantle::lsp::JsonVal::Obj(vec![
                    (
                        "uri".into(),
                        mantle::lsp::JsonVal::Str(format!(
                            "file://{}",
                            pkg.join("main.mantle").display()
                        )),
                    ),
                    ("text".into(), mantle::lsp::JsonVal::Str(main_src_res)),
                ]),
            )]),
        ),
    ]);
    let (res_msgs, _) = lsp_res.handle_message(&open_res);
    let res_json: String = res_msgs.iter().map(|msg| msg.serialize()).collect();
    assert!(
        res_json.contains("\"diagnostics\":[]"),
        "LSP must still resolve main.mantle cleanly when [test.dependencies] is broken:\n{res_json}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn workspace_manifest_parsing_globs_selection_and_errors() {
    use mantle::project::{
        LoadedManifest, find_ancestor_workspace, load_manifest, load_project_or_workspace,
        load_workspace,
    };

    let tmp = std::env::temp_dir().join(format!("mantle_ws_manifest_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    for (dir, name) in [
        ("abi", "rix-abi"),
        ("kernel", "rix-kernel"),
        ("user/netd", "rix-netd"),
        ("user/cowstore", "rix-cowstore"),
        ("user/experimental", "rix-exp"),
    ] {
        let p = tmp.join(dir);
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(
            p.join("mantle.toml"),
            format!("[package]\nname = \"{name}\"\nentry = \"main.mantle\"\n"),
        )
        .unwrap();
        std::fs::write(
            p.join("main.mantle"),
            "@entry\nfn kmain() -> ! { loop {} }\n",
        )
        .unwrap();
    }

    // Multi-line members array with comments, trailing comma, trailing glob, overlap dedup, and exclude
    std::fs::write(
        tmp.join("mantle.toml"),
        r#"[workspace]
members = [
    "abi",          # shared types
    "kernel",
    "user/netd",    # explicit before glob (should dedup)
    "user/*",
]
exclude = [
    "user/experimental",
]
"#,
    )
    .unwrap();

    // Virtual workspace rejected by load_manifest, loaded as Workspace by load_project_or_workspace
    assert!(load_manifest(&tmp.join("mantle.toml")).is_err());
    let ws = match load_project_or_workspace(&tmp.join("mantle.toml")).expect("load workspace") {
        LoadedManifest::Workspace(w) => w,
        LoadedManifest::Package(_) => panic!("expected Workspace"),
    };
    let rels: Vec<&str> = ws.members.iter().map(|m| m.rel_path.as_str()).collect();
    let names: Vec<&str> = ws.members.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(rels, vec!["abi", "kernel", "user/netd", "user/cowstore"]);
    assert_eq!(
        names,
        vec!["rix-abi", "rix-kernel", "rix-netd", "rix-cowstore"]
    );

    // Ancestor discovery from nested member directory
    let found = find_ancestor_workspace(&tmp.join("user/netd"))
        .expect("find ancestor")
        .expect("workspace found");
    assert_eq!(
        std::fs::canonicalize(found).unwrap(),
        std::fs::canonicalize(tmp.join("mantle.toml")).unwrap()
    );

    // Member selection by name, rel_path, ./rel_path, and unique basename
    let by_name = ws.select_members(&["rix-netd".into()]).unwrap();
    assert_eq!(by_name.len(), 1);
    assert_eq!(by_name[0].rel_path, "user/netd");

    let by_path = ws.select_members(&["./user/cowstore/".into()]).unwrap();
    assert_eq!(by_path.len(), 1);
    assert_eq!(by_path[0].name, "rix-cowstore");

    let by_base = ws.select_members(&["netd".into(), "abi".into()]).unwrap();
    assert_eq!(by_base.len(), 2);
    assert_eq!(by_base[0].name, "rix-netd");
    assert_eq!(by_base[1].name, "rix-abi");

    assert!(ws.select_members(&["nonexistent".into()]).is_err());

    // Error cases: empty members, unsupported glob, missing member, unknown key
    std::fs::write(tmp.join("bad1.toml"), "[workspace]\nmembers = []\n").unwrap();
    assert!(load_workspace(&tmp.join("bad1.toml")).is_err());

    std::fs::write(
        tmp.join("bad2.toml"),
        "[workspace]\nmembers = [\"user/*/sub\"]\n",
    )
    .unwrap();
    assert!(load_workspace(&tmp.join("bad2.toml")).is_err());

    std::fs::write(
        tmp.join("bad3.toml"),
        "[workspace]\nmembers = [\"missing_pkg\"]\n",
    )
    .unwrap();
    assert!(load_workspace(&tmp.join("bad3.toml")).is_err());

    std::fs::write(
        tmp.join("bad4.toml"),
        "[workspace]\nmembers = [\"abi\"]\nfoo = \"bar\"\n",
    )
    .unwrap();
    assert!(load_workspace(&tmp.join("bad4.toml")).is_err());

    // Security & normalization: reject absolute paths, leading `/`/`\\`, `/*`, and `..` traversal
    for bad_pat in [
        "/abs/pkg",
        "/",
        "/*",
        "\\abs\\pkg",
        "../outside",
        "user/../abi",
        "user/../*",
        "",
    ] {
        let p = tmp.join("bad_path.toml");
        let escaped = bad_pat.replace('\\', "\\\\");
        std::fs::write(&p, format!("[workspace]\nmembers = [\"{escaped}\"]\n")).unwrap();
        assert!(
            load_workspace(&p).is_err(),
            "expected workspace member pattern '{bad_pat}' to be rejected"
        );
    }

    // Collapsing redundant `/` and `.` segments normalizes cleanly
    let norm_ws_path = tmp.join("norm_ws.toml");
    std::fs::write(
        &norm_ws_path,
        "[workspace]\nmembers = [\".//abi\", \"user//netd/\"]\n",
    )
    .unwrap();
    let norm_ws = load_workspace(&norm_ws_path).expect("normalized relative paths");
    let norm_rels: Vec<&str> = norm_ws
        .members
        .iter()
        .map(|m| m.rel_path.as_str())
        .collect();
    assert_eq!(norm_rels, vec!["abi", "user/netd"]);

    // TOML parser strictness: unclosed quotes, missing comma across lines, empty array elements, unescaped interior quote
    for (label, content) in [
        (
            "unclosed quote at EOL",
            "[workspace]\nmembers = [\n  \"abi\n]\n",
        ),
        (
            "missing comma in multiline array",
            "[workspace]\nmembers = [\n  \"abi\"\n  \"kernel\"\n]\n",
        ),
        (
            "empty middle array element",
            "[workspace]\nmembers = [\"abi\", , \"kernel\"]\n",
        ),
        (
            "leading comma in array",
            "[workspace]\nmembers = [, \"abi\"]\n",
        ),
        (
            "double trailing comma in array",
            "[workspace]\nmembers = [\"abi\", ,]\n",
        ),
        ("lone comma in array", "[workspace]\nmembers = [,]\n"),
        ("unescaped interior quote", "[package]\nname = \"a\"b\"\n"),
    ] {
        let p = tmp.join("bad_toml.toml");
        std::fs::write(&p, content).unwrap();
        let res = if content.contains("[workspace]") {
            load_workspace(&p).map(|_| ())
        } else {
            load_manifest(&p).map(|_| ())
        };
        assert!(res.is_err(), "expected TOML error for case: {label}");
    }

    // JSON control-character escaping in `format_workspace_size_json`
    let dummy_audit = mantle::stack_audit::ElfAuditReport {
        entry_addr: 0x8000_0000,
        text_bytes: 16,
        rodata_bytes: 0,
        data_bytes: 0,
        bss_bytes: 0,
        sections: Vec::new(),
        frame_sizes: std::collections::HashMap::new(),
        call_graph: std::collections::HashMap::new(),
        stack: mantle::stack_audit::StackUsage::Bounded {
            max_bytes: 0,
            main_bytes: 0,
            budget_bytes: 65536,
            chain: Vec::new(),
            irq_layers: Vec::new(),
        },
        task_stacks: Vec::new(),
    };
    let board = BoardProfile::riscv64_qemu_virt();
    let ws_json = mantle::stack_audit::format_workspace_size_json(&[(
        "ctrl\x07\x1bname",
        "pkg/a",
        &board,
        &dummy_audit,
    )]);
    assert!(
        ws_json.contains("ctrl\\u0007\\u001bname"),
        "expected control chars escaped as \\uXXXX, got:\n{ws_json}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_timeout_manifest_parsing_defaults_isolation_and_errors() {
    use std::time::Duration;

    use mantle::driver::{CompileOptions, DEFAULT_TEST_TIMEOUT_SECS};
    use mantle::project::{load_manifest, load_workspace};

    assert_eq!(DEFAULT_TEST_TIMEOUT_SECS, 30);
    assert_eq!(
        CompileOptions::default().test_timeout,
        Duration::from_secs(30)
    );

    let tmp = std::env::temp_dir().join(format!("mantle_test_timeout_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg_a = tmp.join("pkg_a");
    let pkg_b = tmp.join("pkg_b");
    std::fs::create_dir_all(&pkg_a).unwrap();
    std::fs::create_dir_all(&pkg_b).unwrap();
    std::fs::write(
        pkg_a.join("main.mantle"),
        "@entry\nfn kmain() -> ! { loop {} }\n",
    )
    .unwrap();
    std::fs::write(
        pkg_b.join("main.mantle"),
        "@entry\nfn kmain() -> ! { loop {} }\n",
    )
    .unwrap();

    // 1. Omitted `[test]` defaults to 30s for both normal and test options
    let manifest_b = pkg_b.join("mantle.toml");
    std::fs::write(
        &manifest_b,
        "[package]\nname = \"pkg-b\"\nentry = \"main.mantle\"\n",
    )
    .unwrap();
    let mb = load_manifest(&manifest_b).expect("load pkg_b");
    assert!(mb.test.is_none());
    assert_eq!(
        mb.to_compile_options().test_timeout,
        Duration::from_secs(30)
    );
    assert_eq!(
        mb.try_to_test_compile_options().unwrap().test_timeout,
        Duration::from_secs(30)
    );

    // 2. `[test]` without `timeout` also defaults to 30s
    let manifest_a = pkg_a.join("mantle.toml");
    std::fs::write(
        &manifest_a,
        "[package]\nname = \"pkg-a\"\nentry = \"main.mantle\"\n\n[test]\nopt = \"0\"\n",
    )
    .unwrap();
    let ma_default = load_manifest(&manifest_a).expect("load pkg_a default timeout");
    assert_eq!(ma_default.test.as_ref().unwrap().timeout_secs, None);
    assert_eq!(
        ma_default
            .try_to_test_compile_options()
            .unwrap()
            .test_timeout,
        Duration::from_secs(30)
    );

    // 3. `[test].timeout` applies only to test compile options, leaving `to_compile_options` untouched
    std::fs::write(
        &manifest_a,
        "[package]\nname = \"pkg-a\"\nentry = \"main.mantle\"\n\n[test]\ntimeout = 120\n",
    )
    .unwrap();
    let ma = load_manifest(&manifest_a).expect("load pkg_a with timeout = 120");
    assert_eq!(ma.test.as_ref().unwrap().timeout_secs, Some(120));
    assert_eq!(
        ma.to_compile_options().test_timeout,
        Duration::from_secs(30)
    );
    assert_eq!(
        ma.try_to_test_compile_options().unwrap().test_timeout,
        Duration::from_secs(120)
    );

    // Numeric underscore separators are accepted in TOML integers
    std::fs::write(
        &manifest_a,
        "[package]\nname = \"pkg-a\"\nentry = \"main.mantle\"\n\n[test]\ntimeout = 1_200\n",
    )
    .unwrap();
    let ma_us = load_manifest(&manifest_a).expect("load pkg_a with timeout = 1_200");
    assert_eq!(ma_us.test.as_ref().unwrap().timeout_secs, Some(1200));
    assert_eq!(
        ma_us.try_to_test_compile_options().unwrap().test_timeout,
        Duration::from_secs(1200)
    );

    // 4. Workspace members resolve their own independent `[test].timeout`
    let ws_manifest = tmp.join("mantle.toml");
    std::fs::write(
        &ws_manifest,
        "[workspace]\nmembers = [\"pkg_a\", \"pkg_b\"]\n",
    )
    .unwrap();
    let ws = load_workspace(&ws_manifest).expect("load workspace");
    assert_eq!(ws.members.len(), 2);
    let m0 = load_manifest(&ws.members[0].manifest_path).unwrap();
    let m1 = load_manifest(&ws.members[1].manifest_path).unwrap();
    assert_eq!(
        m0.try_to_test_compile_options().unwrap().test_timeout,
        Duration::from_secs(1200)
    );
    assert_eq!(
        m1.try_to_test_compile_options().unwrap().test_timeout,
        Duration::from_secs(30)
    );

    // 5. Invalid `[test].timeout` values report `<path>:<line>:` errors
    for (label, raw_val, expected_substr) in [
        ("zero", "0", "must be greater than 0"),
        ("negative", "-5", "invalid [test].timeout"),
        ("quoted string", "\"30\"", "invalid [test].timeout"),
        ("unit suffix", "30s", "invalid [test].timeout"),
        ("float", "30.5", "invalid [test].timeout"),
        ("size suffix", "1K", "invalid [test].timeout"),
        ("overflow", "18446744073709551616", "overflows u64"),
        ("leading underscore", "_10", "invalid [test].timeout"),
        ("trailing underscore", "10_", "invalid [test].timeout"),
        ("double underscore", "1__0", "invalid [test].timeout"),
    ] {
        std::fs::write(
            &manifest_a,
            format!(
                "[package]\nname = \"pkg-a\"\nentry = \"main.mantle\"\n\n[test]\ntimeout = {raw_val}\n"
            ),
        )
        .unwrap();
        let err = load_manifest(&manifest_a)
            .expect_err(&format!("expected error for [test].timeout case '{label}'"));
        let expected_prefix = format!("{}:6:", manifest_a.display());
        assert!(
            err.contains(&expected_prefix) && err.contains(expected_substr),
            "case '{label}' produced unexpected error: {err}"
        );
    }

    let _ = std::fs::remove_dir_all(&tmp);
}
