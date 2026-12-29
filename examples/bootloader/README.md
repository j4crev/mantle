# 2-Stage RISC-V Bootloader (`M-mode` Stage-1 → `S-mode` Stage-2 Kernel)

End-to-end bare-metal bootloader example built in Mantle, cleanly split into two independent projects:

- **Stage-1 M-mode Bootloader** ([mantle.toml](mantle.toml), `0x8000_0000`, `1M` RAM + `512K` `[memory.dma]`):
  - Receives QEMU’s live `hartid` and Flattened Device Tree (`dtb`) directly via non-clobbering `@entry fn boot(hartid: usize, dtb: *const fdt.FdtHeader) -> !` (zero `@naked _start` assembly).
  - Parses QEMU’s live big-endian FDT ([src/fdt.mantle](src/fdt.mantle)) for machine model, RAM range, and CPU count.
  - Reads a 32-byte `BootImageHeader` + Stage-2 ELF64 off a VirtIO-MMIO v2 block device ([src/virtio_blk.mantle](src/virtio_blk.mantle)), verifies IEEE 802.3 CRC-32 ([src/crc32.mantle](src/crc32.mantle)), loads `PT_LOAD` segments with linker-symbol self-overwrite protection (`__text_start..__stack_top`, `__dma_start..__dma_end`, [src/elf.mantle](src/elf.mantle)), and quiesces VirtIO DMA (`status = 0`).
  - Installs a minimal M-mode SBI trap handler with a dedicated `mscratch` trap stack ([src/sbi.mantle](src/sbi.mantle)), opens PMP for S-mode, flushes caches + TLB (`dcache_clean`, `icache_invalidate`, `tlb_invalidate()`), and drops M-mode → S-mode via pinned `asm("mret", in("a0") hartid, in("a1") dtb_addr, options(noreturn))`.
- **Stage-2 S-mode Kernel Payload** ([payload/mantle.toml](payload/mantle.toml), `0x8020_0000`, `[target] privilege = "supervisor"`):
  - Runs its own non-clobbering `@entry fn kmain(hartid, dtb) -> !` in RISC-V Supervisor mode.
  - Verifies `.bss` zeroing, `hartid`, and live DTB magic `0xD00DFEED`.
  - Exercises S-mode `critical { ... }` (`sstatus.SIE`), S-mode `@irq` (`"interrupt"="supervisor"` / `sret`), `tlb_invalidate_addr(...)` (`sfence.vma`), and pinned `asm("ecall", ...)` SBI round-trips (`Base` spec version, custom `"MNTL"` echo, and `SRST` clean shutdown).

## Quick Commands

```sh
# 1. Run co-located unit tests (FDT parser, CRC-32, ELF64 overlap protection & .bss zeroing)
mantle test examples/bootloader

# 2. Inspect binary sections & .stack_sizes call tree for both stages
mantle size examples/bootloader
mantle size examples/bootloader/payload

# 3. Boot Stage-1 standalone in QEMU (no disk attached -> live FDT + M->S + SBI fallback demo)
mantle run examples/bootloader
```

## Full 2-Stage Live VirtIO Disk Boot in QEMU

Build both stages, pack the Stage-2 ELF64 with a CRC-32 `BootImageHeader` into a raw disk image, and boot Stage-1 against it:

```sh
mantle build examples/bootloader
mantle build examples/bootloader/payload

python3 -c '
import struct, zlib
elf = open("examples/bootloader/payload/.mantle/build/main.elf", "rb").read()
hdr = struct.pack("<IIIIIIII", 0x4C42544D, 1, len(elf), zlib.crc32(elf) & 0xFFFFFFFF, 0, 0, 0, 0)
disk = bytearray(max(65536, ((512 + len(elf) + 511) // 512) * 512))
disk[0:32] = hdr
disk[512:512 + len(elf)] = elf
open("/tmp/mantle_boot.img", "wb").write(disk)
'

qemu-system-riscv64 -machine virt -bios none -nographic -serial stdio -monitor none \
  -global virtio-mmio.force-legacy=false \
  -drive file=/tmp/mantle_boot.img,format=raw,id=hd0,if=none \
  -device virtio-blk-device,drive=hd0 \
  -kernel examples/bootloader/.mantle/build/main.elf
```
