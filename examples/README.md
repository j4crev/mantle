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

Demonstrates `extern symbol` linker addresses (`__text_start`, `__stack_bottom`, `__stack_top`), an `AtomicUsize` FIFO ring buffer, exhaustive `match` command dispatch, and headless unit testing.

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

## 8. `virtio_net/` (RISC-V `virt` — VirtIO-Net Driver + Bare-Metal ARP/IPv4/ICMP/UDP Stack)

Multi-file networking example implementing a VirtIO-MMIO v2 network driver (`VirtioNet` `mmio` block, RX/TX split virtqueues, `*volatile` used-ring polling, `fence()`) and a minimal `@packed` wire-format stack (Ethernet, ARP reply, IPv4, RFC 1071 checksum with `@test`s, ICMP echo/ping reply, and UDP echo on port `5555`):

```sh
mantle test examples/virtio_net
mantle size examples/virtio_net
mantle run  examples/virtio_net
```

To test live ARP, `ping`, and UDP echo (`nc -u <guest-ip> 5555`) against a host `tap0` interface on Linux:

```sh
mantle build examples/virtio_net
sudo ip tuntap add dev tap0 mode tap user "$USER"
sudo ip addr add 10.0.2.1/24 dev tap0 && sudo ip link set tap0 up
qemu-system-riscv64 -machine virt -bios none -nographic -serial stdio -monitor none \
  -global virtio-mmio.force-legacy=false \
  -netdev tap,id=net0,ifname=tap0,script=no,downscript=no \
  -device virtio-net-device,netdev=net0,bus=virtio-mmio-bus.0 \
  -kernel examples/virtio_net/.mantle/build/main.elf
```

## 9. `bootloader/` (RISC-V `virt` — 2-Stage M-Mode Bootloader → S-Mode Kernel)

Full two-stage bare-metal bootloader split into a Stage-1 M-mode bootloader ([`examples/bootloader/`](bootloader/README.md), `0x8000_0000`) and a separately compiled Stage-2 S-mode kernel payload ([`examples/bootloader/payload/`](bootloader/payload/mantle.toml), `0x8020_0000`, `privilege = "supervisor"`). Demonstrates non-clobbering `@entry(hartid, dtb)`, live big-endian FDT parsing, VirtIO-Blk + IEEE CRC-32 + ELF64 loading with linker-symbol self-overwrite protection (`__text_start..__stack_top`, `__dma_start..__dma_end`), VirtIO DMA quiescing, M-mode SBI trap handling (`mscratch`), PMP + `tlb_invalidate()` + pinned `mret` M→S handoff, and S-mode `critical` (`sstatus.SIE`) / `@irq` (`sret`) / pinned SBI `ecall` round-trips:

```sh
mantle test examples/bootloader
mantle size examples/bootloader
mantle run  examples/bootloader
mantle build examples/bootloader/payload
```

See [`examples/bootloader/README.md`](bootloader/README.md) for the live 2-stage VirtIO-Blk disk boot command.

## 10. `host_model_check.mantle` (Native Host Model Checking & Property Testing)

Demonstrates fast native host execution (`--host`) with zero QEMU overhead:
- Exhaustive bounded BFS state-space exploration of a 2-core capability & spinlock state machine verifying mutual exclusion, ownership conservation, and monotonic revocation across every reachable state.
- Deterministic PRNG differential property testing of [`core/ring.mantle`](../core/ring.mantle) (50,000 steps) and [`core/slab.mantle`](../core/slab.mantle) (20,000 steps) running natively in milliseconds.
- POSIX signal-based `@test(should_trap)` verification on checked arithmetic overflow.
- `@no_mangle` C-ABI step functions (`cap_model_init`, `cap_model_step`, `cap_model_check_invariants`) exportable as a relocatable host `.o` object file for external Rust, C, or Blood `pkg/verify` harnesses.

```sh
mantle test --host examples/host_model_check.mantle
mantle build --host --format obj examples/host_model_check.mantle -o cap_model.o
```
