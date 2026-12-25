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
    assert!(ir.contains("csrs mstatus, $0"));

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
    assert!(cm4_ir.contains("@__stack_top = external global i8"));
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

@repr(C)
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
