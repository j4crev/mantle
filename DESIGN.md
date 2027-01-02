# Mantle Language Design (`DESIGN.md`)

**Mantle** is a bare-metal systems programming language built from scratch in Rust. It targets direct-to-hardware software—from single-core MCU firmware to multi-core SoCs, microkernels, cloud unikernels, DPDK-style I/O engines, and hardware control planes—where C is too footgun-prone and full borrow-checked or runtime-heavy toolchains add unnecessary friction.

---

## 1. Core Thesis & Non-Goals

Mantle is designed around four pillars:

1. **Static bare-metal safety (without a borrow checker)**
   - **Compile-time effect tracking:** Built-in `@no_fp`, `@irq_safe`, `@no_alloc`/`@alloc`, `@naked`, plus zero-cost user-defined static call-graph effects (`@effect`, `@forbid`, `@requires`, `@provides`, scoped `@provides(...) @forbid(...) { ... }` blocks, generic inference, and effect-typed function pointers; `E0710`–`E0714`).
   - **Static call-graph stack-depth bounds:** detect unbounded recursion and bound worst-case stack usage against the declared stack size.
   - **Zero hidden runtime calls:** no implicit `memcpy`/`memset`/`memmove`, no soft-float libcalls, no hidden panic/unwinding runtime.
   - **Strict MMIO & volatile semantics:** register width, alignment, access modes (`ro`/`wo`/`rw`/`w1c`), and volatile polling (`wait`) enforced statically.
   - **Zero-cost `@linear` move-only handles:** compile-time must-consume-once verification (`E0701`–`E0707`) for bare-metal resource handles (`PhysFrame`, `SpinLockGuard<T>`, `DmaBuf`, `CapToken`) with `defer` integration and zero borrow checker, lifetime annotations, or runtime drop glue.

2. **Hardware-first & ruthlessly simple**
   - Clean, minimal Rust/Zig-inspired syntax.
   - First-class `mmio` register & bitfield blocks.
   - First-class `wait <cond>;` polling statement for hardware status bits.
   - Declarative memory layout with automatic linker script generation for common targets (with an explicit escape hatch for custom `.ld` scripts).

3. **Zero-boilerplate DX & fast edit → boot loop**
   - Single tool: `mantle check`, `mantle build`, `mantle run` (boots directly in QEMU with UART streamed to the terminal and clean exit).
   - Fast pure-Rust compiler: zero-copy lexer, arena-indexed AST/HIR/MIR, textual LLVM IR (`.ll`) → `clang` + `ld.lld` (zero C++ `libLLVM` bindings), `-O2`/`-Oz` optimization, sub-second iteration.

4. **Purpose-driven minimalism**
   - Every feature added to Mantle must have a distinct, concrete purpose that moves the language toward its target domains (firmware, microkernels, unikernels, I/O engines, and hardware control planes) while preserving static auditability, zero hidden runtime calls, and a fast zero-dependency compiler.
   - Prefer small, composable, zero-cost building blocks (e.g. monomorphized containers, `@transparent` wrappers, `pub` encapsulation) over redundant compiler magic or overlapping syntax.

### Deliberate Non-Goals
- No borrow checker, lifetime annotations, or async/await runtime.
- No implicit heap allocator, standard C library, or runtime startup bloat.
- No C++ `libLLVM` FFI dependency in the compiler.
- No trait solver or macro system (keep type-checking, monomorphization, and diagnostics simple, fast, and predictable; v1 also kept generics out while solidifying the core).

---

## 2. Flagship v1 Program

Target: QEMU `riscv64` `virt` machine (`-bios none`, RAM starting at `0x8000_0000`, NS16550A UART at `0x1000_0000`, SiFive test finisher at `0x0010_0000`).

```rust
// examples/hello_uart.mantle

mmio Uart0 @ 0x1000_0000 {
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 {
        tx_empty: bit 5,
    },
}

mmio Power @ 0x0010_0000 {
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
    asm("la sp, __stack_top; tail kmain", options(noreturn));
}

fn kmain() -> ! {
    uart_puts("hello from mantle\n");
    Power.finisher = 0x5555;
    loop {
        cpu_wait();
    }
}
```

Running it requires zero hand-written linker scripts or QEMU flags:

```bash
mantle run examples/hello_uart.mantle
# -> prints "hello from mantle" and exits with code 0
```

---

## 3. Language Specification (v1 Core)

Source files use the `.mantle` extension.

### 3.1 Primitive & Compound Types
| Category | Types | Notes |
|---|---|---|
| Unsigned ints | `u8`, `u16`, `u32`, `u64`, `usize` | Fixed width; `+`/`-`/`*`/`/`/`%`/`<<`/`>>` trap via `@llvm.trap()` on overflow/div-by-zero/OOB shift; explicit `+%`/`-%`/`*%` wrap and `+|`/`-|`/`*|` saturate |
| Signed ints | `i8`, `i16`, `i32`, `i64`, `isize` | Explicit `as` casts only (no implicit widening/narrowing); 64-bit div/rem rejected on 32-bit targets (`E0608`) |
| Hardware floats | `f32`, `f64` | Optional; enabled only on hardware-FPU board profiles (`riscv64-qemu-virt-fp`, `aarch64-qemu-virt`, `arm-cortex-m4f` for `f32`) and forbidden inside `@no_fp`/`@irq`/`@irq_safe` (`E0304`) |
| Core scalars | `bool`, `()`, `!` | `!` is the diverging (never) type |
| Slices | `[]const T`, `[]T`, `[]volatile T`, `[]const volatile T` | Fat pointer `{ ptr, len: usize }`; bounds-checked indexing/sub-slicing (`@llvm.trap()`) |
| Arrays | `[T; N]` | Compile-time constant expression length `N >= 1`; bounds-checked indexing, zero-`memset` repeat loops |
| Pointers | `*const T`, `*T`, `*volatile T`, `*const volatile T` | Raw typed pointers; volatile pointers preserve `volatile` across `&p.field` and satisfy `wait` |
| Aggregates & Aliases | `struct`, `impl`, `@linear`, `@packed`, `@align(N)`, `@transparent`, `@big_endian`/`@little_endian`, `@bitfield(T)`, `enum`, `type` | C declaration-order structs by default; supports move-only `@linear` handles (with `let Struct { ... }` destructuring and `defer` consumption), unit unsigned/signed integer-backed enums (including negative discriminants on signed backing types), lightweight tagged enums (`{ tag, payload }`), inherent `impl` methods (with immutable temporary materialization for `&self` on rvalues, while `&mut self` requires a mutable place), hidden-`sret`/NRVO in-place lowering for large aggregate returns, zero-cost `@transparent` wrappers, auto-byte-swapped `@big_endian`/`@little_endian` wire structs, in-memory `@bitfield(T)` structs, `size_of`/`align_of`/`offset_of`/`static_assert`, and `type` aliases |

Floating-point types (`f32`/`f64`) require a hardware FPU target profile and are rejected inside `@no_fp` / `@irq` / `@irq_safe` functions (`E0304`) so Mantle never links software-float helpers.

### 3.2 First-Class `mmio` Blocks

Hardware peripheral registers are declared with base address, access mode, exact bus width, byte offset, and optional named bitfields:

```rust
mmio Uart0 @ 0x1000_0000 {
    rbr: ro u8 @ 0x00,
    thr: wo u8 @ 0x00,
    lsr: ro u8 @ 0x05 {
        data_ready: bit 0,
        tx_empty:   bit 5,
    },
    fcr: wo u8 @ 0x02 {
        fifo_en: bit 0,
        rx_trig: bits 6..=7,
    },
    irq_status: w1c u32 @ 0x10 {
        tx_done: bit 0,
        rx_done: bit 1,
    },
}
```

**Static MMIO rules enforced by the compiler:**
- **Access modes:**
  - `ro` (read-only): any write is a compile error.
  - `wo` (write-only): any read *or* read-modify-write (e.g. `Reg.field = true` requiring a prior load) is a compile error.
  - `rw` (read/write): reads and writes allowed; single-bitfield writes lower to a single volatile read-modify-write of the register width.
  - `w1c` (write-1-to-clear): reads return current latched flags; writing a bitfield (`Reg.irq_status.tx_done = true`) emits a direct volatile write of the shifted mask (`1 << bit`) *without* reading and writing back other latched bits.
- **Exact bus width & alignment:**
  - Register type must be one of `u8`, `u16`, `u32`, `u64`.
  - `(base + offset)` must be naturally aligned to the register width (compile error otherwise).
  - Every access lowers to a single LLVM `load volatile` / `store volatile` of the exact register width—never split or widened.
- **Bitfield bounds:**
  - `bit k` requires `k < width_bits`; its value has type `bool`.
  - `bits lo..=hi` requires `lo <= hi < width_bits`; its value has the smallest enclosing integer or explicit cast.
  - Overlapping offsets with *different* access modes (e.g. `rbr: ro u8 @ 0x00` and `thr: wo u8 @ 0x00`, standard on 16550 UARTs) are permitted; duplicate same-direction definitions at the same offset are rejected.

### 3.3 Control Flow, `defer`, `wait`, & Hardware Intrinsics

Standard statements: `let` / `let mut`, `if` / `else if` / `else` (statement or value expression), `match` (exhaustive, supporting tagged enum destructuring and bare/`ns.CONST` integer constant patterns & ranges), `while`, `for x in slice_or_array`, `for i in lo..hi` / `for i in lo..=hi`, `loop`, `break`, `continue`, `return`, lexical `defer { ... }` / `defer stmt;` (LIFO cleanup on all exits), built-in bit/barrier/wait/cache/TLB intrinsics (`clz`, `ctz`, `popcnt`, `bswap`, `bitrev`, `rotl`, `rotr`, `fence`, `dmb`, `dsb`, `isb`, `cpu_relax`, `cpu_wait`, `dcache_clean`, `dcache_invalidate`, `dcache_clean_invalidate`, `icache_invalidate`, `tlb_invalidate`, `tlb_invalidate_addr`), and `extern ["C"] fn` FFI declarations.

#### Hardware Spin-Poll: `wait <cond>;`
`wait <expr>;` repeatedly evaluates a boolean condition until it becomes `true`:

```rust
wait Uart0.lsr.tx_empty;
```

Semantics & static guarantees:
- **Readable intent:** eliminates awkward empty `{}` busy-wait blocks (`while !cond {}`) and directly states the hardware condition being polled (while `!` remains standard boolean negation in expressions).
- **Volatile-dependency check:** the compiler verifies that `<expr>` reads at least one `mmio` register (or volatile load). Spinning on a plain local variable is rejected at compile time as an almost-certain infinite loop bug.
- **Codegen:** lowers to a tight volatile polling loop, inserting an architecture pause/relax hint when supported by the target ISA (baseline `rv64imac` emits a tight branch loop; `zihintpause` can emit `pause`).
- **Future extension path:** `wait <cond> or <timeout>;` can be added cleanly later without colliding with async/await concepts.

### 3.4 Inline Assembly

```rust
asm("la sp, __stack_top; tail kmain", options(noreturn));
asm("csrr {val}, mstatus", val = out(reg) status);
asm("addi {x}, {x}, {k}", x = inout(reg) acc, k = in(imm) 4, clobber("memory"));
asm("mret", in("a0") hartid, in("a1") dtb, options(noreturn));
```

- Always treated as side-effecting (`sideeffect`) in LLVM IR unless `options(pure)` is set, so the optimizer never deletes hardware barrier/sleep instructions like `wfi`.
- Supports named `{placeholder}` operands (`out(reg)` early-clobber by default, `lateout(reg)`, `inout(reg)`, `in(reg)`, `in(imm)`), pinned architectural register operands (`in("a0")`, `out("a0")`, `lateout("a0")`, `inout("a0")`), `clobber(...)`, and `options(noreturn, nomem, pure)` with compile-time placeholder, conflict, and type validation.

### 3.5 Attributes & Bare-Metal Effects

| Attribute | Meaning | Static Check |
|---|---|---|
| `@entry` | Entry point symbol | Placed in `.text.entry` (first at RAM origin), unmangled external linkage, `0..=4` single-register boot args (0 for `@naked`), must return `!` |
| `@naked` | No compiler prologue/epilogue | Body may only contain `asm(...)` statements; lowers to LLVM `naked` fn attribute |
| `@no_fp` | Forbids floating-point ops/regs | Call-graph checked: `@no_fp` callers may only call `@no_fp` callees |
| `@irq_safe` | Safe to run in an interrupt handler | Implies `@no_fp` + `@no_alloc`; forbids calls to non-`@irq_safe` functions |
| `@no_alloc` | No dynamic allocation | Call-graph enforced against `@alloc` functions (`E0303`); implied by `@irq`/`@irq_safe` |
| `@effect(tag, ...)` / `@forbid(tag, ...)` | User-defined static exclusion effects | Transitive call-graph check forbidding `@forbid(E)` functions/blocks/fn-ptrs from reaching `@effect(E)` (`E0710`–`E0712`, `E0714`) |
| `@requires(tag, ...)` / `@provides(tag, ...)` | User-defined static capability/context effects | Requires context `R` at every call site unless propagated via `@requires(R)` or discharged via `@provides(R)` / `@provides(R) { ... }` (`E0710`–`E0711`, `E0713`–`E0714`) |
| `@section("...")` | Explicit ELF section placement | Validated non-empty section name |
| `@no_mangle` | Preserve exact symbol name | Exported with unmangled C linkage (also implied for `@entry` and any function referenced by inline `asm` or external linkage) |
| `@allow(<rule>[; k = v, ...])` | Explicit safety opt-out (stackable) | e.g. `@allow(recursion)` or `@allow(recursion; max_depth = 16)`; visually separates escape hatches from guarantees |

*Note on `kmain` in `_start`*: In v1, top-level functions in the root module use clean unmangled symbol names (or module-prefixed names with `@no_mangle` for entry targets), ensuring `tail kmain` from `_start` links reliably with zero friction.

### 3.6 Explicit File-Path Imports

Multi-file projects include other source files with explicit relative paths:

```rust
import "drivers/uart.mantle";
import "arch/riscv64/trap.mantle";
```

- Paths resolve strictly relative to the importing file's directory and are deduplicated by canonical path.
- Directories are plain folders—there is no `mod.mantle` convention and no implicit directory-to-submodule discovery.

---

## 4. Static Safety Passes

### 4.1 Effect Propagation
Every function carries both built-in effects (`no_fp`, `irq_safe`, `no_alloc`, `alloc`) and optional user-defined static effects (`@effect`, `@forbid`, `@requires`, `@provides`). During semantic analysis, every direct, method, monomorphized generic, and indirect call edge verifies built-in effect propagation (`E0303`) as well as transitive `@forbid` exclusion (`E0712`), lexical/function `@requires` satisfaction (`E0713`), and covariant `@forbid` / contravariant `@requires` function-pointer subtyping (`E0714`)—all with zero emitted runtime code or stack overhead.

### 4.2 Static Call-Graph Stack-Depth Bounds
Bare-metal stack overflows silently corrupt memory. Mantle combats this in two stages:
1. **Compile-time call-graph check (v1):**
   - Build the static call graph rooted at `@entry` (and future `@irq` handlers).
   - Detect any cycle (direct or mutual recursion) and emit a diagnostic unless the user explicitly annotates `@allow(recursion)` (or `@allow(recursion; max_depth = N)` for bounded recursion).
2. **Exact worst-case stack-depth verification:**
   - Pass `-fstack-size-section` (via LLVM function attributes / `clang` codegen flags) so the object file contains a `.stack_sizes` section with exact machine frame sizes per function.
   - Sum the heaviest path through the call graph (`max_path_bytes`) and fail the build if `max_path_bytes > layout.stack_size` (with a clear call-chain trace showing each function's frame bytes).

### 4.3 Zero Hidden Runtime Calls
- Codegen avoids emitting calls to `memcpy`/`memset`/`memmove` or soft-float helpers (`__muldi3`, etc.) by lowering loops explicitly and passing `-fno-builtin` / `nobuiltin` on emitted IR.
- Post-link verification inspects the produced ELF symbol table (or linker output) to confirm zero undefined symbols and zero unintended compiler-rt/libgcc helpers.

---

## 5. Declarative Memory Layout & Linker Script Generation

Writing GNU `ld` scripts by hand is one of the biggest sources of bare-metal boilerplate and subtle bugs (misplaced entry points, unaligned stacks, missing `.bss` bounds).

### Built-in Board Profiles & Custom `[target]` Support
Mantle ships with built-in target/board profiles so single-file programs work out of the box—and supports custom `[target]` overrides (`privilege`, `smp`, `triple`, `march`, `mcpu`, `mabi`, `mcmodel`, `clang_flags`, `irq_hw_frame_bytes`, `runner`) in `mantle.toml`:

- **`riscv64-qemu-virt`** (default) / **`riscv64-qemu-virt-fp`** (`rv64imac`/`rv64imafdc`, RAM `0x8000_0000`, 64 KiB stack)
- **`riscv32-esp32c3`** (`rv32imac` Flash + RAM)
- **`aarch64-qemu-virt`** (`cortex-a53`, hardware FP, full `VBAR_EL1` + `eret` `@irq` vector table)
- **`arm-cortex-m0+`**, **`arm-cortex-m4`**, **`arm-cortex-m4f`**, **`arm-cortex-m4-qemu`**, **`arm-cortex-m33`** (declarative `.vectors`, Flash `.data` copy)
- **`x86_64-freestanding`** (`-mno-red-zone -mno-sse -mno-sse2 -mno-mmx`, freestanding ELF64)
- **`x86_64-pvh`** (Firecracker / QEMU PVH cloud unikernel: auto-generated `XEN_ELFNOTE_PHYS32_ENTRY`, 32→64-bit long-mode trampoline, 256-entry IDT + 160-byte `iretq` trampolines, COM1 + `isa-debug-exit` `mantle test`)

### Project Configuration (`mantle.toml`, optional)
For projects needing custom memory regions:

```toml
[package]
name = "hello_uart"
entry = "src/main.mantle"

[target]
board = "riscv64-qemu-virt" # or custom arch/triple
opt = "2"                   # "0" | "2" | "z"

[memory]
ram = { origin = 0x8000_0000, length = "128M" }
stack = "64K"
# Escape hatch:
# linker_script = "custom.ld"

# Optional per-package `[test]` target override (scoped strictly to `mantle test`; isolated in `.mantle/build/test/`):
# [test]
# entry = "tests/tests.mantle"
# board = "x86_64-pvh"
# ram = { origin = 0x0010_0000, length = "64M" }
# stack = "64K"
# timeout = 60              # runner timeout in seconds (default: 30; CLI `--timeout` overrides)
# [test.dependencies]
# testkit = { path = "../testkit" }
```

Multi-package repositories can also declare a root `[workspace]` manifest (`members = ["abi", "kernel", "user/*"]`, optional `exclude = [...]`) to run `check`, `build`, `test`, `size [--json]`, and `clean` across members in parallel via pure-Rust `std::thread` (`-j <N>` / `--jobs <N>`, `--workspace`, `-p`/`--member`).

### Generated `link.ld` Guarantees
From the active board/memory config, Mantle generates `.mantle/build/link.ld`:
- `ENTRY(_start)`
- Places `KEEP(*(.text.entry))` first at RAM `origin` (`0x8000_0000`) so `-bios none` jumps straight into `_start`.
- Orders `.text`, `.rodata`, `.data`, `.bss`, then stack reservation.
- Exports linker symbols usable from Mantle (`extern symbol __bss_start;` -> `usize`, validated against `link.ld` with `W0003`) or inline `asm`:
  - `__text_start`, `__text_end`
  - `__rodata_start`, `__rodata_end`
  - `__data_start`, `__data_end`, `__data_load` (on Flash targets)
  - `__bss_start`, `__bss_end`, `__percpu_start`, `__percpu_end`
  - `__<region>_start`, `__<region>_end` (for every custom `[memory.<region>]` table)
  - `__stack_bottom`, `__stack_top` (16-byte aligned)

---

## 6. Compiler Architecture

### End-to-End Pipeline

```text
Source (.mantle)
  │
  ▼
Zero-copy Lexer        ──▶ Token stream (&str spans + interned SymbolIds)
  │
  ▼
Arena Parser           ──▶ Index-based AST (Vec<Expr>, Vec<Stmt>, u32 IDs)
  │
  ▼
Sema & Static Safety   ──▶ Typed HIR
  │                        • Name & type resolution
  │                        • MMIO width / alignment / access-mode / bitfield checks
  │                        • `wait` volatile-dependency check
  │                        • Effect propagation (@no_fp, @irq_safe, @naked, @entry)
  │                        • Call-graph cycle / recursion detection
  ▼
Mantle IR (MIR)        ──▶ Explicit CFG (basic blocks, typed SSA temps, explicit
  │                        volatile MMIO load/store ops, explicit loop/wait CFG)
  ▼
LLVM IR Emitter (.ll)  ──▶ Clean textual LLVM IR + generated link.ld
  │
  ▼
clang + ld.lld         ──▶ Freestanding ELF binary (-O2 / -Oz, -nostdlib)
  │
  ▼
Post-link Audit        ──▶ Verify zero hidden runtime calls + stack-depth budget
  │
  ▼
QEMU Runner            ──▶ Stream UART to terminal, propagate clean exit code
```

### Why Pure-Rust `.ll` + `clang` / `ld.lld`?
- **Zero C++ build pain:** `cargo build` compiles Mantle in ~1–2 seconds with zero `llvm-sys` / `libLLVM` version headaches.
- **Full LLVM optimization power:** `clang 19` consumes `.ll` directly with `-O2` or `-Oz`, generating tight `rv64imac` machine code.
- **Inspectable & debuggable:** `--emit-ll` and `--emit-ld` let developers read exact generated IR and linker scripts in seconds.

### Repository Layout

Start as a single clean Cargo crate (avoiding multi-crate ceremony until code size justifies splitting):

```text
mantle/
├── Cargo.toml
├── DESIGN.md
├── examples/
│   └── hello_uart.mantle
├── src/
│   ├── main.rs            # CLI entry (check / build / run)
│   ├── diag.rs            # Span-annotated error/warning renderer
│   ├── intern.rs          # String interner (SymbolId)
│   ├── lexer.rs           # Zero-copy tokenizer
│   ├── ast.rs             # Arena-indexed AST types
│   ├── parser.rs          # Recursive-descent + Pratt expression parser
│   ├── sema.rs            # Type checking, MMIO, `wait`, effects, call graph
│   ├── linear.rs          # Intraprocedural `@linear` definite-consumption CFG pass
│   ├── mir.rs             # Mantle IR data structures & HIR -> MIR lowering
│   ├── codegen_llvm.rs    # MIR -> textual LLVM IR (.ll)
│   ├── layout.rs          # Board profiles & link.ld generator
│   ├── driver.rs          # Orchestrates compile, clang, ld.lld, post-link audit
│   └── qemu.rs            # QEMU runner for `mantle run`
└── tests/
    ├── frontend_tests.rs  # Positive & negative tests (MMIO, wait, effects, etc.)
    └── e2e_qemu.rs        # End-to-end compile + boot in QEMU assertion
```

---

## 7. CLI Design

```bash
mantle check <file.mantle>                      # Fast frontend + static safety checks
mantle build <file.mantle> [options]            # Emit ELF binary
  --board <name>                            # Default: riscv64-qemu-virt
  --board <name>                            # Target board profile
  --host                                    # Native host CPU (`test`, `build --format obj`, `check`)
  --privilege <mode>                        # machine|supervisor (RISC-V), el1|el2 (AArch64)
  --opt <0|2|z>                             # Default: 2
  --format <elf|bin|hex|obj>                # Output format (`obj` with `--host`)
  --emit-ll                                 # Keep/print generated LLVM IR
  --emit-ld                                 # Keep/print generated link.ld
  --filter <substr>                         # For `test`: filter `@test` functions by substring
  --timeout <secs>                          # For `test`: runner timeout in seconds (default: 30)
  --workspace                               # Run across all members of enclosing `[workspace]`
  -p, --member <name-or-path>               # Select workspace member(s) (repeatable)
  -j, --jobs <N>                            # Parallel worker threads for workspace commands
  -o <path>                                 # Output path
mantle run   <file.mantle> [options]        # Build + boot in QEMU, stream UART
mantle test  <file.mantle> [--host] [opts]  # Run `@test` in QEMU (using `[test]` override if set) or natively on host CPU
mantle size  [target] [--json] [opts]       # Section sizes & `.stack_sizes` tree (or `{ "members": [...] }` JSON for workspaces)
```

Diagnostics include file, line/column, underlined source snippet, and concrete fix hints, e.g.:
- `error[E0102]: cannot read write-only MMIO register 'Uart0.thr'`
- `error[E0201]: 'wait' condition does not read any MMIO or volatile state`
- `error[E0301]: '@naked' function '_start' may only contain inline 'asm' statements`
- `error[E0401]: recursion detected in call graph ('foo -> bar -> foo'); annotate '@allow(recursion)' to allow`

---

## 8. Roadmap Status

All planned milestones for Mantle v1 are implemented:
- **Core Compiler & Static Safety:** Zero-dependency pure-Rust compiler (MIR → textual LLVM IR → `clang` + `ld.lld`), strict MMIO (`ro`/`wo`/`rw`/`w1c`), `wait` volatile polling + bounded timeouts, effect propagation (`@irq_safe`, `@no_fp`, `@no_alloc`), `@naked` zero-alloca verification, call-graph recursion checking with stackable `@allow(...)`, and zero-hidden-runtime-call ELF32/ELF64 audit.
- **Core Firmware Primitives & Checked Math:** `static`/`static mut` globals, raw pointers + bounds-checked array/slice indexing & sub-slicing (`E0502` / `@llvm.trap()`), exhaustive `match` → LLVM `switch`, named `asm(...)` operands, and always-on overflow/div-by-zero/shift-range (`E0503`) trapping with explicit wrapping (`+%`/`-%`/`*%`) and saturating (`+|`/`-|`/`*|`) operators.
- **Main-vs-IRQ Shared State Safety:** Built-in atomics (`AtomicBool`, `AtomicU8`–`AtomicU64`, `AtomicUsize`), arch-native `critical { ... }` sections, and Policy 2 cross-context race analysis (`E0601`–`E0607`).
- **Reusable Drivers & Preemptive Stack Accounting:** Parameterized `mmio` types with uniform `@` binding, indexed register arrays with optional `stride` + `@llvm.trap()` bounds, upgraded `mantle svd` (`derivedFrom` + `<dim>`), and preemptive `@irq(priority = N)` `.stack_sizes` accounting (including Cortex-M4 36 B HW frames).
- **Turnkey Multi-Arch Boot & Vector Tables:** Non-naked `@entry` auto-startup (`__mantle_reset` for RISC-V, AArch64, and Cortex-M4 with `.data`/`.bss` init), declarative Cortex-M `.vectors` via `@irq(vector = ...)`, `[memory].flash` manifest overrides, `arm-cortex-m4-qemu`, and per-board QEMU args.
- **Bare-Metal & Native Host Testing / Model Checking:** `@test` / `@test(should_trap)` + `assert`/`assert_eq` + headless QEMU `mantle test` with hardware-trap recovery, native host execution via `mantle test --host` (POSIX signal recovery + `E0801` hardware-only guardrails, zero QEMU overhead) and relocatable host `.o` C-ABI interop via `mantle build --host --format obj`, DWARF `-g`/`--debug` + `mantle run --gdb`, and `mantle size` section + call-graph stack tree.
- **DMA & Linker Symbol Access:** `extern symbol` unmangled linker address markers (plus `extern static` for external C/assembly data variables) and type-enforced `*volatile`/`[]volatile` pointers/slices with `wait` integration and pointer slicing (`ptr[lo..hi]`).
- **Editor Tooling & Reference Examples:** Comment-preserving `mantle fmt`, zero-dependency `mantle lsp` (inline diagnostics, hardware-aware MMIO/bitfield hover, go-to-definition, formatting), and multi-arch reference firmware in `examples/`.

Post-v1 phases expanding Mantle from single-core MCU firmware to multi-core kernels, cloud unikernels, DPDK-style I/O engines, and hardware control planes are tracked in [`docs/roadmap.md`](docs/roadmap.md).
