# Mantle Examples

## `hello_uart.mantle`

Flagship bare-metal `riscv64` QEMU `virt` program:
- Declares `Uart0` (NS16550A @ `0x1000_0000`) and `Power` (SiFive test finisher @ `0x0010_0000`) with `mmio` blocks.
- Polls `Uart0.lsr.tx_empty` using `wait`, prints `"hello from mantle\n"`, writes `0x5555` to cleanly power off QEMU, and loops on `wfi`.

### Run & Inspect

```sh
# Fast frontend & static checks only
cargo run -- check examples/hello_uart.mantle

# Build ELF and inspect generated LLVM IR + auto-generated link.ld
cargo run -- build examples/hello_uart.mantle --emit-ll --emit-ld

# Boot directly in QEMU (prints "hello from mantle" and exits 0)
cargo run -- run examples/hello_uart.mantle

# Disassemble the linked RISC-V ELF
llvm-objdump-19 -d .mantle/build/hello_uart.elf
```
