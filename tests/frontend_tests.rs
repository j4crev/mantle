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
mmio Uart0 at 0x1000_0000 {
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
mmio Irq at 0x2000_0000 {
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
mmio Ctrl at 0x2000_0000 {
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
mmio Uart0 at 0x1000_0000 {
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
mmio Uart0 at 0x1000_0000 {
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
mmio Uart0 at 0x1000_0000 {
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
mmio Bad at 0x1000_0000 {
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
mmio Bad at 0x1000_0000 {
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
mmio Bad at 0x1000_0000 {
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
mmio Uart0 at 0x1000_0000 {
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
    asm("wfi" : : : "noreturn");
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
mmio Uart0 at 0x1000_0000 {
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
mmio Irq at 0x2000_0000 {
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
    assert!(ir.contains("define dso_local void @timer_isr() #4 align 4"));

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
    assert!(generated.contains("mmio UART0 at 0x4000C000"));
    assert!(generated.contains("mmio UART1 at 0x4000D000"));
    assert!(generated.contains("icr: w1c u32 @ 0x44"));
    assert!(generated.contains("mode: bits 6..=7,"));

    // Feed generated Mantle code plus a caller directly into check_source!
    let full = format!(
        "{generated}\nfn test_svd() {{\n    wait !UART0.fr.txff;\n    UART0.dr = 65;\n    UART1.icr.txic = true;\n}}\n"
    );
    check_ok(&full);
}
