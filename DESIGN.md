# Mantle Language Design (`DESIGN.md`)

**Mantle** is a bare-metal systems programming language built from scratch in Rust. It targets freestanding hardware (starting with `riscv64`) where C is too footgun-prone and full borrow-checked/runtime-heavy toolchains add unnecessary friction.

---

## 1. Core Thesis & Non-Goals

Mantle is designed around three pillars:

1. **Static bare-metal safety (without a borrow checker)**
   - **Compile-time effect tracking:** `@no_fp`, `@irq_safe`, `@no_alloc`, `@naked` checked across the call graph.
   - **Static call-graph stack-depth bounds:** detect unbounded recursion and bound worst-case stack usage against the declared stack size.
   - **Zero hidden runtime calls:** no implicit `memcpy`/`memset`/`memmove`, no soft-float libcalls, no hidden panic/unwinding runtime.
   - **Strict MMIO & volatile semantics:** register width, alignment, access modes (`ro`/`wo`/`rw`/`w1c`), and volatile polling (`wait`) enforced statically.

2. **Hardware-first & ruthlessly simple**
   - Clean, minimal Rust/Zig-inspired syntax.
   - First-class `mmio` register & bitfield blocks.
   - First-class `wait <cond>;` polling statement for hardware status bits.
   - Declarative memory layout with automatic linker script generation for common targets (with an explicit escape hatch for custom `.ld` scripts).

3. **Zero-boilerplate DX & fast edit → boot loop**
   - Single tool: `mantle check`, `mantle build`, `mantle run` (boots directly in QEMU with UART streamed to the terminal and clean exit).
   - Fast pure-Rust compiler: zero-copy lexer, arena-indexed AST/HIR/MIR, textual LLVM IR (`.ll`) → `clang` + `ld.lld` (zero C++ `libLLVM` bindings), `-O2`/`-Oz` optimization, sub-second iteration.

### Deliberate Non-Goals (v1)
- No borrow checker, lifetime annotations, or async/await runtime.
- No implicit heap allocator, standard C library, or runtime startup bloat.
- No C++ `libLLVM` FFI dependency in the compiler.
- No generics, trait solver, or macro system in v1 (keep the core tiny and solid first).

---

## 2. Flagship v1 Program

Target: QEMU `riscv64` `virt` machine (`-bios none`, RAM starting at `0x8000_0000`, NS16550A UART at `0x1000_0000`, SiFive test finisher at `0x0010_0000`).

```rust
// examples/hello_uart.mantle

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
    asm("la sp, __stack_top; tail kmain", options(noreturn));
}

fn kmain() -> ! {
    uart_puts("hello from mantle\n");
    Power.finisher = 0x5555;
    loop {
        asm("wfi");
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
| Unsigned ints | `u8`, `u16`, `u32`, `u64`, `usize` | Fixed width; `+`/`-`/`*`/`/`/`%` trap via `@llvm.trap()` on overflow/div-by-zero; explicit `+%`/`-%`/`*%` wrap and `+|`/`-|`/`*|` saturate |
| Signed ints | `i8`, `i16`, `i32`, `i64`, `isize` | Explicit `as` casts only (no implicit widening/narrowing) |
| Core scalars | `bool`, `()`, `!` | `!` is the diverging (never) type |
| Slices | `[]const T`, `[]T` | Fat pointer `{ ptr: *const T, len: usize }`; string literals have type `[]const u8` in `.rodata` |
| Arrays | `[T; N]` | Stack/static fixed-length arrays (zero-cost, no hidden `memcpy` libcalls) |
| Pointers | `*const T`, `*T` | Raw typed pointers for low-level memory manipulation |
| Aggregates | `struct`, `enum Name: u8` | Explicit integer backing type on enums; optional `@repr(C)` / `@packed` on structs |

Floating-point types (`f32`/`f64`) are omitted from v1 core and gated behind target FP availability + absence of `@no_fp` when added later.

### 3.2 First-Class `mmio` Blocks

Hardware peripheral registers are declared with base address, access mode, exact bus width, byte offset, and optional named bitfields:

```rust
mmio Uart0 at 0x1000_0000 {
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

### 3.3 Control Flow & `wait`

Standard statements: `let` / `let mut`, `if` / `else`, `while`, `for x in slice`, `loop`, `break`, `continue`, `return`.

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
asm("wfi");
```

- Always treated as side-effecting (`sideeffect`) in LLVM IR unless `options(pure)` is set, so the optimizer never deletes hardware barrier/sleep instructions like `wfi`.
- Supports named `{placeholder}` operands (`out(reg)` early-clobber by default, `lateout(reg)`, `inout(reg)`, `in(reg)`, `in(imm)`), `clobber(...)`, and `options(noreturn, nomem, pure)` with compile-time placeholder and type validation.

### 3.5 Attributes & Bare-Metal Effects

| Attribute | Meaning | Static Check |
|---|---|---|
| `@entry` | Entry point symbol | Placed in `.text.entry` (first at RAM origin), unmangled external linkage, must return `!` |
| `@naked` | No compiler prologue/epilogue | Body may only contain `asm(...)` statements; lowers to LLVM `naked` fn attribute |
| `@no_fp` | Forbids floating-point ops/regs | Call-graph checked: `@no_fp` callers may only call `@no_fp` callees |
| `@irq_safe` | Safe to run in an interrupt handler | Implies `@no_fp` + `@no_alloc`; forbids calls to non-`@irq_safe` functions |
| `@no_alloc` | No dynamic allocation | Default across v1; call-graph enforced once optional allocators exist |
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
Every function carries an effect set (`no_fp`, `irq_safe`, `no_alloc`). During semantic analysis, every direct call edge `caller -> callee` checks `callee.effects ⊇ caller.effects` (e.g. an `@irq_safe` function calling a plain function is a compile-time error with the exact call span).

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

### Built-in Board Profiles
Mantle ships with built-in target/board profiles so single-file programs work out of the box:

- **`riscv64-qemu-virt`** (v1 default):
  - Target triple: `riscv64-unknown-none-elf`, `-march=rv64imac -mabi=lp64`
  - RAM: `origin = 0x8000_0000`, `length = 128M`
  - Stack: `64K` (16-byte aligned per RISC-V psABI)
  - QEMU command: `qemu-system-riscv64 -machine virt -bios none -nographic -serial stdio -monitor none -kernel <elf>`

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
```

### Generated `link.ld` Guarantees
From the active board/memory config, Mantle generates `.mantle/build/link.ld`:
- `ENTRY(_start)`
- Places `KEEP(*(.text.entry))` first at RAM `origin` (`0x8000_0000`) so `-bios none` jumps straight into `_start`.
- Orders `.text`, `.rodata`, `.data`, `.bss`, then stack reservation.
- Exports linker symbols usable from Mantle / `asm`:
  - `__text_start`, `__text_end`
  - `__rodata_start`, `__rodata_end`
  - `__data_start`, `__data_end`
  - `__bss_start`, `__bss_end`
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
  --opt <0|2|z>                             # Default: 2
  --emit-ll                                 # Keep/print generated LLVM IR
  --emit-ld                                 # Keep/print generated link.ld
  -o <path>                                 # Output ELF path
mantle run   <file.mantle> [options]            # Build + boot in QEMU, stream UART
```

Diagnostics include file, line/column, underlined source snippet, and concrete fix hints, e.g.:
- `error[E0102]: cannot read write-only MMIO register 'Uart0.thr'`
- `error[E0201]: 'wait' condition does not read any MMIO or volatile state`
- `error[E0301]: '@naked' function '_start' may only contain inline 'asm' statements`
- `error[E0401]: recursion detected in call graph ('foo -> bar -> foo'); annotate '@allow(recursion)' to allow`

---

## 8. Roadmap

The core compiler, static safety passes, `.stack_sizes` / zero-runtime-call audits, multi-file namespaced imports, `@irq` handlers, `.bin`/`.hex` output, multi-arch board profiles, `mantle svd` importer, and core firmware primitives (`static`/`static mut` globals, pointers + sub-slicing with `@llvm.trap()` dynamic bounds, exhaustive `match` → LLVM `switch`, and named inline `asm` operands) are implemented. The next milestones focus on making Mantle a daily-driver firmware language for real hardware:

### 1. Compile-Time Main-vs-IRQ Shared State Safety
- Leverage Mantle's existing `@irq` / `@irq_safe` call-graph tracking and per-function `static` read/write sets to statically prevent data races between main execution and interrupt handlers—without requiring a borrow checker.
- Reject unsynchronized access to mutable globals shared across main and `@irq` contexts unless guarded by atomics or an explicit compiler-checked critical-section block.

### 2. Reusable Drivers: Parameterized `mmio` & Register Arrays
- Allow `mmio` definitions to act as reusable register-block templates instantiated at multiple base addresses (or passed as driver handles) so a single UART/SPI/timer driver can serve multiple peripheral instances.
- Support indexed register arrays within `mmio` blocks (e.g., PLIC priority tables, DMA channel banks, GPIO ports) with static bounds and stride/alignment checks.

### 3. Preemptive Interrupt Stack-Budget Accounting
- Upgrade `.stack_sizes` verification from checking `@entry` and `@irq` roots independently (`max(entry, irq)`) to computing true preemptive worst-case depth (`worst_main_path + worst_irq_path`).
- Account for hardware trap-frame pushes and optional nested interrupt priority levels so stack budgets remain sound under real interrupt preemption.

### 4. Turnkey Multi-Arch Boot & Vector Tables (Cortex-M4 & AArch64)
- Add declarative interrupt vector table generation (`.vectors`) and automatic `.data` copy / `.bss` zeroing startup support for Flash-based MCUs like `arm-cortex-m4`.
- Tailor `mantle run` QEMU launch arguments per board profile (e.g., Cortex-M4 `lm3s6965evb`/`mps2-an385` without `-bios none`) so `riscv64-qemu-virt`, `aarch64-qemu-virt`, and `arm-cortex-m4` all boot out of the box.

### 5. Bare-Metal Testing & Diagnostics (`mantle test`, DWARF/GDB, and `mantle size`)
- Add `mantle test` to compile and run `@test` functions headlessly in QEMU with per-test pass/fail reporting.
- Emit DWARF debug metadata (`-g`) and support `mantle run --gdb` (launching QEMU with `-s -S`) for source-level debugging.
- Add `mantle size` to display Flash/RAM section breakdowns alongside a call-graph stack-frame tree.

### 6. DMA, Volatile Pointers, and Linker Symbol Access
- Provide typed access to linker-exported symbols (`__bss_start`, `__data_load`, `__stack_top`, etc.) directly from Mantle code.
- Support explicit volatile pointer/slice operations for DMA descriptor rings and shared hardware buffers outside fixed `mmio` blocks.

### 7. Editor Tooling (`mantle lsp`, `mantle fmt`) & Reference Firmware Examples
- Build a lightweight, zero-dependency LSP (`mantle lsp`) and formatter (`mantle fmt`) reusing Mantle's fast frontend for inline diagnostics, go-to-definition, and hardware-aware hover info (computed MMIO addresses, bitfield ranges, and stack frame sizes).
- Expand `examples/` beyond `hello_uart.mantle` with real-world reference firmware—such as an interrupt-driven UART shell, a timer-IRQ cooperative scheduler, and turnkey AArch64 / Cortex-M4 boot demos.
