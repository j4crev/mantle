# Mantle Roadmap & Gap Tracker

This document tracks known gaps in existing Mantle v1 features alongside planned language, target, and tooling expansions. All items stay aligned with Mantle's core thesis: **static bare-metal safety without a borrow checker, zero hidden runtime calls, hardware-first ergonomics, and a fast zero-dependency pure-Rust compiler**.

---

## Tier 1 — Close Core Safety & Correctness Gaps (Completed)

High-leverage soundness and completeness fixes for existing v1 features:

- [x] **Bounds-checked array & slice element indexing (`arr[i]`, `slice[i]`)**
  - Compile-time bounds check (`E0502`) when indexing `[T; N]` with a compile-time constant index `>= N`.
  - Runtime `@llvm.trap()` bounds check for dynamic indices on arrays (`[T; N]`) and slices (`[]T`, `[]const T`, `[]volatile T`, `[]const volatile T`) across reads, writes, compound assignments, and address-of places—eliminating LLVM `getelementptr inbounds` UB on out-of-bounds access.
  - Raw pointer indexing (`ptr[i]`) intentionally remains unchecked (raw pointers carry no length).
- [x] **Checked bit shifts (`<<`, `>>`)**
  - Trap via `@llvm.trap()` when the shift amount is `>= bitwidth` (or negative for signed shift operands), eliminating LLVM `shl`/`lshr`/`ashr` poison/UB and matching Mantle's checked-by-default integer arithmetic model.
  - Compile-time check (`E0503`) when shifting by a compile-time constant out of range.
- [x] **Linker `.stack` RAM-overflow enforcement & `mantle size` custom-section accounting**
  - Place the reserved stack inside `.stack (NOLOAD) : ALIGN(16) { ... } > RAM` in generated `link.ld` so `ld.lld` statically rejects `.data + .bss + stack > RAM`.
  - Account for custom `SHF_ALLOC` sections (e.g., `@section(".dma")`) in `mantle size` Flash/RAM totals without double-counting `.stack`.
  - Expand `BANNED_RUNTIME_SYMBOLS` in `src/stack_audit.rs` to cover ARM EABI (`__aeabi_*`) and `__atomic_*` runtime helpers.
- [x] **32-bit target & signed constant evaluation fixes**
  - Use `int_bits_for(ptr_bits)` (instead of hardcoded 64-bit `int_bits()`) in `eval_const_int`, `sema`, and `mir` match/enum lowering so `usize`/`isize` compile-time math is accurate on 32-bit targets (`arm-cortex-m4`).
  - Fix signed constant evaluation for `/`, `%`, `>>`, saturating arithmetic, and overflow/div-by-zero checks.
- [x] **Multi-arch `mantle test` recovery & clean QEMU exit**
  - RISC-V (`riscv64-qemu-virt`): recover from traps via `mret` to a clean trampoline (restoring M-mode trap state cleanly between tests) instead of raw `jr` out of trap context.
  - AArch64 (`aarch64-qemu-virt`): add AArch64 `setjmp`/`longjmp` test runner, `VBAR_EL1` synchronous trap vector, and clean QEMU shutdown (PSCI `SYSTEM_OFF` via `hvc #0`).
  - ARM Cortex-M4 (`arm-cortex-m4-qemu`): add Thumb-2 `setjmp`/`longjmp` test runner, HardFault/UsageFault/BusFault/MemManage exception-return trap recovery, and ARM semihosting `SYS_EXIT` shutdown (`-semihosting-config enable=on,target=native`).

---

## Tier 2 — Bare-Metal Language & Firmware Ergonomics (Completed)

Everyday systems-programming capabilities that stay zero-cost and statically auditable:

- [x] **`const` expressions in array lengths, repeat counts, and MMIO offsets**
  - On-demand memoized constant evaluation with cycle detection (`E0042`) supporting named `const` and constant arithmetic expressions in `[T; N]`, `[val; N]`, and MMIO base addresses, register offsets, array lengths, and strides.
- [x] **Compile-time layout tools: `@align(N)`, `size_of(T)`, `align_of(T)`, `offset_of(S, field)`, and `static_assert(...)`**
  - Pure-Rust target-aware layout calculation in `sema` matching LLVM `target datalayout`.
  - `@align(N)` (power-of-two, `E0027`) on `static` and `struct` (with trailing padding for over-aligned structs and `, align N` on globals/allocas).
  - Top-level and function-body `static_assert(cond[, "msg"])` (`E0504`).
- [x] **Numeric range `for` loops, `if` expressions, `type` aliases, and `defer`**
  - `for i in lo..hi` and overflow-safe `for i in lo..=hi` counted loops (including full-width `0..=255` on `u8`).
  - `if cond { a } else if cond2 { b } else { c }` expressions.
  - `type PhysAddr = usize;` type aliases (including across import namespaces and cycle detection `E0038`).
  - Zig-style lexical `defer { ... }` / `defer stmt;` running in LIFO order across fallthrough, `return` (after return-expression evaluation), `break`, `continue`, and `critical` scopes (`E0057` forbids `return` inside `defer`).
- [x] **Lightweight tagged enums**
  - Data-carrying `enum` variants (e.g., `enum Event { Empty, Byte(u8), Pair(Point) }`) lowered to `{ tag, [count x chunk_ty] }` with zero-`memcpy` explicit copy loops and exhaustive `match` destructuring.
- [x] **Struct methods (`impl` blocks), hardware intrinsics, & `@bitfield(T)` structs**
  - Non-generic inherent methods (`impl Foo { fn new(...) -> Self; fn get(&self); fn inc(&mut self); fn finish(self); }`) with auto-ref and full call-graph/effect/IRQ-race/`.stack_sizes` integration.
  - Single-instruction intrinsics: `clz`, `ctz`, `popcnt`, `bswap`, `bitrev`, `rotl`, `rotr`, and portable memory barriers (`fence`, `dmb`, `dsb`, `isb`).
  - In-memory `@bitfield(u8|u16|u32|u64)` structs with `.raw` and named bitfield reads/writes preserving `*volatile` semantics for DMA descriptors.
- [x] **C / Assembly FFI (`extern fn`), safe linker symbols (`extern symbol`), & external object/archive linking**
  - `extern ["C"] fn ...;` unmangled declarations alongside `extra_objects` / `libs` in `mantle.toml` (`[build]` / `[target]`) and repeatable `--link-obj <path>` CLI flags.
  - `extern symbol __bss_start;` evaluates directly to its link-time `usize` address (lowering to `external global [0 x i8]` + `ptrtoint`), forbidding accidental dereference/mutation (`E0119`) and warning (`W0003`) when a symbol does not match Mantle's auto-generated `link.ld` symbols.
- [x] **`@test(should_trap)` & test filtering**
  - `@test(should_trap)` positively verifies checked overflow, shift, bounds, and assertion traps (`[mantle-test] NO_TRAP` failure if execution completes without trapping), plus `mantle test --filter <substr>`.
- [x] **Optional hardware floating point (`f32`/`f64`) & warning diagnostics**
  - Gated on hardware-FPU board profiles (`riscv64-qemu-virt-fp`, `aarch64-qemu-virt`, `arm-cortex-m4f` for `f32` only) with automatic FPU enable preludes in `__mantle_reset` and `E0304` enforcement on non-FPU targets and inside `@no_fp` / `@irq` / `@irq_safe` functions.
  - Non-fatal `Severity::Warning` diagnostics (`W0001` unused local variable, `W0002` read-modify-write on `w1c` register) printed to stderr and surfaced as LSP severity `2`.
- [x] **32-bit 64-bit-div compile-time diagnostic (`E0608`)**
  - Rejects `u64`/`i64` division and remainder on 32-bit targets (`arm-cortex-m4`, `arm-cortex-m4f`) at compile time before hidden `__aeabi_uldivmod` / `__udivdi3` libcalls could be emitted.

---

## Tier 3 — Targets, Tooling & Ecosystem (Completed)

- [x] **Custom `[target]` definitions in `mantle.toml` & additional MCU board profiles**
  - Custom `triple`, `ptr_bits`, `has_fpu`, `march`, `mcpu`, `mabi`, `mcmodel`, `output_arch`, `clang_flags`, `irq_hw_frame_bytes`, and custom `runner` command (e.g., `probe-rs`, `openocd`, custom QEMU flags) in `mantle.toml`.
  - Built-in profiles for `riscv32-esp32c3` (`rv32imac`), `arm-cortex-m0+` (`thumbv6m`, RP2040-style), `arm-cortex-m33` (`thumbv8m.main`), and `x86_64-freestanding`.
  - Full AArch64 `@irq` vector table (`VBAR_EL1`, 2048-byte aligned `.text.vectors`) + caller-saved context-save (`208 B`) + `eret` trampoline support (`@irq(vector = "sync" | "irq" | "fiq" | "serror")`).
- [x] **LSP upgrades (`src/lsp.rs`)**
  - `textDocument/completion` with hardware-aware dot-completion for `mmio` registers/bitfields, struct/`@bitfield` fields, `impl` methods, atomics, and `Enum::` / `Struct::` completions.
  - Transitive cross-file import loading honoring unsaved in-memory buffers (`self.docs`) and auto-detecting the active board from `mantle.toml`.
  - `textDocument/documentSymbol`, cross-file `textDocument/references`, `textDocument/inlayHint` (inferred `let` types, MMIO absolute addresses, and `.stack_sizes` frame bytes from built ELFs), and `textDocument/semanticTokens/full` (plus standalone TextMate grammar in `editors/syntaxes/mantle.tmLanguage.json`).
- [x] **CMSIS-SVD generator upgrades (`src/svd.rs`)**
  - Supports XML comment stripping (`<!-- ... -->`), nested `<cluster>` register groups (including strided cluster arrays), `<enumeratedValues>` → Mantle `enum`s, and `<interrupt>` → Cortex-M vector constants (`const IRQ_*: u32 = N;`).
- [x] **Formatter indentation for `(...)` and `[...]` (`src/fmt.rs`)**
  - Tracks parenthesis and bracket nesting alongside `{ ... }` braces so multi-line `asm(...)` calls, parameter lists, and array literals indent cleanly and idempotently.
- [x] **CLI ergonomics**
  - `mantle init` / `mantle new <name>` project scaffolding, `mantle clean`, `mantle disasm` (via `llvm-objdump`/`objdump`), and `mantle size --json` for CI tracking.
