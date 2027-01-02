---
name: mantle
description: Write, build, debug, and test direct-to-hardware software in the Mantle programming language (`.mantle`)—from MCU firmware and multi-core SoCs to microkernels, cloud unikernels (`x86_64-pvh`), VirtIO/hardware drivers, and DPDK-style I/O engines across RISC-V, AArch64, ARM Cortex-M, and x86_64, with static MMIO, effect, SMP, and `.stack_sizes` stack-depth safety.
---

# Writing Direct-to-Hardware Software in Mantle

Use this skill when authoring, porting, debugging, or verifying bare-metal firmware, microkernels, cloud unikernels, drivers, or low-level I/O engines in **Mantle** (`.mantle`).

## 1. Fast Edit → Boot Loop

```sh
mantle new   <name> [--board <name>]      # scaffold a new Mantle project (or `mantle init` in `.`)
mantle check <target> [--host]            # millisecond lex/parse/type/MMIO/wait/effect/recursion check
mantle build <target> --emit-ll --emit-ld # compile, link, audit ELF + .stack_sizes, print IR & link.ld
mantle build <target> --format bin        # emit flat binary (.bin) or Intel HEX (--format hex)
mantle build --host --format obj <target> -o out.o # emit PIC relocatable host `.o` for C/Rust/Blood harnesses
mantle run   <target>                     # build + boot in QEMU (or custom target.runner)
mantle test  <target> [--filter <substr>] [--timeout <secs>] # build + run @test / @test(should_trap) in QEMU (default 30s)
mantle test  --host <target> [--filter <substr>] [--timeout <secs>] # run pure-logic @test / @test(should_trap) on host CPU
mantle size  <target> [--json]            # Flash/RAM section totals & .stack_sizes call tree (or JSON)
mantle disasm <target>                    # build + disassemble ELF via llvm-objdump / objdump
mantle clean [target]                     # remove `.mantle/` build artifacts
mantle svd   <chip.svd> -o regs.mantle    # generate `mmio` blocks, field `enum`s, & `IRQ_*` constants
```

`<target>` may be a `.mantle` file, a project or `[workspace]` directory containing `mantle.toml`, a `mantle.toml` path, or omitted (auto-loads `./mantle.toml`).

Options: `--board riscv64-qemu-virt|riscv64-qemu-virt-fp|riscv32-esp32c3|aarch64-qemu-virt|arm-cortex-m0+|arm-cortex-m4|arm-cortex-m4f|arm-cortex-m4-qemu|arm-cortex-m33|x86_64-freestanding|x86_64-pvh`, `--host` (native host CPU for `test`, `build --format obj`, `check`), `--privilege machine|supervisor|el1|el2`, `--opt 0|2|z` (default `2`), `--format elf|bin|hex|obj` (default `elf`; `obj` with `--host`), `--json`, `--linker-script <path>`, `--link-obj <path>` (repeatable), `--filter <substr>`, `--timeout <secs>` (for `test`, default `30`, overrides `[test].timeout`), `--workspace` (run across enclosing `[workspace]`), `-p`/`--member <name-or-path>` (select workspace member(s), repeatable), `-j`/`--jobs <N>` (parallel workspace worker threads), `-o <path>`.

## 2. Core Mantle Patterns

### Minimal Bootable Skeleton (`riscv64-qemu-virt`)
```rust
mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}

mmio Power @ 0x0010_0000 {
    finisher: wo u32 @ 0x00,
}

fn uart_putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

@entry
fn kmain() -> ! {
    uart_putc('!');
    Power.finisher = 0x5555; // clean QEMU exit 0
    loop {
        cpu_wait();          // emits `wfi` (RISC-V/ARM/AArch64) or `hlt` (x86_64)
    }
}
```

For SoC bootloaders or kernels needing firmware boot arguments, non-naked `@entry` preserves incoming ABI registers (`a0..a3` on RISC-V, `x0..x3` on AArch64, PVH `%ebx->%rdi` on `x86_64-pvh`) and pinned `asm` binds exact ABI registers:

```rust
@entry
fn boot(hartid: usize, dtb: *const u8) -> ! {
    tlb_invalidate();
    asm("mret", in("a0") hartid, in("a1") dtb as usize, options(noreturn));
}
```

### Multi-File Layout (`mantle.toml` + `import`)
```toml
[package]
name = "kernel"
entry = "src/main.mantle"

[target]
board = "riscv64-qemu-virt"
opt = "2"

[memory]
ram = { origin = 0x8000_0000, length = "128M" }
stack = "64K"

[dependencies]
# core = { path = "../core" }                                # local path package
# drv  = { git = "https://example.com/drv.git", rev = ".." } # pinned git commit (generates mantle.lock)

# Optional per-package `[test]` override (scoped strictly to `mantle test`; isolated in `.mantle/build/test/`):
# [test]
# entry = "tests/tests.mantle"
# board = "x86_64-pvh"       # changing board resets base BoardProfile and clears base linker_script/extra_objects
# ram = { origin = 0x0010_0000, length = "64M" }
# stack = "64K"
# timeout = 60               # runner timeout in seconds (default: 30; overridden by CLI `--timeout`)
# [test.dependencies]
# testkit = { path = "../testkit" }
```

For multi-package repositories, a root `mantle.toml` can declare `[workspace]` (`members = ["abi", "kernel", "user/*"]`, optional `exclude = [...]`). `mantle check`, `build`, `test`, `size [--json]`, and `clean` then run across workspace members in parallel (`-j <N>`, `--workspace`, `-p <member>`), emitting deterministic member-ordered output, `{ "members": [...] }` JSON for `size --json`, and cleanly skipping no-test packages during `mantle test`.

```rust
// src/main.mantle — paths are explicit and relative to the importing file
import uart from "drivers/uart.mantle"; // namespaced: access `pub` items via uart.puts(...), uart.Mode::Fast
import "arch/riscv64/trap.mantle";      // flat import: brings `pub` items into scope
// Mark cross-module APIs and public struct fields with `pub` (module-private by default; `E0085`).
```

### Reusable `mmio` Types & Register Arrays
```rust
mmio Uart {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 { tx_empty: bit 5 },
}
const Uart0: Uart = Uart @ 0x1000_0000; // compile-time instance (also works at runtime: `Uart @ bar`)

fn putc(u: Uart, c: u8) { wait u.lsr.tx_empty; u.thr = c; }

mmio Plic @ 0x0C00_0000 {
    priority: rw [u32; 1024] @ 0x0000,               // bounds-checked (`@llvm.trap()` if dynamic >= 1024)
    ch_ctrl:  rw [u32; 8]    @ 0x3000 stride 0x14 { enable: bit 0 },
}
```

### Bounded `wait`, `@irq` Handlers, Atomics, & `critical { ... }`
```rust
static TICKS: AtomicU64 = 0;         // built-in atomic (no `mut`, no `::new`)
static READY: AtomicBool = false;
static mut RING: [u8; 64] = [0; 64]; // shared with @irq -> main must use `critical`

@irq
fn timer_isr() {
    let _ = TICKS.add(1);            // atomicrmw add (returns previous value)
    RING[0] = 42;                    // single owning @irq needs no `critical`
    READY.store(true);               // release store
}

fn poll_ready() -> u8 {
    wait READY.load();               // acquire load (volatile for `wait`!)
    critical {                       // saves/disables/restores IRQ mask (even on early return!)
        return RING[0];
    }
}
```

### Statics, Pointers, Sub-Slicing, `match`, & Named `asm`
```rust
static LUT: [u8; 4] = ['0', '1', '2', '3'];       // .rodata
static mut BUF: [u8; 64] = [0; 64];               // .bss (zeroinitializer)

@packed
@big_endian
struct Header { kind: u8, len: u16 }

@transparent
struct PhysAddr { raw: usize }

@linear
@transparent
pub struct PhysFrame { paddr: usize } // move-only must-consume-once handle (zero drop glue; E0701-E0707)
impl PhysFrame {
    pub fn paddr(&self) -> usize { return self.paddr; }
    pub fn free(self) { let PhysFrame { paddr: _ } = self; } // destructuring respects `pub` (E0085)
}

enum Mode: u8 { Off, Active = 3 }
pub enum ErrorCode: i32 { Ok = 0, InvalidOp = -1, InvalidArg = -2 } // signed negative discriminants on signed backing types
pub const OP_NOP: u16 = 0x0000;

fn demo(h: *Header, n: usize, op: u16) -> u8 {
    h.len += 2;                                   // auto-deref on *Struct
    let slice: []const u8 = BUF[0..n];            // dynamic bounds trap via @llvm.trap()
    let mut hart: u64 = 0;
    asm("csrr {h}, mhartid", h = out(reg) hart);  // out(reg) defaults to early-clobber =&r
    let tag: u8 = match op { OP_NOP => 0, _ => 1 }; // bare & `ns.CONST` integer const patterns + `LO..=HI`
    return tag + match Mode::Active {
        Mode::Off => 0,
        Mode::Active => slice[0],
    };
}
```

### Layout, Tagged Enums, Minimal Generics, `impl`, `@bitfield`, `defer`, Intrinsics, & FFI
```rust
const N: usize = 4 * 2;
type Byte = u8;

pub struct Ring<T, const CAP: usize> {
    buf: [MaybeUninit<T>; CAP],
    head: usize,
}
impl<T, const CAP: usize> Ring<T, CAP> {
    pub const fn new() -> Self {
        static_assert(CAP > 0 && (CAP & (CAP - 1)) == 0);
        return Ring { buf: [MaybeUninit::uninit(); CAP], head: 0 };
    }
}
pub enum Option<T> { None, Some(T) }
pub enum Result<T, E> { Ok(T), Err(E) } // postfix `?` unwraps Ok/Some or early-returns Err/None (runs `defer` & restores `critical`)

@align(64)
struct Line { tag: u32, buf: [Byte; N] }
static_assert(size_of(Line) == 64 && offset_of(Line, buf) == 4);

@bitfield(u32)
struct DmaCtrl { valid: bit 0, prio: bits 4..=7, len: bits 16..=31 }

enum Rx { Empty, Byte(u8) }
impl Line { fn tag(&self) -> u32 { return self.tag; } }

extern "C" fn c_crc32(ptr: *const u8, len: usize) -> u32;

fn work(d: *volatile DmaCtrl, ev: Rx) -> u32 {
    defer dsb();                                  // runs in LIFO order on every exit path
    let mut sum: u32 = 0;
    for i in 0..=3 { sum +%= rotl(i as u32, 1); } // range for + bit intrinsics
    let v: u32 = if d.valid { bswap(d.len) } else { 0 };
    return sum + v + match ev { Rx::Empty => 0, Rx::Byte(b) => b as u32 };
}
```

## 3. Common Pitfalls (C & Rust Muscle Memory)

Avoid these frequent first-try errors:

- **No `mod foo;` or `mod.mantle`:** Mantle uses explicit relative file paths (`import "drivers/uart.mantle";`). Directories are plain folders with no implicit submodule magic.
- **No reading `wo` registers or updating `wo` bitfields (`E0102` / `E0103`):** Write the full register value to a `wo` register; bitfield assignment requires RMW, which is illegal on `wo` hardware.
- **`w1c` writes do NOT read-modify-write:** Writing `Irq.status.tx_done = true;` on a `w1c` register emits a direct volatile store of `1 << bit` so other latched interrupt bits aren't accidentally cleared.
- **No `wait` on plain locals (`E0201`):** `wait <cond>;` statically requires `<cond>` to read an `mmio` register, an atomic, or a `*volatile`/`[]volatile` DMA pointer/slice (directly or via a helper function). Use `while` for ordinary non-hardware loops.
- **DMA & linker symbols:** Use `*volatile T` / `*const volatile T` / `[]volatile T` (e.g. `(addr as *volatile u8)[0..64]`) for DMA descriptor rings and hardware buffers (never silently drops `volatile`). Use `extern symbol __bss_start;` (evaluates directly to `usize`, cannot be dereferenced or mutated — `E0119`) for linker-script addresses, and reserve `extern static` for actual external C/assembly data variables.
- **IRQ-shared `static mut` race checking (`E0601` / `E0603` / `E0604`):** Any `static mut` shared between `Main` and `@irq` (or between two distinct `@irq` handlers) must be guarded with `critical { ... }`, converted to an atomic (`AtomicBool`/`AtomicU8`–`AtomicU64`/`AtomicUsize` with `.load([order])`, `.store(v[, order])`, `.swap(v[, order])`, `.cas(e, n[, succ[, fail]])`, `.add`/`.sub`/`.or`/`.and` using optional `Order::Relaxed|Acquire|Release|AcqRel|SeqCst`, plus `cpu_relax()` for spin loops, `cpu_wait()` for `wfi`/`hlt`, `tlb_invalidate()`/`tlb_invalidate_addr(vaddr)` for TLB flushes, and `dcache_clean`/`dcache_invalidate`/`dcache_clean_invalidate`/`icache_invalidate` for DMA/JIT caches), or opted out with `@allow(irq_race)`. Never put unbounded `wait` inside `critical` (`E0603`) or let `&mut SHARED` escape `critical` (`E0604`). On 32-bit `arm-cortex-m4`, `AtomicU64` is rejected (`E0605`).
- **Method receivers (`&self` vs `&mut self`):** `&self` methods work on both addressable places and temporary rvalues (e.g. `rr.find("x").as_u64()`, auto-materialized into an immutable temporary slot), while `&mut self` still requires an addressable mutable place (`E0061`), and volatile places/pointers still reject non-volatile `&self`/`&mut self` (`E0073`).
- **No `&mmio` (`E0114`) or returning `&local`/`local[..]` (`E0501`):** Raw pointers cannot alias MMIO registers, and stack references cannot be returned directly.
- **Exhaustive `match` (`E0091` / `E0092`):** Every enum variant (or `_`) must be covered; duplicate/unreachable arms are compile errors. Integer `match` arms accept bare `CONST` and `ns.CONST` integer constants (standalone and in `LO..=HI` ranges), rejecting non-const/non-integer/out-of-range patterns (`E0093` / `E0041`). Negative enum discriminants require an explicit signed backing type (`i8`–`i64`/`isize`, `E0041` on unsigned/default backing types; `E0036` on duplicate discriminants).
- **Named & pinned `asm(...)` syntax:** Use `asm("la sp, __stack_top; tail kmain", options(noreturn));`, `asm("csrr {v}, mstatus", v = out(reg) val);`, and pinned ABI registers `asm("mret", in("a0") hartid, in("a1") dtb, options(noreturn));` / `in("a7")`/`lateout("a0")`/`inout("a1")` (no `: : :` GCC colons; `E0310` rejects pinned register conflicts).
- **No non-`asm` code or `asm` operands inside `@naked` (`E0301`):** `@naked` functions may only contain operand-free `asm(...)` statements; put setup/logic in `kmain` and `tail kmain` from `_start`.
- **`@entry` signature (`E0302`) & turnkey startup:** Must return `-> !` and accept `0..=4` single-register scalar/pointer/`@transparent` boot parameters (or zero parameters when combined with `@naked`). Write `@entry fn kmain() -> !` or `@entry fn boot(hartid: usize, dtb: *const u8) -> !` to let Mantle automatically emit `__mantle_reset` (sets `sp`, copies `.data` on Flash targets, zeroes `.bss`, preserves incoming boot ABI registers `a0..a3`/`x0..x3`/PVH `%ebx->%rdi`/`rdi..rcx`/`r0..r3` when parameters are declared, and jumps to `kmain`)—or combine `@entry @naked` for manual assembly boot. Set `[target] privilege = "supervisor"` (RISC-V `sstatus`/`sret`) or `"el2"` (AArch64 `CPTR_EL2`/`VBAR_EL2`/`tlbi alle2`) when targeting S-mode kernels or EL2 bootloaders/hypervisors. On Cortex-M (`arm-cortex-m4`, `arm-cortex-m4-qemu`), Mantle also generates `.vectors` at Flash origin from `@irq(vector = "systick" | "irq0" | N, priority = P)` (`E0306` rejects slots 0–1; `E0307` rejects duplicates).
- **No implicit integer casts (`E0073`) & checked arithmetic/indexing/shifts:** `u8`, `u16`, `u32`, `u64`, `usize`, and signed types never implicitly widen or narrow (use explicit `as`). Standard `+`, `-`, `*`, `/`, `%`, `<<`, `>>`, and array/slice indexing (`arr[i]`, `s[i]`, `s[lo..hi]`) trap via `@llvm.trap()` on overflow, divide-by-zero, out-of-range shifts (`E0503` for constants), or out-of-bounds indices (`E0502` for constants); raw pointer indexing (`ptr[i]`) remains unchecked. Use `+%`/`-%`/`*%` (`+%=`/`-%=`/`*%=`) for intentional wrap-around (like timer deltas) and `+|`/`-|`/`*|` (`+|=`/`-|=`/`*|=`) for saturating math.
- **Effect-typed function pointers & `@task(stack = ...)`:** Function pointers carry effects (`@irq_safe fn(u32)`, `@no_fp fn(u32)`, `@no_alloc fn(u32)`, `@stack(512) fn(u32)`, `extern "C" fn(...)`) and support sound widening (`@irq_safe` → `@no_fp` → plain `fn`). Indirect calls (`cb(x)`, `ops.read(x)`, `table[i](x)`) default to sound closed-world address-taken target sets across `.stack_sizes`, `E0401`, `E0601`, and `E0201`; opt-in `@stack(N)` caps are verified post-link. Mark independent scheduler tasks with `@task(stack = "8K") fn worker() -> !` to audit each task root against its own stack budget.
- **Effect propagation (`E0303`) & user-defined static effects (`E0710`–`E0714`):** `@irq_safe` implies `@no_fp` + `@no_alloc`. An `@irq_safe` caller can only call `@irq_safe` callees; a `@no_fp` caller can only call `@no_fp` callees; a `@no_alloc` caller (and `@irq`/`@irq_safe`) cannot call any `@alloc` function directly or transitively. For domain-specific invariants (locks, non-blocking sections, Ring 0/EL1 privileges), use zero-cost `@effect(tag, ...)` / `@forbid(tag, ...)` (exclusion, transitive) and `@requires(tag, ...)` / `@provides(tag, ...)` (context propagation + auditable discharge on functions or lexical `@provides(sched_lock) @forbid(blocking) { ... }` blocks). Built-in names (`irq_safe`/`no_fp`/`no_alloc`/`alloc`) are reserved (`E0710`), root functions (`@entry`/`@irq`/`@task`/`@test`) use `@provides(...)` rather than `@requires(...)` (`E0711`), monomorphized generics infer `@requires(...)` per concrete instantiation, and function pointers support covariant `@forbid(...)` and contravariant `@requires(...)` (`E0712`–`E0714`).
- **SMP mode (`[target] smp = true`) & `@per_core`:** Under `smp = true`, `critical { ... }` only guards `@per_core` statics (emitted in `.percpu`, with `__percpu_start`/`__percpu_end`), not global shared `static mut`s (`E0601`). Use `[memory.<name>]` in `mantle.toml` for custom declarative regions (e.g. DMA/TCM pools with automatic `__<name>_start`/`__<name>_end` symbols and `mantle size` accounting).
- **Recursion rejected by default (`E0401`):** Direct and mutual recursion fail the static stack-bound check unless opted out with `@allow(recursion)` or bounded `@allow(recursion; max_depth = N)`. Multiple `@allow(...)` attributes can be stacked on one function.
- **Stack budget failures (preemptive):** Large stack arrays (e.g. `[u8; 4096]`) count directly against `[memory].stack` via LLVM's `.stack_sizes` section, and `@irq` handlers are added **preemptively** on top of `main` (`main_worst + sum over distinct @irq(priority = N) levels of max(hw_frame + irq_worst)`, including `36 B` hardware exception stacking on `arm-cortex-m4`). Either reduce frame sizes or raise `stack = "..."` in `mantle.toml`.
- **Hardware FP (`E0304`) & 32-bit 64-bit div (`E0608`):** `f32`/`f64` require a hardware-FPU board (`riscv64-qemu-virt-fp`, `aarch64-qemu-virt`, or `arm-cortex-m4f` for `f32` only) and are forbidden inside `@no_fp`/`@irq`/`@irq_safe` (`E0304`). On 32-bit targets, `u64`/`i64` `/` and `%` are rejected (`E0608`) to avoid hidden `__aeabi_uldivmod` libcalls.
- **Warnings (`W0001`/`W0002`/`W0003`):** Prefix intentionally unused local variables with `_` to silence `W0001`; avoid `|=`/`&=` on `w1c` MMIO registers (`W0002`)—assign a bitmask with `=` or write the specific bitfield; `W0003` flags `extern symbol` names that aren't in Mantle's auto-generated `link.ld` (pass `--linker-script` or `--link-obj` if defined externally).
- **Encapsulated `static` constructors (`const fn`):** Cross-module `pub` privacy (`E0085`) prevents constructing a struct with private fields via struct literal outside its defining module. Expose `pub const fn new(...) -> Self` (like `SpinLock::new`, `Ring::new`, `RamDisk::zeroed`) so callers can initialize `static` / `static mut` directly at compile time with zero runtime startup code.
- **Move-only `@linear` handles (`E0701`–`E0707`):** Annotate resource handles (`PhysFrame`, `SpinLockGuard<T>`, `DmaBuf`, `CapToken`) with `@linear` on `struct`/`enum` declarations (combinable with `@transparent` and generics; `Option<T>`/`Result<T, E>` inherit linearity automatically). Values are move-only and must be consumed exactly once on every exit path (`return`, `?`, `break`, `continue`, block exit) via by-value call/method, `return`, `defer g.unlock();` (allows `&g`/`&mut g` borrows until LIFO exit), `match`, or `let Struct { ... } = val;` destructuring (respecting `pub` field privacy `E0085`). Linear types are forbidden in `static`, `extern "C"` FFI, `MaybeUninit`, `[T; N]`, `as`, `==`/`!=`, and `asm` (`E0702`).
- **Zero-bloat `core/` package:** Add `core = { path = "../core" }` under `[dependencies]` to reuse auditable `Option<T>`, `Result<T, E>`, `Ring<T, N>`, `Slab<T, N>` (`@alloc`), `Arena` (`@alloc`), `SpinLock<T>` / `IrqSpinLock<T>`, `PhysAddr` / `VirtAddr` / `UserPtr<T>`, `BufWriter<N>`, and `VirtioMmio` / `VirtQueue<N>` building blocks (`mantle test core`). See `examples/virtio_unikernel/`, `examples/virtio_net/`, and `examples/bootloader/` for full multi-file references.
- **Debugging, testing, host verification & formatting:** Run `mantle size <target> [--json]` for Flash/RAM section totals and a call-graph `.stack_sizes` tree (or CI JSON), `mantle disasm <target>` for annotated disassembly, `mantle test <target> [--filter <substr>] [--timeout <secs>]` to run `@test` and `@test(should_trap)` functions headlessly in QEMU (default `30s` timeout, or `[test].timeout`), `mantle test --host <target> [--filter <substr>] [--timeout <secs>]` to run pure-logic `@test`/`@test(should_trap)` and bounded model-checking suites natively on the host CPU with POSIX signal recovery (rejecting `mmio`/inline `asm`/`@naked`/`@irq` with `E0801`), `mantle build --host --format obj <target> -o out.o` to emit a PIC relocatable host `.o` for external C/Rust/Blood harnesses, `mantle fmt [--check] <paths...>` to format `.mantle` source files, `mantle lsp` for editor diagnostics/completion/hover/go-to-def/symbols/references/inlay-hints (auto-detects `mantle.toml`), `mantle build -g <target>` for DWARF debug info, `mantle run --gdb <target>` to pause QEMU for GDB on `tcp::1234`, and `mantle build <target> --emit-ll --emit-ld` to inspect LLVM IR and `link.ld`.
