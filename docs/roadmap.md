# Mantle Roadmap & Gap Tracker

This document tracks Mantle's post-v1 phases for scaling from single-core MCU firmware to multi-core SoCs, microkernels, cloud unikernels, DPDK-style I/O engines, and hardware control planes. Every item must earn its keep under Mantle's core thesis: **static bare-metal safety without a borrow checker, zero hidden runtime calls, hardware-first ergonomics, purpose-driven minimalism, and a fast zero-dependency pure-Rust compiler**.

---

## Phase 1 — The Abstraction Core

Unlock zero-cost reusable data structures, safe encapsulated wrappers (`Ring<T, N>`, `Slab<T, N>`, `SpinLock<T>`, `UserPtr<T>`, `Option<T>`, `Result<T, E>`), and clean error propagation—without a trait solver and while preserving 100% exact `.stack_sizes`, effect, and IRQ-race audits.

- [x] **Module & field visibility (`export`)**
  - Add `export` modifier on top-level declarations (`export fn`, `export struct`, `export enum`, `export type`, `export const`, `export static`, `export mmio`), inherent `impl` methods (`export fn`), and struct fields (`export field: T`), symmetric with `import`.
  - Default cross-module visibility: items and fields without `export` are private to their defining module when accessed across imports; all items and fields remain directly accessible inside the defining module.
  - Enables invariant-enforcing zero-cost wrappers (`Ring<T, N>`, `SpinLock<T>`, `UserPtr<T>`, `PhysAddr`) in library code without redundant compiler magic.
  - Update `mantle fmt` and `mantle lsp` (completions, hover, diagnostics) to preserve and enforce `export`.
- [x] **Minimal monomorphized generics (`struct`, `enum`, `impl`, `fn` with type & `const N: usize` params)**
  - Parametric (opaque `T`, no trait solver) generic parameters on `struct`, `enum`, `impl`, and `fn` (e.g. `struct Ring<T, const N: usize>`, `enum Option<T>`, `enum Result<T, E>`, `fn dma_sync<T>(buf: []volatile T)`).
  - Full compile-time `const` expression support for `const N: usize` in array lengths (`[T; N]`), `static_assert(...)` invariants (e.g. power-of-two ring checks), and `size_of(T)` / `align_of(T)`.
  - Split generic template declarations from instantiated concrete `StructId`/`EnumId`/`FnId` in `src/sema.rs` with on-demand monomorphization, deterministic mangled MIR/LLVM symbols, and a monomorphization recursion-depth limit against infinite type expansion.
  - Support argument-inferred generic calls plus unambiguous explicit instantiation syntax in expressions (e.g. `foo::<T>(...)`).
  - Conditional/inferred effect compatibility on monomorphized generic methods so generic containers (e.g. `Ring<u8, 64>` vs `Ring<f32, 16>`) work seamlessly inside `@irq_safe` / `@no_fp` code without duplicating methods or violating `E0304`.
  - Preserve zero hidden runtime calls, zero-`memset` repeat loops, and exact `.stack_sizes` / `E0401` / `E0601` precision for every instantiation.
- [ ] **Uninitialized & zeroed generic storage (`MaybeUninit<T>`)**
  - Built-in zero-overhead `MaybeUninit<T>` wrapper matching `T`'s size and alignment with `uninit()`, `zeroed()`, `write(val: T)`, `assume_init()`, and `as_ptr()` / `as_mut_ptr()`.
  - Enables constructing `Ring<T, const N>`, `Slab<T, const N>`, and DMA descriptor queues for opaque `T` without needing a `Default` trait or wasting cycles zeroing large uninitialized backing buffers.
  - Support constant `MaybeUninit::uninit()` / `zeroed()` in `static mut` initializers (lowering to LLVM `zeroinitializer` in `.bss` with 0 image bytes).
- [ ] **Lightweight error propagation (`?`)**
  - Postfix `?` operator on `Result<T, E>` / `Option<T>` (zero exceptions, zero unwinding, no `From` trait solver): propagates `Err(e)` / `None` via early return and unwraps `Ok(v)` / `Some(v)`.
  - Composes cleanly with lexical `defer` (LIFO cleanup on early error return) and `critical { ... }` (restoring interrupt state before returning).
  - Compile-time diagnostic when `?` is used in a function with an incompatible return type or mismatched error type.

---

## Phase 2 — Systems, SMP & DMA Foundations

Bridge from single-core MCUs to multi-core SoCs, DPUs, and non-coherent DMA hardware with explicit memory orderings, pragmatic SMP semantics, real `@no_alloc` enforcement, and declarative multi-region memory maps.

- [ ] **Explicit atomic memory orderings & `cpu_relax()` intrinsic**
  - Support explicit memory orderings (`Relaxed`, `Acquire`, `Release`, `AcqRel`, `SeqCst`) on `Atomic*` operations while preserving safe defaults (`Acquire` load, `Release` store, `AcqRel` RMW/CAS).
  - Reject invalid orderings at compile time (e.g. `Release`/`AcqRel` on loads, `Acquire`/`AcqRel` on stores) and lower directly to exact LLVM atomic orderings with zero runtime libcalls.
  - Add portable `cpu_relax()` intrinsic lowering to target spin-wait hints (`pause` on x86_64 and RISC-V `zihintpause`, `yield` on ARM/AArch64) for spinlocks and polling loops.
- [ ] **SMP awareness (`[target] smp = true`) & `@per_core` statics**
  - Add optional `smp = true` setting in `[target]` (`mantle.toml`) so the compiler knows code may execute concurrently across multiple cores/harts.
  - Under `smp = true`, stop treating bare `critical { ... }` (local-core IRQ masking) as sufficient synchronization for global shared `static mut`s—guiding callers to atomics, `SpinLock<T>` / `IrqSpinLock<T>`, or `@per_core`.
  - Add `@per_core` attribute for core-local `static mut` storage (dedicated `.percpu` section indexed via target core pointer / hart ID), preserving local-core `critical { ... }` and Policy 2 `E0601` race checking per core.
- [ ] **Enforce `@no_alloc` across the call graph**
  - Activate compile-time `E0303` propagation for Mantle's existing `@no_alloc` effect (alongside `@irq` / `@irq_safe`, which imply `@no_alloc`).
  - Support an explicit `@alloc` boundary on opt-in pool/arena allocation methods so higher-level subsystems can use bounded `Arena` / `Slab<T, N>` handles while real-time and IRQ paths stay statically allocation-free.
- [ ] **Multi-region declarative `[memory]` layouts & `mantle size` accounting**
  - Extend `[memory]` in `mantle.toml` (`src/project.rs`, `src/layout.rs`) beyond fixed `flash`/`ram` to support arbitrary named regions (e.g. `tcm`, `dma`, `sram`, `bar`) with `origin`, `length`, permissions, and optional `noload` / section routing.
  - Auto-generate `MEMORY {}` / `SECTIONS {}` rules and `__<region>_start` / `__<region>_end` linker symbols (validated against `extern symbol` `W0003`).
  - Report per-region usage and linker overflow checks in `mantle size` (human-readable and `--json`).
- [ ] **Hardware cache-maintenance intrinsics**
  - Add built-in DMA/JIT cache intrinsics (`dcache_clean`, `dcache_invalidate`, `dcache_clean_invalidate`, `icache_invalidate`).
  - Lower cleanly per target (`dc cvac`/`ivac`/`civac` + `ic ivau` on AArch64, `cbo.clean`/`inval`/`flush` + `fence.i` on RISC-V, `clflush`/`clflushopt` on x86_64, explicit no-op on hardware-coherent targets) with zero hidden runtime calls.

---

## Phase 3 — Dynamic Dispatch & Multi-Stack Kernels

Enable heterogeneous runtime driver tables, C FFI callbacks, and preemptive multi-task schedulers while keeping Mantle's whole-program static safety guarantees intact.

- [ ] **Effect-typed function pointers (`fn(...) -> R`)**
  - Add first-class function pointer types carrying Mantle effects (`fn(u32) -> bool`, `@no_fp fn(u32)`, `@irq_safe fn(u32)`) plus C-ABI function pointers for `extern "C"` callbacks.
  - Enforce sound effect subtyping/widening (`@irq_safe fn(...)` → `@no_fp fn(...)` → `fn(...)`) and `E0303` checking at indirect call sites.
  - Support function pointers in structs (driver vtables), arrays (dispatch tables), parameters, and `static` tables (emitted cleanly into `.rodata`).
- [ ] **Sound whole-program static analysis for indirect calls**
  - Default to **closed address-taken target sets**: track all address-taken functions in MIR and link each indirect call site to matching concrete targets (filtered by signature, effects, and nominal/vtable group where applicable).
  - Keep all four Mantle static analyses sound across indirect calls with zero annotation noise:
    - Exact `.stack_sizes` worst-case stack budgeting (`src/stack_audit.rs`)
    - Compile-time cycle/recursion detection including indirect recursion (`E0401`)
    - Policy 2 cross-context IRQ race detection (`E0601`)
    - `wait` volatile-dependency (`E0201`) and `critical` unbounded-`wait` (`E0603`) checks
  - Optional `@stack(N)` cap on function pointer types (verified post-link against `.stack_sizes` at address-taken conversion sites) strictly as an opt-in contract for `extern "C"` callbacks or breaking overly conservative merged sets—never required by default across `-O0`/`-O2`/multi-arch builds.
- [ ] **Multi-root / per-task stack auditing**
  - Extend `src/stack_audit.rs` beyond a single global `@entry` budget to audit multiple independent stack roots (e.g. `@task(stack = "8K")` or per-task / per-core stack budgets).
  - Prevent task spawners (`spawn(entry: fn() -> !, ...)`) from falsely charging a spawned task's stack onto the caller's stack; audit each task root (and shared vs dedicated IRQ stacks) against its own declared budget.
  - Surface per-task stack trees and budgets in `mantle size` and `mantle lsp` inlay hints.

---

## Phase 4 — Flagship Cloud-Unikernel Target & Ecosystem

Deliver a millisecond-booting `x86_64` unikernel target (QEMU + Firecracker) and a minimal, auditable package & `core` library story written once in final idiomatic Mantle.

- [ ] **First-class `x86_64` PVH / Firecracker unikernel target (`x86_64-pvh`)** *(orthogonal to Phases 1–3; can be pulled forward anytime)*
  - Add `x86_64-pvh` board profile emitting `XEN_ELFNOTE_PHYS32_ENTRY` so the linked ELF boots directly under both `qemu-system-x86_64 -kernel` and Firecracker / Cloud Hypervisor with zero BIOS/GRUB/ISO.
  - Implement turnkey non-naked `@entry` `__mantle_reset` startup (32-bit protected mode → identity-mapped 2 MiB paging → 64-bit long mode, minimal GDT, `.bss` zeroing, 16-byte-aligned `__stack_top`, jump to entry).
  - Auto-generate 256-entry IDT + `iretq` context-save trampolines for `@irq(vector = ...)` with accurate `irq_hw_frame_bytes` accounting in `.stack_sizes`.
  - Support headless `mantle run` and `mantle test` on `x86_64-pvh` (COM1 serial output, `isa-debug-exit` clean shutdown, fault recovery for `@test(should_trap)`).
  - Add reference `examples/hello_unikernel.mantle` demonstrating verified millisecond boot.
- [ ] **Lightweight packages in `mantle.toml`**
  - Add minimal `[dependencies]` support for local `path` and pinned `git` packages with deterministic resolution and a simple lockfile (preserving Mantle's zero-external-crate pure-Rust compiler).
  - Support package-scoped imports honoring `export` visibility boundaries across `mantle check`, `mantle build`, `mantle test`, `mantle fmt`, and `mantle lsp`.
- [ ] **Zero-bloat `core` & reference driver library**
  - Provide a tiny, auditable, zero-hidden-runtime-call `core` library built with Phases 1–3 primitives:
    - `Option<T>`, `Result<T, E>`, `Ring<T, const N>`, `Slab<T, const N>`, `Arena`, `SpinLock<T>`, `IrqSpinLock<T>`, `PhysAddr` / `VirtAddr` / `UserPtr<T>`.
    - Stack-bounded, allocation-free formatting/logging helpers (zero hidden libc/runtime calls).
    - Reference hardware/virtual drivers (VirtIO queues, PCIe ECAM enumeration, virtio-net/virtio-blk/NVMe building blocks) verified under `mantle test`.
