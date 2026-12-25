// Flagship v1 Mantle program: QEMU riscv64 `virt` UART hello + clean exit.

mmio Uart0 at 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 {
        tx_empty: bit 5,
    },
}

mmio Power at 0x0010_0000 {
    finisher: wo u32 @ 0x00,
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
    uart_puts("hello from mantle\n");
    Power.finisher = 0x5555;
    loop {
        asm("wfi");
    }
}
