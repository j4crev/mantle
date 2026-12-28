# Mantle Examples

## 1. `hello_uart.mantle` (RISC-V `virt` — Manual `@naked` Boot)

Flagship minimal bare-metal `riscv64` QEMU `virt` program:
- Declares `Uart0` (NS16550A @ `0x1000_0000`) and `Power` (SiFive test finisher @ `0x0010_0000`) with `mmio` blocks.
- Uses an explicit `@entry @naked fn _start() -> !` trampoline and polls `Uart0.lsr.tx_empty` with `wait`.

```sh
mantle run  examples/hello_uart.mantle
mantle size examples/hello_uart.mantle
```

## 2. `timer_scheduler.mantle` (RISC-V `virt` — Turnkey Timer-IRQ Cooperative Scheduler)

Demonstrates turnkey non-naked `@entry fn kmain() -> !` startup, reusable `mmio Uart` handles (`const Uart0: Uart = Uart @ 0x1000_0000;`), CLINT machine timer `@irq(priority = 1)`, `AtomicU64` + `critical { ... }` shared-state safety, wrapping timer deltas (`-%`), exhaustive `match`, and co-located `@test` unit tests.

```sh
mantle run  examples/timer_scheduler.mantle
mantle test examples/timer_scheduler.mantle
mantle size examples/timer_scheduler.mantle
```

## 3. `uart_shell.mantle` (RISC-V `virt` — Ring-Buffer UART Shell & Linker Symbols)

Demonstrates `extern static` linker symbols (`__text_start`, `__stack_bottom`, `__stack_top`), an `AtomicUsize` FIFO ring buffer, exhaustive `match` command dispatch, and headless unit testing.

```sh
mantle run  examples/uart_shell.mantle
mantle test examples/uart_shell.mantle
```

## 4. `cortex_m4_blinky.mantle` (ARM Cortex-M4 — Turnkey Flash & Vector Table)

Demonstrates zero-assembly Flash boot on `arm-cortex-m4` (`0x0800_0000`) and `arm-cortex-m4-qemu` (`0x0000_0000`), declarative `.vectors` via `@irq(vector = "systick", priority = 1)` and `@irq(vector = "irq0", priority = 2)`, `AtomicU32`, `*volatile` DMA packet polling, and preemptive `.stack_sizes` verification (including 36 B Cortex-M4 hardware frames).

```sh
mantle build examples/cortex_m4_blinky.mantle --board arm-cortex-m4 --format hex
mantle size  examples/cortex_m4_blinky.mantle --board arm-cortex-m4
```

## 5. `aarch64_uart.mantle` (AArch64 `virt` — Turnkey PL011 UART Boot)

Demonstrates turnkey AArch64 startup (`__mantle_reset` with `adrp`/`mov sp`/`.bss` zeroing), `extern symbol __stack_top`, and PL011 UART polling.

```sh
mantle build examples/aarch64_uart.mantle --board aarch64-qemu-virt
mantle size  examples/aarch64_uart.mantle --board aarch64-qemu-virt
```

## 6. `hello_unikernel.mantle` (`x86_64-pvh` — Firecracker / QEMU PVH Cloud Unikernel)

Demonstrates Mantle's turnkey `x86_64-pvh` unikernel boot profile: auto-generated `XEN_ELFNOTE_PHYS32_ENTRY` (`.note.Xen`), 32→64-bit long-mode trampoline with identity-mapped 2 MiB pages, 256-entry IDT + 160-byte GPR-save `iretq` trampoline (`@irq(vector = 32)`), COM1 `0x3F8` serial output, and `isa-debug-exit` clean shutdown—zero BIOS, GRUB, or ISO required.

```sh
mantle build examples/hello_unikernel.mantle --board x86_64-pvh
mantle size  examples/hello_unikernel.mantle --board x86_64-pvh
mantle run   examples/hello_unikernel.mantle --board x86_64-pvh
```

## 7. `virtio_unikernel/` (RISC-V `virt` — Live VirtIO-Block + Multi-Task Unikernel on `core/`)

Full multi-file unikernel built on [`core/`](../core/mantle.toml) (`[dependencies]`, `[target] smp = true`, `[memory.dma]`, `@per_core`, `@task(stack = "4K")`, effect-typed `BlockDevOps` vtables, `@irq_safe fn()` hook table, `UserPtr<T>`, `Ring`/`Slab`/`Arena`/`SpinLock`, and a real VirtIO-MMIO v2 block driver with 3-descriptor chained DMA):

```sh
mantle test examples/virtio_unikernel
mantle size examples/virtio_unikernel
mantle run  examples/virtio_unikernel
```

Or boot against a real QEMU virtual disk:

```sh
dd if=/dev/zero of=/tmp/disk.img bs=512 count=128
qemu-system-riscv64 -machine virt -bios none -nographic -serial stdio -monitor none \
  -global virtio-mmio.force-legacy=false \
  -drive file=/tmp/disk.img,format=raw,id=hd0,if=none \
  -device virtio-blk-device,drive=hd0 \
  -kernel examples/virtio_unikernel/.mantle/build/main.elf
```
