# Bare-Metal Safety & Static Audits

Mantle replaces runtime safety nets (and borrow-checker complexity) with targeted compile-time and post-link checks designed specifically for freestanding hardware.

---

## 1. Strict MMIO & Volatile Semantics

Every `mmio` register read or write lowers to an exact-width LLVM `load volatile` or `store volatile` at `base + offset`.

Enforced at compile time:
- **`E0101` (Write to `ro`):** Writing a read-only register or bitfield is rejected.
- **`E0102` (Read from `wo`):** Reading a write-only register or bitfield is rejected.
- **`E0103` (RMW on `wo`):** Compound assignments (`|=`, `&=`, ...) and bitfield writes on a `wo` register are rejected because they require an illegal read first.
- **`E0106` (Misaligned register):** `(base + offset) % width_bytes != 0` is rejected so hardware never sees unaligned MMIO bus transactions.
- **`E0107` (Overlapping offset conflict):** Two registers at the same offset are only permitted if one is `ro` and the other is `wo`.
- **`E0109` (Bitfield out of range):** `bit k` requires `k < width_bits`; `bits lo..=hi` requires `lo <= hi < width_bits`.
- **`E0114` (No raw pointers to MMIO):** Taking `&` or `&mut` of an `mmio` block, register, or register-array element is rejected so raw pointers can never bypass `ro`/`wo`/`w1c` or exact-width volatile guarantees.
- **`E0115`–`E0118` (Reusable MMIO types & register arrays):** Compile-time bounds checking on literal register-array indices (`E0115`), runtime `@llvm.trap()` bounds checking on dynamic indices, runtime `@llvm.trap()` alignment checking on dynamic `Type @ addr` handles, and separation of singleton MMIO blocks (`E0116`) from reusable MMIO types (`E0118`).

### Why `w1c` (Write-1-to-Clear) Is First-Class
Interrupt status registers on real hardware clear latched flags when software writes `1` to a bit. A naive C read-modify-write (`*IRQ_STATUS |= (1 << 3)`) accidentally writes `1` back to *every other pending interrupt bit*, silently dropping interrupts.

In Mantle, writing a bitfield on a `w1c` register (`Irq.status.tx_done = true;`) emits a **direct volatile store** of `(1 << 3)` with **no prior load**. Full-register compound assignment (`Irq.status |= mask;`) on a `w1c` register emits a compiler warning (`W0002`) advising a direct `=` mask write or bitfield assignment.

---

## 2. Volatile Polling (`wait`) & Volatile DMA Pointers

`wait <cond>;` and bounded `wait <cond> or <max_iters> { ... }` statically check that `<cond>` reads at least one `mmio` register or `*volatile`/`[]volatile` DMA location—either directly (`wait Uart0.lsr.tx_empty;`, `wait ring[0].flags != 0;`) or transitively through a helper function (`wait uart_tx_ready();`).

- **`E0201`:** Rejected if `<cond>` only reads plain non-volatile locals/constants, preventing accidental infinite loops caused by missing `volatile` qualifiers.
- **Type-enforced volatile DMA (`*volatile T`, `*const volatile T`, `[]volatile T`, `[]const volatile T`):** All loads and stores through volatile pointers/slices emit LLVM `load volatile` / `store volatile`, taking `&p.field` preserves `volatile`, and implicit coercions cannot silently drop `volatile` (`E0073`).
- **Linker address symbols (`extern symbol`) & `E0119`:** Linker-script boundary markers (`extern symbol __bss_start;`, `extern symbol __stack_top;`) evaluate directly to their link-time `usize` address (lowering to zero-sized `external global [0 x i8]` + `ptrtoint`) so they can never be accidentally dereferenced or mutated (`E0119`). Reserve `extern static` for real typed C/assembly globals.

---

## 3. Effect Tracking & Structural Attributes

- **`E0014` (Flat struct layout & endianness safety):** Structs guarantee C declaration-order layout by default; `@packed` cannot combine with `@align(N > 1)`; `@transparent` requires a single non-zero-sized field and cannot combine with other layout attributes; `@big_endian`/`@little_endian` reject pointers, floats, `usize`/`isize`, tagged enums, atomics, and unannotated multi-byte nested structs, and forbid taking `&`/`&mut` or slicing multi-byte fields so wire byte order can never be silently bypassed.
- **`E0301` (`@naked`):** A `@naked` function must contain only operand-free `asm(...)` statements and emits zero `alloca` or frame setup in LLVM IR.
- **`E0310`–`E0313` (Typed inline `asm` validation):** Validates options, clobbers, pinned register syntax/conflicts (`in("a0")`, `out("a0")`, `lateout("a0")`, `inout("a0")` — rejecting invalid names, duplicate pinned inputs/outputs, pinned-vs-clobber overlaps, and early-clobber `out("r")` + `in("r")` conflicts), scalar/pointer operand types, mutable output targets, compile-time constant `in(imm)` operands, and `{placeholder}` names at compile time; `out(reg)` defaults to early-clobber (`=&r`).
- **`E0501` (No dangling stack returns):** Returning `&local`, `&mut local`, or `local_arr[lo..hi]` directly from a function is rejected at compile time.
- **`E0502` / `E0503` (Bounds-checked indexing, sub-slicing, & shifts):** Literal array indices and sub-slice bounds against `[T; N]` are checked at compile time (`E0502`), and constant out-of-range shifts (`>= bitwidth` or negative) fail at compile time (`E0503`). Dynamic out-of-bounds array/slice indexing, sub-slicing, and bit shifts trap via `@llvm.trap()` (single hardware trap instruction, zero runtime calls); raw pointer indexing (`ptr[i]`) remains unchecked.
- **Checked-by-default integer arithmetic:** `+`, `-`, `*`, unary `-`, `/`, `%`, `<<`, and `>>` trap via `@llvm.trap()` on overflow, divide-by-zero, signed `INT_MIN / -1`, or out-of-range shift amounts (zero runtime calls). Intentional wrap-around uses `+%`/`-%`/`*%` (`+%=`/`-%=`/`*%=`) and clamping uses `+|`/`-|`/`*|` (`+|=`/`-|=`/`*|=`).
- **`E0601` (Cross-context IRQ & SMP race detection):** Mantle partitions the static call graph (including `asm` `tail`/`call` edges) into `Main` (`@entry`) and each distinct `@irq` handler. Any `static mut` written in one context and accessed in another must be synchronized via `critical { ... }`, an atomic type (`AtomicBool`/`AtomicU8`–`AtomicU64`/`AtomicUsize`), or explicitly opted out with `@allow(irq_race)`. A single owning `@irq` needs no `critical` block, while two distinct `@irq` handlers sharing a written `static mut` must guard against nested preemption. When `[target] smp = true` is enabled in `mantle.toml`, bare `critical { ... }` (local-core IRQ masking) is **no longer** treated as sufficient for global shared `static mut`s—only `@per_core` statics (placed in `.percpu`) remain guarded by local `critical { ... }`, while global shared state requires atomics, a spinlock, or `@allow(irq_race)`.
- **`E0603` (No unbounded `wait` in `critical`):** Unbounded `wait <cond>;` inside `critical { ... }` is rejected to prevent deadlocking while interrupts are masked.
- **`E0604` (No escaping shared pointers from `critical`):** Pointers or slices to IRQ-shared statics cannot escape a `critical { ... }` block via `return` or assignment to an outer variable.
- **`E0605` / `E0606` / `E0607` (Atomic hygiene & memory orderings):** `AtomicU64` is rejected on 32-bit targets (`arm-cortex-m4`) to prevent hidden `__atomic_*_8` libcalls, atomic statics use `static` rather than `static mut`, and explicit `Order::*` memory orderings (`Relaxed`, `Acquire`, `Release`, `AcqRel`, `SeqCst`) are statically validated per operation (rejecting e.g. `Release`/`AcqRel` on loads or `Acquire`/`AcqRel` on stores with `E0607`).
- **`E0039` (Monomorphized generics validation):** Rejects wrong generic argument counts, type/const parameter kind mismatches, uninferrable generic parameters, non-`usize` const generic parameters, and infinite generic instantiation cycles (`depth > 64`). Unannotated monomorphized generic functions/methods infer `@no_fp`/`@irq_safe` per concrete instantiation so e.g. `Ring<u8, 64>::push` is `@irq_safe` while `Ring<f32, 16>::push` is usable in `Main` and rejected from `@irq` (`E0303`).
- **`E0085` (Module & field `pub` encapsulation):** Declarations, `impl` methods, and struct/bitfield fields are private to their defining module by default. Cross-module access to non-`pub` items, fields, `offset_of` private fields, methods, or direct struct-literal construction of structs with private fields is rejected at compile time—enabling zero-cost invariant-enforcing wrappers (`Ring`, `SpinLock`, `UserPtr`) without compiler magic.
- **`E0091` / `E0092` (Exhaustive `match`):** Missing enum variants or uncovered cases and unreachable/duplicate patterns are compile errors.
- **Effect-typed function pointers & sound indirect calls:** Function pointer types (`fn(A) -> R`, `@no_fp fn(...)`, `@no_alloc fn(...)`, `@irq_safe fn(...)`, `@stack(N) fn(...)`, `extern "C" fn(...)`) enforce sound effect widening (`E0303`) at both conversion and call sites. By default, Mantle links every indirect call site to its closed set of signature- and effect-compatible address-taken functions, keeping `.stack_sizes`, indirect recursion (`E0401`), indirect IRQ races (`E0601`), and `wait` volatility (`E0201`) 100% sound with zero annotation tax. Opt-in `@stack(N)` caps are verified post-link against `.stack_sizes` at every address-taken conversion site.
- **Multi-root `@task(stack = ...)` auditing:** Every `@task(stack = "8K")` function (`(...) -> !`) is audited independently against its own declared stack budget (including preemptive `@irq` layers) in `src/stack_audit.rs`, surfaced in `mantle size [--json]` and `mantle lsp`, without charging a spawned task's stack onto the caller that passes its function pointer to `spawn()`.
- **`E0302` (`@entry` & `@task`):** At most one `@entry` per program; must return `!` and accept `0..=4` single-register scalar/pointer/`@transparent` boot parameters (or zero parameters when combined with `@naked`). Non-naked `@entry` automatically generates a target-native `__mantle_reset` trampoline in `.text.entry` (setting `sp`, copying `.data` from Flash if present, zeroing `.bss` via explicit word-width/tail assembly loops with zero hidden `memcpy`/`memset`, preserving incoming boot ABI registers `a0..a3` / `x0..x3` / PVH `%ebx->%rdi` / `rdi..rcx` / `r0..r3` when parameters are declared, and branching to the entry function); combining `@entry` + `@naked` gives full manual control. `@task(stack = ...)` requires a `-> !` return type and cannot combine with `@entry`, `@irq`, `@test`, `@naked`, or `extern fn`.
- **`E0303` (Effect propagation):**
  - `@irq` and `@irq_safe` imply `@no_fp` and `@no_alloc`.
  - An `@irq` or `@irq_safe` function may only call `@irq_safe` functions.
  - A `@no_fp` function may only call `@no_fp` functions.
  - A `@no_alloc` (or `@irq`/`@irq_safe`) function cannot call any `@alloc` function directly or transitively across the call graph. `@alloc` cannot be combined with `@no_alloc`, `@irq`, or `@irq_safe`.
- **`E0305`–`E0307` (`@irq` & Cortex-M / AArch64 / x86_64 PVH vector tables):** Must take zero parameters and return `()` (`E0305`). On RISC-V targets, emits `"interrupt"="machine"` (or `"interrupt"="supervisor"` when `privilege = "supervisor"`, matching `critical` on `sstatus.SIE`) + `align 4` so LLVM saves/restores all caller-saved registers and returns with `mret`/`sret`. On Cortex-M (`arm-cortex-m0+` / `arm-cortex-m4` / `arm-cortex-m4f` / `arm-cortex-m4-qemu` / `arm-cortex-m33`), Mantle automatically emits `.vectors` at Flash origin (`[__stack_top, <reset_handler>, ...]`) populated from `@irq(vector = ...)` (rejecting reserved slots `0`–`1` with `E0306` and duplicate slots with `E0307`, filling unused slots with `__mantle_default_irq`). On AArch64 (`aarch64-qemu-virt`), Mantle automatically emits a 2048-byte aligned `VBAR_EL1` (or `VBAR_EL2` when `privilege = "el2"`, paired with `CPTR_EL2` and `tlbi alle2`/`vae2`) exception vector table (`.text.vectors`), installs `VBAR_EL1`/`VBAR_EL2` in `__mantle_reset`, and wraps `@irq(vector = "sync" | "irq" | "fiq" | "serror")` handlers in 208-byte caller-saved context-save + `eret` trampolines (accounted for in `irq_hw_frame_bytes`). On `x86_64-pvh` (Firecracker / QEMU PVH cloud unikernel), Mantle emits `XEN_ELFNOTE_PHYS32_ENTRY` (`.note.Xen`), a 32→64-bit long-mode trampoline with identity-mapped 2 MiB pages, and a 256-entry IDT + 160-byte GPR-save `iretq` trampolines for `@irq(vector = N)`. All `@irq` functions are registered as call-graph roots in `.stack_sizes` stack-budget verification.
- **`E0504` (`static_assert`):** Compile-time assertions (`static_assert(size_of(Desc) == 64, "...")`) fail compilation if the constant boolean condition evaluates to `false`.
- **`E0057` (`defer` safety):** `return` and `?` are forbidden inside `defer` blocks; lexical `defer` actions always execute in LIFO order before leaving scope (including before returning from a function, propagating via `?`, or breaking out of a loop).
- **`E0079` (`?` error propagation):** Postfix `?` requires a 2-variant `Ok(T)`/`Err(E)` or `Some(T)`/`None` tagged enum whose error type matches the enclosing function's return enum exactly (zero unwinding, zero hidden conversions).
- **`E0304` (Hardware FP & `@no_fp` enforcement):** `f32`/`f64` are rejected on non-FPU targets (`riscv64-qemu-virt`, `arm-cortex-m4`), `f64` is rejected on single-precision 32-bit FPU targets (`arm-cortex-m4f`) to prevent hidden software-float libcalls, and all FP types/operations are rejected inside `@no_fp`, `@irq`, and `@irq_safe` functions.
- **`E0608` (32-bit 64-bit integer division guard):** `u64`/`i64` `/` and `%` on 32-bit targets (`arm-cortex-m4`, `arm-cortex-m4f`) are rejected at compile time because they would require hidden `__aeabi_uldivmod` / `__udivdi3` runtime libcalls.
- **Compiler Warnings (`W0001`, `W0002`, `W0003`):** Non-fatal warnings are printed to stderr and published as LSP severity `2` for unused local variables (`W0001`, silence with leading `_`), read-modify-write compound assignments on `w1c` MMIO registers (`W0002`), and `extern symbol` declarations that do not match any symbol in Mantle's auto-generated `link.ld` (`W0003`, suppressed automatically when `--linker-script` or `--link-obj` / `extra_objects` is configured).
- **`E0308` (`@test` / `@test(should_trap)` & `assert`/`assert_eq`):** `@test` functions must be `() -> ()` and cannot combine with `@entry`, `@irq`, or `@naked`. In normal builds, `assert(cond)` / `assert_eq(a, b)` lower to `@llvm.trap()` (zero runtime calls); under `mantle test [--filter <substr>] [--timeout <secs>]`, failures and hardware traps report exact `file:line` diagnostics in QEMU (default `30s` runner timeout, configurable via `--timeout` or `[test].timeout`) and cleanly recover to continue running remaining `@test` functions across `riscv64-qemu-virt` (`mret`, or `sret`/`stvec` under `privilege = "supervisor"`), `aarch64-qemu-virt` (`VBAR_EL1`/`VBAR_EL2` + `eret` + PSCI shutdown), `arm-cortex-m4-qemu` (fault-vector exception return + semihosting `SYS_EXIT`), and `x86_64-pvh` (IDT `#UD` vector 6 + `isa-debug-exit`). Under `mantle test --host [--filter <substr>] [--timeout <secs>]`, `@test` and `@test(should_trap)` execute natively on the host CPU with POSIX signal recovery (`SIGILL`/`SIGTRAP`/`SIGFPE`/`SIGABRT`/`SIGBUS`/`SIGSEGV` + `sigsetjmp`/`siglongjmp`) and identical `file:line` / `TRAP` / `NO_TRAP` reporting. `@test(should_trap)` passes only if the test triggers a trap (`NO_TRAP` otherwise).
- **`E0701`–`E0707` (`@linear` move-only resource handles):** Compile-time intraprocedural CFG definite-consumption checking for `@linear` structs and enums (plus generic containers like `Option<PhysFrame>` and `Result<PhysFrame, E>` instantiated with linear arguments) with zero borrow checker, zero lifetime annotations, and zero runtime drop glue (emits identical LLVM IR to a normal struct):
  - **`E0701`:** Concrete `struct`/`enum` (or generic aggregate with a concrete linear field) containing a linear field/variant must explicitly declare `@linear`.
  - **`E0702`:** Linear types are rejected in `static`/`static mut` globals, `extern`/`extern "C"` FFI signatures and `extern "C" fn(...)` pointers, `MaybeUninit<T>`, fixed-size arrays `[T; N]` / `[val; N]`, `as` casts, `==`/`!=` comparisons, and `asm` operands.
  - **`E0703`:** Use-after-move, double move, moving a linear variable already scheduled for consumption by `defer`, or a `defer` borrowing a linear variable that was moved before scope exit (checked in LIFO order).
  - **`E0704`:** Unconsumed linear variable or parameter at block end, `return`, `?`, `break`, or `continue`; discarded linear expression result; discarding a linear field/payload with `_`; or borrowing a temporary linear rvalue (`alloc_frame().paddr()`).
  - **`E0705`:** Overwriting a live or `defer`-reserved mutable linear variable, overwriting a linear struct field, or assigning a linear value through a pointer/slice/indexed place.
  - **`E0706`:** Branch-inconsistent consumption across `if`/`match`/`&&`/`||`/`wait or`, or consuming/initializing an outer linear variable inside a loop condition or body without restoring its state before the next iteration.
  - **`E0707`:** Moving a linear value out of a pointer dereference (`*p`), slice/array index, `for` iteration, or struct field projection (`s.field` — destructure with `let Struct { ... } = s;` instead, honoring `pub` encapsulation `E0085`).
- **`E0710`–`E0714` (User-defined static call-graph effects):** Zero-runtime-cost user-extensible exclusion (`@effect(E)` / `@forbid(E)`) and capability/context (`@requires(R)` / `@provides(R)`) checking across direct calls, transitive call chains, `impl` methods, monomorphized generics, scoped `@provides(...) @forbid(...) { ... }` blocks, and effect-typed function pointers (`@forbid(...) @requires(...) fn(...)`), emitting byte-for-byte identical LLVM IR and `.stack_sizes`:
  - **`E0710`:** Reserved built-in effect names (`irq_safe`, `no_fp`, `no_alloc`, `alloc`) or empty effect lists in `@effect(...)` / `@forbid(...)` / `@requires(...)` / `@provides(...)`.
  - **`E0711`:** Contradictory or invalid declarations: combining `@effect(E)` with `@forbid(E)` or `@requires(R)` with `@provides(R)` on the same function, `@requires(...)` on root functions (`@entry`/`@irq`/`@task`/`@test` — use `@provides(...)`), or `@provides(...)` on bodyless `extern fn`.
  - **`E0712`:** A `@forbid(E)` function or `@forbid(E) { ... }` block calls a callee that performs `E` directly or transitively (reporting the transitive call chain), calls a callee performing an unconstrained indirect call, or invokes a function pointer lacking `@forbid(E)`.
  - **`E0713`:** Calling a `@requires(R)` function/method, `@requires(R) fn(...)` pointer, monomorphized generic inferring `R`, or `@requires(R) const fn` in a static initializer without `R` active via caller `@requires(R)`, `@provides(R)`, or an enclosing `@provides(R) { ... }` block.
  - **`E0714`:** Function pointer custom effect mismatch: converting a function performing `E` (directly, transitively, or via unconstrained indirect call) to `@forbid(E) fn(...)`, erasing `@requires(R)` (including inferred `@requires` on monomorphized generics), or unsound narrowing/erasure between function pointer types (`E_forbid ⊆ A_forbid` and `A_req ⊆ E_req`).
- **`E0801` (Host-mode hardware-only guardrails under `--host`):** When compiling with `mantle test --host`, `mantle build --host --format obj`, or `mantle check --host`, bare-metal-only constructs that cannot execute on a hosted OS are rejected with exact `file:line` diagnostics: `mmio` register reads/writes/bitfield accesses, inline `asm(...)`, `@naked` functions, `@irq` interrupt handlers/vector tables, `cpu_wait()`, `tlb_invalidate`/`tlb_invalidate_addr`, and bare-metal `extern symbol` linker addresses. Pure-logic `core/` modules (`Ring`, `Slab`, `Arena`, `Option`, `Result`, `BufWriter`, `SpinLock`/`IrqSpinLock`, `VirtQueue`, atomics, `@linear`, custom static effects, checked math, slices) compile and run natively on the host without bare-metal linker scripts or bare-metal ELF audits (all bare-metal audits remain 100% unchanged for normal builds/tests).

---

## 4. Static Stack-Depth Verification

Bare-metal targets have no OS guard page—overflowing the stack silently corrupts memory. Mantle verifies stack bounds in two stages:

### Stage A — Compile-Time Call-Graph Cycle Check (`E0401`)
During semantic analysis, Mantle builds the static call graph and rejects direct (`f -> f`) or mutual (`a -> b -> a`) recursion by default.

To opt in explicitly, stack `@allow(recursion)` (or bounded `@allow(recursion; max_depth = N)`):

```rust
@allow(recursion; max_depth = 16)
fn walk(depth: u64) -> u64 { ... }
```

Using `@allow(...)` keeps every safety escape hatch visually distinct and easy to audit with `grep '@allow('`.

### Stage B — Post-Link Exact `.stack_sizes` Budget Check
During `mantle build`:
1. `clang` compiles with `-fstack-size-section`, emitting exact machine stack frame byte sizes for every function.
2. `ld.lld --gc-sections` merges surviving entries into a non-alloc `.stack_sizes` section (0 bytes of target RAM) with resolved function addresses.
3. Mantle's pure-Rust ELF32/ELF64 auditor (`src/stack_audit.rs`) maps `.stack_sizes` to `.symtab`, walks the call graph from `@entry` and `@irq` roots (connecting `asm` `tail`/`call` targets such as `_start -> kmain`), multiplies bounded recursive cycles by `max_depth`, and computes **preemptive worst-case stack depth**:
   - `total = main_worst + sum over distinct @irq priority levels of max(hw_frame + irq_worst)`
   - Handlers at the same priority level (including plain `@irq`, default priority `0`) take `max(...)`; handlers at distinct `@irq(priority = N)` levels sum to account for nested preemption.
   - Includes target hardware/trampoline exception frame pushes (`36 B` on `arm-cortex-m0+`/`m4`/`m33` for the 32 B basic frame + 4 B `STKALIGN`, `108 B` on `arm-cortex-m4f`, `208 B` on `aarch64-qemu-virt` for the `VBAR_EL*` context-save trampoline, `160 B` on `x86_64-pvh` for the 40 B hardware frame + 120 B 15-GPR `iretq` trampoline, and `0 B` on `riscv64`/`riscv32` where LLVM's interrupt prologue already accounts for saved registers in `.stack_sizes`).
   - Fails the build with a layered trace if worst-case stack usage exceeds the board/manifest `stack` size:

```text
stack budget exceeded: worst-case preemptive stack requires 1168 bytes, budget is 768 bytes
  main path (576 B): _start (0 B) -> kmain (576 B)
  + @irq [priority 0] (+592 B): timer_isr (592 B)
```

---

## 5. Zero Hidden Runtime Calls Audit

All emitted LLVM functions carry `nounwind nobuiltin`, `clang` runs with `-ffreestanding -fno-builtin -nostdlib`, and array repeat initializers lower to explicit MIR loops rather than aggregate copies.

After linking, Mantle inspects the ELF64 `.symtab` and fails the build if:
- Any undefined external symbol (`SHN_UNDEF`) remains.
- Any banned runtime helper (`memcpy`, `memset`, `memmove`, `memcmp`, `bcmp`, `__muldi3`, `__divdi3`, `__udivdi3`, `__moddi3`, `__umoddi3`, soft-float helpers, ARM `__aeabi_*` helpers, or `__atomic_*` libcalls) appears in the binary.
