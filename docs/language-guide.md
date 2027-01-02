# Mantle Language Guide

This guide covers the Mantle syntax and semantics implemented in the current compiler (`src/`). Source files use the `.mantle` extension.

---

## 1. Types

### Primitives & Hardware Floating Point
- **Unsigned integers:** `u8`, `u16`, `u32`, `u64`, `usize` (64-bit on `riscv64`/`aarch64`, 32-bit on `arm-cortex-m4`)
- **Signed integers:** `i8`, `i16`, `i32`, `i64`, `isize`
- **Optional hardware floats:** `f32`, `f64` — enabled **only** on hardware-FPU board profiles (`riscv64-qemu-virt-fp`, `aarch64-qemu-virt`, and `arm-cortex-m4f` for single-precision `f32` only) and rejected on non-FPU targets or inside `@no_fp` / `@irq` / `@irq_safe` functions (`E0304`). Non-naked `@entry` automatically enables the hardware FPU (`mstatus.FS`/`sstatus.FS`, `CPACR_EL1`/`CPTR_EL2`, or `SCB->CPACR`) in `__mantle_reset`.
- **Core scalars:** `bool`, `()` (unit), `!` (never / diverging)
- **Type aliases:** `type PhysAddr = usize;` (works across import namespaces; cycles rejected with `E0038`).

On 32-bit targets (`arm-cortex-m4`, `arm-cortex-m4f`), 64-bit integer `/` and `%` are rejected at compile time (`E0608`) to prevent hidden `__aeabi_uldivmod` libcalls.

Arithmetic operators (`+`, `-`, `*`, `+=`, `-=`, `*=`, unary `-`) trap via `@llvm.trap()` (single hardware trap instruction, zero runtime calls) on integer overflow, as do `/` and `%` on division by zero or signed `INT_MIN / -1`, and `<<` / `>>` on shift amounts `>= bitwidth` (or negative signed shifts; constant out-of-range shifts fail at compile time with `E0503`). Use explicit wrapping or saturating operators when wrap-around or clamping is intended:
- **Wrapping (two's-complement):** `+%`, `-%`, `*%`, `+%=`, `-%=`, `*%=` (e.g., timer deltas `now -% start` or ring-buffer indices)
- **Saturating (clamped to min/max):** `+|`, `-|`, `*|`, `+|=`, `-|=`, `*|=`, e.g., PWM duty cycles or sensor counters

Implicit narrowing or widening is rejected; convert explicitly with `as`:

```rust
let byte: u8 = (value & 0xff) as u8;
let wide: u64 = byte as u64;
```

Untyped integer literals (`42`, `0x1000_0000`, `0b1010_0101`, `0o755`, `'A'`, `'\n'`) coerce to their contextual integer type and are range-checked against it.

### Slices, Sub-Slicing & String Literals
- Slices: `[]const T`, `[]T`, `[]volatile T`, and `[]const volatile T`, represented as `{ ptr, len: usize }`. Mutable slices implicitly widen to `const` (preserving `volatile`).
- String literals (`"hello from mantle\n"`) have type `[]const u8` stored in `.rodata` (no implicit NUL terminator).
- Access length with `s.len`, index with `s[i]`, iterate with `for b in s { ... }`, and sub-slice arrays, slices, or raw pointers with `buf[lo..hi]`, `buf[..hi]`, `buf[lo..]`, or `buf[..]` (pointer slicing requires an explicit upper bound `ptr[lo..hi]`).
- Literal array indices and sub-slice bounds against `[T; N]` are checked at compile time (`E0502`); dynamic out-of-bounds array/slice indexing and sub-slicing trap via `@llvm.trap()` (single target trap instruction, zero runtime calls). Raw pointer indexing (`ptr[i]`) remains unchecked.

### Function Pointers (`fn(...) -> R`)
- First-class effect-typed function pointers: `fn(A, B) -> R`, `@no_fp fn(...)`, `@no_alloc fn(...)`, `@irq_safe fn(...)`, `@forbid(e1, ...) fn(...)`, `@requires(r1, ...) fn(...)`, `@stack(N) fn(...)`, and `extern "C" fn(...)`.
- Sound effect subtyping:
  - Built-in effects (`E0303`): `@irq_safe fn(...)` widens to `@no_fp fn(...)` / `@no_alloc fn(...)` / `fn(...)`.
  - User-defined effects (`E0714`): `@forbid(...)` is covariant (`@forbid(a, b) fn(...)` widens to `@forbid(a) fn(...)` / `fn(...)`) and `@requires(...)` is contravariant (`fn(...)` widens to `@requires(sched_lock) fn(...)`, while erasing `@requires(...)` is rejected).
- Supports static vtables and dispatch tables in `.rodata` (`static OPS: Ops = Ops { apply: my_fn };`, `static TABLE: [fn(u32) -> u32; 2] = [f1, f2];`), indirect calls (`cb(x)`, `ops.apply(x)`, `TABLE[i](x)`), and `fn_ptr as usize` casts.
- By default, Mantle analyzes indirect calls against the closed set of signature- and effect-compatible address-taken functions, keeping `.stack_sizes`, `E0401`, `E0601`, and `E0201` sound with zero annotation tax. Opt-in `@stack(N)` caps are verified post-link against `.stack_sizes`.

### Pointers (`*const T`, `*T`, `*volatile T`, `*const volatile T`) & Linker Symbols
- Take addresses with `&place` (`*const T`) and `&mut place` (`*T`, requires mutable base); dereference with `*p`.
- Mutable pointers implicitly widen to `const` (preserving `volatile`). Auto-deref field access (`p.field`) works on `*Struct` / `*volatile Struct`, and element indexing (`p[i]`) works on all pointer types.
- **Volatile DMA pointers & slices:** Reads/writes through `*volatile T` or `[]volatile T` always emit LLVM `load volatile` / `store volatile`, satisfy `wait <cond>;`, preserve `volatile` when taking `&p.field`, and cannot silently coerce to non-volatile pointers/slices (`E0073`).
- Pointer casts use explicit `as` (`*T` ↔ `*volatile U`, `*T` / `*const T` ↔ `usize`; `[]T as []volatile T`).
- Taking `&` of an `mmio` block or register is a compile error (`E0114`), and directly returning `&local` or `local[..]` is rejected (`E0501`).
- **Linker address symbols (`extern symbol`):** Declare linker-script boundary markers with `extern symbol __bss_start;`, `extern symbol __bss_end;`, or `extern symbol __stack_top;` (always unmangled). Each `extern symbol` evaluates directly to its link-time `usize` address—eliminating the C/Rust footgun of accidentally dereferencing a boundary symbol like `__stack_top` (which points past the end of RAM). Taking `&` or mutating an `extern symbol` is rejected (`E0119`). When using Mantle's auto-generated linker script (without `--linker-script` or `--link-obj`), declaring a symbol name not emitted by `link.ld` produces a compile-time warning (`W0003`).
- **External data variables (`extern static`):** Reserve `extern static` / `extern static mut` for actual typed variables defined in external C or assembly objects (e.g., `extern static SYSTEM_CORE_CLOCK: u32;`).

### Fixed-Size Arrays (`[T; N]`) & Const Expressions
Fixed-size stack arrays have compile-time length `N >= 1`, which may be any compile-time constant expression (named `const`, arithmetic, `size_of(T)`, etc.) in both `[T; N]` types and `[val; N]` repeat counts:

```rust
const RING_LEN: usize = 4 * 16;
let digits: [u8; 4] = ['0', '1', '2', '3'];
let mut buf: [u8; RING_LEN] = [0; RING_LEN];
buf[0] = digits[2];
let n: usize = buf.len;

for b in digits {
    uart_putc(b);
}
```

Repeat initializers (`[val; N]`) lower to an explicit in-place MIR loop rather than an aggregate copy, guaranteeing zero hidden `memset`/`memcpy` runtime calls even for large arrays.

### Structs (`struct`), `@packed`, `@align(N)`, `@transparent`, `@linear`, `@big_endian`/`@little_endian`, `@bitfield(T)`, `impl` Methods, & Layout Introspection
All structs preserve declared field order with natural C alignment and padding by default (no `@repr(C)` needed). Flat layout attributes refine packing, alignment, ABI transparency, byte order, and bitfields:

```rust
@packed
@big_endian
struct FrameHeader {
    kind: u8,
    len: u16,
}

@align(64)
struct Descriptor {
    addr: u64,
    flags: u32,
}

@transparent
struct PhysAddr {
    raw: usize,
}

@bitfield(u32)
struct DmaCtrl {
    enable: bit 0,
    irq_en: bit 1,
    burst: bits 4..=7,
    len: bits 16..=31,
}

impl Descriptor {
    fn new(addr: u64) -> Self {
        return Descriptor { addr: addr, flags: 0 };
    }
    fn is_ready(&self) -> bool {
        return self.flags != 0;
    }
    fn mark_ready(&mut self) {
        self.flags = 1;
    }
}

static_assert(size_of(Descriptor) == 64);
static_assert(align_of(Descriptor) == 64);
static_assert(offset_of(Descriptor, flags) == 8);
static_assert(size_of(PhysAddr) == size_of(usize));
```

- Every field must be supplied in regular struct literals (no partial initialization).
- Regular `struct` declarations guarantee C declaration-order layout with natural alignment and padding by default.
- `@packed` emits a packed LLVM struct (`<{ ... }>`) with alignment `1` and no inter-field or tail padding (cannot combine with `@align(N)` where `N > 1`).
- `@align(N)` (power-of-two `N`, `E0027`) enforces minimum alignment on `struct` and `static` declarations.
- `@transparent` on a single-field non-zero-sized `struct` lowers directly to its inner field's LLVM type and calling-convention ABI (zero-cost newtype wrappers, including across `extern "C"` boundaries; cannot combine with `@packed`, `@align(N)`, `@bitfield(T)`, `@big_endian`, or `@little_endian`).
- `@big_endian` / `@little_endian` specify explicit wire/storage byte order on `struct` declarations (combinable with `@packed`, `@align(N)`, and `@bitfield(T)`; mutually exclusive with each other). Multi-byte fixed-width integer fields (`u16`–`u64`, `i16`–`i64`, fixed-width unit enums, and arrays of them) are automatically byte-swapped (`@llvm.bswap.*`) on read/write and in static initializers whenever the struct's endianness differs from the target's native byte order. Only fixed-width integers, `bool`, fixed-width unit enums, arrays, and endian-annotated (or byte-only) nested structs are permitted as fields, and taking `&` / `&mut` or slicing multi-byte fields inside an endian-annotated struct is rejected (`E0014`) so byte order cannot be silently stripped.
- `@bitfield(u8|u16|u32|u64)` defines an in-memory bitfield struct backed by a single integer word (`.raw` accesses the underlying word; `.field` reads/writes bitfields while preserving `*volatile` semantics for DMA descriptors).
- `impl Struct { ... }` and `impl Enum { ... }` define inherent methods (`self`, `&self`, `&mut self`, or associated functions like `Struct::new(...)`) with automatic borrowing on `val.method(...)` and full call-graph/effect/IRQ-race/`.stack_sizes` checking. Calling an immutable `&self` method on a temporary rvalue (e.g. `rr.find("x").as_u64()` or `make_outer().inner().val()`) automatically materializes the rvalue into an immutable temporary stack slot (while preserving volatile/`wait` propagation and `E0073` volatile-place guards); `&mut self` still requires an addressable mutable place (`E0061`).
- **Large aggregate return optimization (`sret` + in-place construction):** Internal Mantle functions returning aggregates larger than two machine words (> 16 B on 64-bit, > 8 B on 32-bit) automatically lower via a hidden caller-allocated `sret` destination pointer with in-place constructor/NRVO lowering and explicit loop copies (zero stealth `memcpy`/`memset` and zero giant SSA copies), while preserving standard C-ABI signatures on `extern "C"`, `@no_mangle`, and address-taken functions.
- **Minimal monomorphized generics (`<T, const N: usize>`):** `struct`, `enum`, `type`, `impl`, and `fn` support parametric (opaque `T`, zero trait solver) type parameters and `const N: usize` parameters (usable in `[T; N]`, `static_assert`, and expressions). Generic calls and enum constructors infer arguments from call operands or expected types, with explicit turbofish (`foo::<u32>(x)`, `Option::<u8>::None`, `Ring::<u8, 64>::new()`) when needed. Every concrete instantiation is monomorphized to zero-cost native MIR with conditional `@no_fp`/`@irq_safe` effect inference and exact `.stack_sizes` / `E0401` / `E0601` checking (`E0039` on arity/kind/inference errors).
- **Uninitialized / zeroed generic storage (`MaybeUninit<T>`):** Built-in zero-overhead wrapper with identical size and alignment to `T`. Supports `MaybeUninit::uninit()`, `MaybeUninit::zeroed()`, `.write(val: T)`, `.assume_init() -> T`, `.as_ptr() -> *const T`, and `.as_mut_ptr() -> *T`. `[MaybeUninit::uninit(); N]` emits zero runtime initialization instructions, and `static mut` `MaybeUninit` buffers lower to `zeroinitializer` in `.bss` (0 image bytes)—enabling generic `Ring<T, const N>` and `Slab<T, const N>` containers without a `Default` trait.
- Compile-time layout builtins `size_of(T)`, `align_of(T)`, `offset_of(S, field)` return target-accurate `usize` constants, and `static_assert(cond[, "msg"])` validates compile-time invariants at top level or inside functions (`E0504`).
- **Struct destructuring (`let Struct { ... } = expr;`):** Unpacks all fields of a struct into local bindings (`let Point { x, y: mut py } = p;`, `let PhysFrame { paddr: _ } = self;`, `let Self { ... } = self;`, `let ns.Type { ... } = val;`, or `let BitfieldStruct { raw } = bf;`), respecting `pub` field visibility (`E0085`).

### Move-Only Linear Handles (`@linear`)
Annotate `struct` or `enum` declarations (including generic structs/enums and `@transparent` wrappers) with `@linear` to enforce **compile-time must-consume-once semantics** for bare-metal resource handles (`PhysFrame`, `DmaBuf`, `SpinLockGuard<T>`, `IrqGuard`, `CapToken`) with **zero** borrow checker, **zero** lifetime annotations, **zero** runtime drop glue, and LLVM IR identical to a normal struct:

```rust
@linear
@transparent
pub struct PhysFrame {
    paddr: usize, // private: callers outside this module cannot destructure directly (E0085)
}

impl PhysFrame {
    pub fn alloc(paddr: usize) -> Self {
        return PhysFrame { paddr: paddr };
    }
    pub fn paddr(&self) -> usize {
        return self.paddr;
    }
    pub fn free(self) {
        let PhysFrame { paddr } = self; // consumes `self` inside its defining module
        release_page(paddr);
    }
}

@linear
pub struct SpinLockGuard<T> {
    lock: *const AtomicBool,
    data: *T,
}

impl<T> SpinLockGuard<T> {
    pub fn write(&mut self, val: T) {
        *self.data = val;
    }
    pub fn unlock(self) {
        let SpinLockGuard { lock, data: _ } = self;
        lock.store(false, Order::Release);
    }
}

fn update_shared(lock: *const AtomicBool, data: *u64) -> Result<(), u32> {
    let mut g = acquire_guard(lock, data);
    defer g.unlock();       // schedules consumption on normal exit, `return`, `?`, `break`, `continue`
    let f = try_alloc()?;   // on Err, `defer g.unlock()` runs automatically
    defer f.free();
    g.write(f.paddr() as u64); // `&mut self` / `&self` borrows remain valid while `defer` is pending
    return Result::Ok(());
}
```

- **Containment & generics (`E0701`):** Any non-generic `struct` or `enum` (or generic aggregate with a concrete linear field) containing a linear type must explicitly declare `@linear`. Generic containers such as `Option<PhysFrame>` and `Result<PhysFrame, E>` automatically inherit linearity when instantiated with a linear type argument.
- **Forbidden contexts (`E0702`):** Linear values cannot live in `static`/`static mut` globals, cross `extern`/`extern "C"` FFI or `extern "C" fn(...)` boundaries, be wrapped in `MaybeUninit<T>`, be stored in fixed-size arrays `[T; N]` / `[val; N]`, be cast with `as`, be compared with `==`/`!=`, or be passed as inline `asm` operands.
- **Move-only & must-consume-once (`E0703`–`E0707`):** Passing/returning/assigning/matching/destructuring a linear value moves it; any later use before re-initialization fails (`E0703`). Live linear locals, parameters, and unused linear expressions cannot leak at block end, `return`, `?`, `break`, or `continue` (`E0704`), cannot be overwritten while live (`E0705`), must agree across `if`/`match`/`&&`/`||`/loop iterations (`E0706`), and cannot be moved out of `*ptr`, slices, `for`, or struct field projections (`E0707` — use `let Struct { ... } = val;`).
- **Borrowing & `defer`:** Taking `&x`/`&mut x`, calling `&self`/`&mut self`, or reading/mutating non-linear fields borrows without consuming. `defer consume(x);` reserves `x` for scope-exit consumption in LIFO order: `&x`/`&mut x` borrows remain allowed before scope exit, while moving or overwriting `x` again is rejected (`E0703`/`E0705`). Borrowing a temporary linear rvalue (e.g. `alloc_frame().paddr()`) is rejected (`E0704`) because the temporary would be dropped unconsumed.

### Enums (`enum`) — Integer-Backed & Tagged Sum Types
Unit enums declare an explicit unsigned or signed integer backing type (including negative discriminants on signed backing types such as `i8`/`i16`/`i32`/`i64`/`isize`, with checked auto-increment, range validation `E0041`, and duplicate-discriminant checks `E0036`; unspecified backing types default to unsigned `u8`/`u16`), while tagged enums carry per-variant payloads lowered to `{ tag, payload }` with zero-`memcpy` explicit copies:

```rust
enum Mode: u8 {
    Off,        // 0
    Read,       // 1
    Write = 4,  // 4
    Flush,      // 5
}

pub enum ErrorCode: i32 {
    Ok = 0,
    InvalidOp = -1,
    InvalidArg = -2,
}

enum RxEvent {
    Empty,
    Byte(u8),
    Frame(FrameHeader),
}

fn handle(ev: RxEvent) -> u16 {
    return match ev {
        RxEvent::Empty => 0,
        RxEvent::Byte(b) => b as u16,
        RxEvent::Frame(hdr) => hdr.len,
    };
}
```

### Atomic Types (`AtomicBool`, `AtomicU8`, `AtomicU16`, `AtomicU32`, `AtomicU64`, `AtomicUsize`)
Built-in lock-free atomic types for sharing flags and counters with `@irq` handlers without disabling interrupts. Initialize directly with constant literals (no constructor ceremony or `mut` required):

```rust
static TICKS: AtomicU64 = 0;
static RX_READY: AtomicBool = false;
```

Methods (all accept optional trailing `Order::Relaxed` / `Order::Acquire` / `Order::Release` / `Order::AcqRel` / `Order::SeqCst` arguments; invalid orderings fail at compile time with `E0607`):
- `.load([order]) -> T` (default `Order::Acquire`; automatically counts as volatile for `wait`)
- `.store(val: T[, order])` (default `Order::Release`)
- `.swap(val: T[, order]) -> T` (default `Order::AcqRel`; atomic exchange, returns previous value)
- `.cas(expected: T, new: T[, success[, failure]]) -> bool` (default `Order::AcqRel`/`Order::Acquire`; compare-and-swap, returns `true` on swap)
- `.add(val: T[, order]) -> T`, `.sub(val: T[, order]) -> T`, `.or(val: T[, order]) -> T`, `.and(val: T[, order]) -> T` (default `Order::AcqRel`; atomic RMW on integer atomics, returns previous value)

`AtomicU64` is rejected at compile time on 32-bit targets (`arm-cortex-m4`, `E0605`) to guarantee zero hidden runtime libcalls.

### Constants (`const`) & Statics (`static` / `static mut`)
Top-level compile-time integer constants (`const`) and fixed-address globals (`static` in `.rodata`, `static mut` in `.data` or `.bss`):

```rust
const UART_BAUD_DIV: u16 = 3;

static LUT: [u8; 4] = ['0', '1', '2', '3'];          // .rodata
static mut TICKS: u64 = 0;                          // .bss (zeroinitializer)
@section(".dma")
static mut RING: [u8; 256] = [0; 256];              // custom section, 0 bytes in image
```

- `static` initializers must be compile-time constant expressions (zero runtime `.init_array` constructors). Encapsulated structs with private fields can expose `[pub] const fn` constructors (e.g. `SpinLock::new(...)`, `Ring::new()`, `RamDisk::zeroed()`) that evaluate directly at compile time into `.bss` (`zeroinitializer`) or `.data`.
- All-zero `static mut` initializers emit LLVM `zeroinitializer` so `ld.lld` places them in `.bss`.
- Optional `@section(".name")`, `@per_core` (places a static in `.percpu` for core-local SMP storage), `@no_mangle`, and `@allow(irq_race)` attributes are supported on `static` declarations.

---

## 2. First-Class `mmio` Blocks, Reusable MMIO Types, & Register Arrays

Hardware peripheral registers use `@` consistently to bind memory addresses and offsets—whether declaring a singleton peripheral, a reusable MMIO type, a compile-time `const` instance, a runtime-discovered handle, or indexed register arrays:

```rust
// Reusable MMIO type (omit `@ <addr>`)
mmio Uart {
    rbr: ro u8 @ 0x00,
    thr: wo u8 @ 0x00,
    fcr: wo u8 @ 0x02 {
        fifo_en: bit 0,
        rx_trig: bits 6..=7,
    },
    lsr: ro u8 @ 0x05 {
        data_ready: bit 0,
        tx_empty:   bit 5,
    },
}

// Compile-time instances (zero storage, compile-time alignment check)
const Uart0: Uart = Uart @ 0x1000_0000;
const Uart1: Uart = Uart @ 0x1000_1000;

// Reusable driver works with any Uart handle (compile-time or runtime `Uart @ bar_addr`)
fn uart_putc(u: Uart, c: u8) {
    wait u.lsr.tx_empty;
    u.thr = c;
}

// Singleton MMIO block & indexed register arrays (contiguous or custom `stride`)
mmio Plic @ 0x0C00_0000 {
    priority: rw [u32; 1024] @ 0x0000,               // contiguous (default stride = 4)
    pending:  ro [u32; 32]   @ 0x1000,
    ch_ctrl:  rw [u32; 8]    @ 0x3000 stride 0x14 {  // sparse stride + bitfields
        enable: bit 0,
    },
}

mmio Irq @ 0x2000_0000 {
    status: w1c u32 @ 0x00 {
        tx_done: bit 0,
        rx_done: bit 1,
    },
}
```

- Runtime-discovered handles (`let u: Uart = Uart @ bar_addr;`) check base alignment against the layout's widest register at runtime and trap via `@llvm.trap()` if misaligned.
- Register arrays support `.len` (`Plic.priority.len`), compile-time bounds checks for literal indices (`E0115`), and `@llvm.trap()` runtime bounds checks for dynamic indices (`Plic.priority[irq]`).

### Access Modes
| Mode | Read | Write | Bitfield Write |
| :--- | :--- | :--- | :--- |
| `ro` | Volatile load | Compile error (`E0101`) | Compile error (`E0101`) |
| `wo` | Compile error (`E0102`) | Volatile store | Compile error (`E0103` — no RMW on write-only) |
| `rw` | Volatile load | Volatile store | Single volatile read-modify-write |
| `w1c` | Volatile load | Volatile store | Direct volatile store of `(val & mask) << lo` (no read!) |

- Disjoint `ro` + `wo` registers at the same byte offset (like 16550 UART `rbr` and `thr` at `@ 0x00`) are allowed; overlapping same-direction offsets are rejected (`E0107`).
- `(base + offset)` must be naturally aligned to the register width (`E0106`).
- Single-bit fields (`bit k`) have type `bool`; multi-bit ranges (`bits lo..=hi`) have the register's unsigned integer type.

---

## 3. Control Flow, `match`, `defer`, `wait`, & Hardware Intrinsics

Standard statements: `let`, `let mut`, `if` / `else if` / `else` (statement or value expression), `match`, `while`, `for x in slice_or_array`, numeric range loops `for i in lo..hi` / `for i in lo..=hi` (safe even across full-width `0..=255` on `u8`), `loop`, `break`, `continue`, `return`, lexical `defer`, and compound assignments (`+=`, `-=`, `*=`, `+%=`, `-%=`, `*%=`, `+|=`, `-|=`, `*|=`, `&=`, `|=`, `^=`).

### Lexical `defer` & Error Propagation (`?`)
`defer { ... }` or `defer stmt;` schedules deterministic cleanup statements to run in LIFO order when leaving the enclosing block via fallthrough, `return` (after evaluating the return value), `?` early error return, `break`, or `continue`. `return` and `?` are forbidden inside `defer` (`E0057`).

Postfix `?` propagates errors on 2-variant tagged `Result<T, E>` (`Ok(T)` / `Err(E)`) and `Option<T>` (`Some(T)` / `None`) enums with zero exceptions or unwinding: on `Ok`/`Some` it evaluates to the unwrapped `T`; on `Err`/`None` it runs active `defer` blocks, restores active `critical` sections, and returns the error/none variant from the enclosing function (exact error-type match required, `E0079`).

```rust
fn tx_packet(u: Uart, data: []const u8) {
    cs_assert();
    defer cs_deassert();
    for b in data {
        u.thr = b;
    }
}
```

### Hardware Bit & Barrier Intrinsics
Built-in zero-overhead intrinsics emit single target instructions / LLVM intrinsics (never runtime libcalls):
- **Bit manipulation (any integer width; `bswap` requires >= 16 bits):** `clz(x)`, `ctz(x)`, `popcnt(x)`, `bswap(x)`, `bitrev(x)`, `rotl(x, k)`, `rotr(x, k)`.
- **Memory, wait/sleep, cache, & TLB intrinsics:** `fence()`, `dmb()`, `dsb()`, `isb()`, `cpu_relax()` (spin-wait hint: `pause` on x86_64/RISC-V, `yield` on ARM/AArch64), `cpu_wait()` (low-power core wait: `wfi` on RISC-V/ARM/AArch64, `hlt` on x86_64), TLB invalidation `tlb_invalidate()` / `tlb_invalidate_addr(vaddr: usize)` (`sfence.vma` on RISC-V, privilege- and SMP-aware `tlbi` + `dsb` + `isb` on AArch64, `cr3`/`invlpg` on x86_64, `dsb; isb` on Cortex-M), and DMA/JIT cache maintenance `dcache_clean(addr: usize, len: usize)`, `dcache_invalidate(addr, len)`, `dcache_clean_invalidate(addr, len)`, `icache_invalidate(addr, len)`.

### C / Assembly FFI (`extern fn`)
Declare external freestanding C or assembly routines with `extern fn` or `extern "C" fn` (always unmangled):

```rust
extern "C" fn c_crc32(ptr: *const u8, len: usize) -> u32;
extern fn asm_delay(cycles: u32);
```

Link compiled `.o` / `.a` artifacts via `--link-obj <path>` (repeatable) or `[build] extra_objects` / `libs` in `mantle.toml`.

### Exhaustive `match`
`match` works as both a statement and an expression on enums, `bool`, and integers, supporting OR patterns (`|`), integer `const` identifiers (bare `CONST` and module-qualified `ns.CONST`), inclusive ranges (`lo..=hi`, mixing literals and integer `const`s), and wildcards (`_`):

```rust
let kind: u8 = match byte {
    '0'..='9' => 1,
    'a'..='z' | 'A'..='Z' => 2,
    _ => 0,
};

let status: i32 = match op {
    OP_NOP => 0,
    abi.OP_MEM_ALLOC => 1,
    OP_MIN..=OP_MAX => 2,
    _ => -1,
};

match mode {
    Mode::Off => return,
    Mode::Read | Mode::Write => handle(mode),
    Mode::Flush => { flush_fifo(); }
}
```

- Missing enum variants, uncovered integer/bool cases (`E0091`), and duplicate/unreachable patterns (`E0092`) are compile errors.
- Integer `const` patterns enforce module `pub` visibility (`E0085`), scrutinee integer range (`E0041`), and reject non-const or non-integer identifiers (`E0093`).
- Lowers to native LLVM `switch` (jump tables / binary search), with compact range guards for wide integer ranges.

### Critical Sections (`critical { ... }`)
Use `critical { ... }` to guard multi-word `static mut` state shared with `@irq` handlers:

```rust
critical {
    RING.buf[RING.head] = c;
    RING.head = (RING.head +% 1) & 63;
}
```

- Automatically saves, disables, and restores target-native interrupt masks (`mstatus.MIE` on RISC-V M-mode, `sstatus.SIE` under `privilege = "supervisor"`, `primask` on ARM Cortex-M, `daif` on AArch64, and `rflags.IF` via `pushfq`/`cli`/`popfq` on `x86_64`) with compiler memory barriers, so nested `critical` blocks and early `return`/`break`/`continue`/`?` exits always restore prior interrupt state safely.
- Unbounded `wait` inside `critical` is rejected (`E0603`) to prevent deadlocks.

### Hardware Polling with `wait`
Use `wait <cond>;` to busy-wait on a hardware condition without empty `{}` braces, or `wait <cond> or <max_iters> { ... }` to bound the poll loop and run a recovery block on timeout:

```rust
fn uart_putc(c: u8) {
    wait Uart0.lsr.tx_empty;
    Uart0.thr = c;
}

fn try_uart_getc() -> bool {
    wait Uart0.lsr.data_ready or 10000 {
        return false;
    }
    return true;
}
```

The compiler verifies that `<cond>` evaluates to `bool` and depends on at least one volatile/MMIO read (directly or via a helper function). Spinning on a plain non-volatile variable fails at compile time (`E0201`).

Logical negation `!` works normally in any boolean expression (e.g. `wait !Dev.status.busy;`).

---

## 4. Inline Assembly (`asm`)

```rust
@entry
@naked
fn _start() -> ! {
    asm("la sp, __stack_top; tail kmain", options(noreturn));
}

fn read_hart_id() -> u64 {
    let mut hart: u64 = 0;
    asm("csrr {h}, mhartid", h = out(reg) hart);
    return hart;
}

fn atomic_add(x: u64) -> u64 {
    let mut acc: u64 = x;
    asm("addi {a}, {a}, {k}", a = inout(reg) acc, k = in(imm) 4, clobber("memory"));
    return acc;
}

// Pinned architectural registers for SBI calls or privilege-drop handoffs:
fn sbi_spec_version() -> usize {
    let mut err: usize = 0;
    let mut val: usize = 0;
    asm(
        "ecall",
        in("a7") 0x10 as usize,
        in("a6") 0 as usize,
        lateout("a0") err,
        lateout("a1") val,
    );
    return if err == 0 { val } else { 0 };
}

fn enter_supervisor(hartid: usize, dtb: usize) -> ! {
    asm("mret", in("a0") hartid, in("a1") dtb, options(noreturn));
}
```

- Named `{placeholder}` and **pinned register** operands map cleanly to CPU registers and are validated at compile time (`E0310` for invalid/conflicting pinned registers, `E0313` for unknown placeholders, `E0312` for non-constant `in(imm)`):
  - `out(reg)` defaults to **early-clobber** (`=&r`) to prevent silent output/input register aliasing; use `lateout(reg)` for `"=r"`.
  - `inout(reg)` reads and writes the same register; `in(reg)` passes a register value; `in(imm)` passes a compile-time constant immediate.
  - Pinned architectural registers (`in("a0")`, `out("a0")`, `lateout("a0")`, `inout("a0")`) bind directly to specific ABI registers for SBI/PSCI/SMC calls, syscalls, port I/O, and privilege-drop `mret`/`eret` handoffs without register-clobber hazards (e.g. `asm("mret", in("a0") hartid, in("a1") dtb, options(noreturn));`).
- Use `clobber("memory", ...)` for memory/register clobbers and `options(noreturn, nomem, pure)` for control-flow/memory options (`sideeffect` is emitted by default unless `pure` is set).
- `@naked` functions may only contain operand-free `asm(...)` statements (`E0301`).

---

## 5. Function Attributes

| Attribute | Purpose |
| :--- | :--- |
| `@entry` | Marks the program entry point (`() -> !`, or up to 4 single-register scalar/pointer/`@transparent` boot parameters such as `(hartid: usize, dtb: *const u8) -> !` on non-naked entries). Non-naked `@entry` automatically emits a target-native `__mantle_reset` startup trampoline (SP setup, `.data` copy from Flash, `.bss` zeroing, preserving incoming boot ABI registers `a0..a3` / `x0..x3` / PVH `%ebx->%rdi` / `rdi..rcx` / `r0..r3` when parameters are declared, then jumping to entry); combine with `@naked` (zero parameters) for a 100% manual assembly entry. |
| `@task(stack = "8K")` | Marks an independent multi-task entry root (`(...) -> !`, emitted in `.text.task`). Audited independently in `.stack_sizes` against its own declared stack budget (plus preemptive `@irq` layers) without charging spawned task stacks onto callers that pass its function pointer to `spawn()`. |
| `@naked` | Suppresses compiler prologue/epilogue; body may only contain `asm(...)` statements. |
| `@irq` / `@irq(priority = N, vector = ...)` | Hardware interrupt handler: must be `() -> ()`, implies `@irq_safe` (`@no_fp` + `@no_alloc`), accounted for preemptively in `.stack_sizes` by priority group (default priority `0`), emits `"interrupt"="machine"` (or `"supervisor"` under `privilege = "supervisor"`) + `align 4` on RISC-V, installs into `.vectors` on Cortex-M (`vector = "systick" \| "nmi" \| "hard_fault" \| "svcall" \| "pendsv" \| "irqN" \| N`, `N >= 2`), and on AArch64 emits a 2048-byte aligned `VBAR_EL1` (or `VBAR_EL2` under `privilege = "el2"`) vector table + caller-saved context-save (`208 B`) + `eret` trampolines (`vector = "sync" \| "irq" \| "fiq" \| "serror"`). |
| `@test` / `@test(should_trap)` | Unit test (`() -> ()`, cannot combine with `@entry`/`@irq`/`@naked`). Dead-stripped from normal builds; executed headlessly in QEMU via `mantle test [--filter <substr>] [--timeout <secs>]` (default `30s`, or `[test].timeout`) or natively on the host CPU via `mantle test --host [--filter <substr>] [--timeout <secs>]` alongside built-in `assert(cond)` and `assert_eq(a, b)`. `@test(should_trap)` expects a trap (hardware trap in QEMU, or POSIX signal `SIGILL`/`SIGTRAP`/`SIGFPE`/`SIGABRT` on host) and fails with `NO_TRAP` if the test completes normally. |
| `@no_fp` | Statically forbids floating-point types/operations (`E0304`) and calls to non-`@no_fp` functions (`E0303`). |
| `@irq_safe` | Implies `@no_fp` + `@no_alloc`; statically forbids calls to non-`@irq_safe` functions. |
| `@no_alloc` | Statically forbids calling any `@alloc` function directly or transitively (`E0303`). Automatically implied by `@irq` and `@irq_safe`. |
| `@alloc` | Marks opt-in pool/arena allocation boundaries; cannot combine with `@no_alloc`, `@irq`, or `@irq_safe` (`E0303`). |
| `@effect(tag, ...)` | Marks a function, method, or `extern fn` as performing user-defined static effect(s) (e.g. `@effect(blocking)`, `@effect(dma_init, io)`). Built-in names (`irq_safe`, `no_fp`, `no_alloc`, `alloc`) are reserved (`E0710`). |
| `@forbid(tag, ...)` | Statically forbids performing or calling (directly, transitively, or through an unannotated function pointer) any code with `@effect(tag)` (`E0712`). Also usable on `fn(...)` types and scoped blocks (`@forbid(blocking) { ... }`). |
| `@requires(tag, ...)` | Requires context/capability `tag` at every call site (`E0713`). Callers must propagate `@requires(tag)` or establish it via `@provides(tag)` (or a scoped `@provides(tag) { ... }` block). Also usable on `fn(...)` types; unannotated monomorphized generics infer `@requires(...)` per concrete instantiation. |
| `@provides(tag, ...)` | Establishes/discharges context `tag` for a function body (e.g. `@entry @provides(ring0)`, lock-guard wrappers `with_sched_lock`) or lexically inside a scoped `@provides(tag) { ... }` block (combinable with `@forbid(...)`, e.g. `@provides(sched_lock) @forbid(blocking) { ... }`). Zero runtime cost. |
| `@no_mangle` | Preserves unmangled symbol linkage. |
| `@section(".name")` | Places function in a custom ELF section. |
| `@allow(<rule>[; k = v, ...])` | Stackable explicit safety opt-out, e.g. `@allow(recursion)` or `@allow(recursion; max_depth = 16)`. |

### User-Defined Static Call-Graph Effects (`@effect`, `@forbid`, `@requires`, `@provides`)

Mantle generalizes its built-in `@no_fp`/`@irq_safe`/`@no_alloc` effects into arbitrary **zero-runtime-cost user-defined static call-graph effects**—useful for enforcing lock-ordering invariants, non-blocking critical sections, and privilege boundaries (e.g., Ring 0 / EL1 / M-mode) without traits, runtime DI, or generated overhead (emits byte-for-byte identical LLVM IR and `.stack_sizes`):

```rust
@effect(blocking)
fn sleep_ms(ms: u32) { ... }

@requires(ring0)
@forbid(blocking)
fn write_cr3(val: u64) { ... }

@requires(sched_lock)
@forbid(blocking)
fn enqueue_task(tid: u32) { ... }

// Auditable lock-guard discharge: establishes `sched_lock` and enforces `@forbid(blocking)`
@provides(sched_lock)
@forbid(blocking)
fn with_sched_lock<R>(cb: @requires(sched_lock) @forbid(blocking) fn() -> R) -> R {
    let g = SchedGuard::acquire(&SCHED_LOCK);
    defer g.release();
    return cb();
}

@entry
@provides(ring0)
fn kmain() -> ! {
    write_cr3(0x8000_0000);
    // Scoped lexical discharge + exclusion block (zero runtime instructions)
    @provides(sched_lock) @forbid(blocking) {
        enqueue_task(1);
        // sleep_ms(5); // compile error E0712!
    }
    sleep_ms(5); // OK outside `@forbid(blocking)`
    loop { cpu_wait(); }
}
```

- **Stackable & comma-separated:** Write `@forbid(blocking, io)` or stack `@forbid(blocking) @forbid(io)`. Clean unannotated helpers callable from `@forbid(E)` need no redundant annotations unless they directly/transitively perform `E` or make an unconstrained indirect call.
- **Auditable discharge:** Every context establishment in a codebase is findable via `grep '@provides('` (function-level `@provides(...)` or lexical `@provides(...) { ... }`). Root functions (`@entry`, `@irq`, `@task`, `@test`) cannot declare `@requires(...)` (`E0711`); use `@provides(...)` to establish root contexts.
- **Generics & function pointers:** Monomorphized generic functions/methods infer `@requires(...)` and propagate `@forbid(...)` per concrete instantiation (e.g. `apply<F>(cb: F)` with `F = @requires(sched_lock) fn()` vs `F = fn()`). Function pointers support `@forbid(...)` (covariant) and `@requires(...)` (contravariant) with sound checking (`E0712`–`E0714`).

### Native Host Testing & Model Checking (`--host`)

Pure-logic Mantle modules (data structures, allocators, capability tables, lock-free rings, state machines, and finite-state model-checking harnesses) can compile and run natively on the host CPU (auto-detecting Linux/macOS `x86_64`/`aarch64` triples via `clang`) with zero QEMU overhead:

```sh
# Run `@test` and `@test(should_trap)` functions natively on the host CPU
mantle test --host core
mantle test --host examples/host_model_check.mantle [--filter <substr>] [--timeout <secs>]

# Compile a relocatable host `.o` object file for external C/Rust/Blood model checkers
mantle build --host --format obj examples/host_model_check.mantle -o cap_model.o

# Validate host-mode compatibility statically without compiling
mantle check --host examples/host_model_check.mantle
```

- **POSIX trap & assertion recovery:** `mantle test --host` links a minimal generated C harness using `sigaction` (`SIGILL`/`SIGTRAP`/`SIGFPE`/`SIGABRT`/`SIGBUS`/`SIGSEGV`) + `sigsetjmp`/`siglongjmp` so `assert`/`assert_eq` failures report exact `file:line` locations and `@test(should_trap)` cleanly recovers and continues executing remaining tests.
- **Hardware-only guardrails (`E0801`):** `--host` rejects bare-metal-only constructs that cannot execute on a hosted OS—`mmio` register reads/writes, inline `asm(...)`, `@naked`, `@irq`, `cpu_wait()`, `tlb_invalidate*()`, and bare-metal `extern symbol` linker addresses—while allowing `core/` pure-logic types (`Ring`, `Slab`, `Arena`, `Option`, `Result`, `BufWriter`, `SpinLock`/`IrqSpinLock`, `VirtQueue`, atomics, `@linear`, custom static effects, checked math, slices). Under `--host`, `critical { ... }`, `dcache_*`/`icache_*`, and `dmb()`/`dsb()`/`isb()` lower to portable `fence seq_cst` barriers.
- **C-ABI object interop:** `mantle build --host --format obj` emits a PIC relocatable host `.o` file (`-fPIC`) exporting `@no_mangle` functions directly under the host C ABI, skipping bare-metal linker scripts and `.stack_sizes` / `BANNED_RUNTIME_SYMBOLS` ELF audits (while preserving all bare-metal audits 100% unchanged for normal builds/tests).

---

## 6. Explicit File-Path Imports, `pub` Visibility, & `mantle.toml`

Multi-file projects include other `.mantle` files using explicit relative paths—either **namespaced** or **flat**:

```rust
// drivers/uart.mantle — declarations are module-private by default; mark public APIs with `pub`
pub struct UartCfg {
    pub baud: u32,
    divisor: u16, // private to this module
}

impl UartCfg {
    pub fn new(baud: u32) -> Self {
        return UartCfg { baud: baud, divisor: 1 };
    }
}

pub fn puts(s: []const u8) { ... }
fn helper() { ... } // private to drivers/uart.mantle
```

```rust
// Namespaced import: call via `uart.puts(...)`, access `uart.UartCfg`, `uart.Mode::Fast`, etc.
import uart from "drivers/uart.mantle";

// Flat import: brings `pub` items directly into the importing file's scope
import "arch/riscv64/trap.mantle";
```

- Paths resolve strictly relative to the importing file's directory and are deduplicated by canonical path.
- **Module & field visibility (`pub`):** Top-level declarations (`pub fn`, `pub struct`, `pub enum`, `pub type`, `pub const`, `pub static`, `pub extern ...`, `pub mmio`), `impl` methods (`pub fn`), and struct/bitfield fields (`pub field: T`) are private to their defining module by default. Accessing a non-`pub` item, field, method, or constructing a struct containing private fields from another module is rejected at compile time (`E0085`).
- Namespaced imports isolate each module's functions, `mmio` blocks, constants, structs, and enums so different drivers can define `puts(...)`, `init()`, or `Mode` without colliding.
- Directories are ordinary folders—there is no `mod.mantle` convention and no implicit submodule auto-discovery.

Project configuration lives in an optional `mantle.toml`:

```toml
[package]
name = "my_firmware"
entry = "src/main.mantle"

[target]
board = "riscv64-qemu-virt" # Built-in: riscv64-qemu-virt, riscv64-qemu-virt-fp, riscv32-esp32c3,
                            # aarch64-qemu-virt, arm-cortex-m0+, arm-cortex-m4, arm-cortex-m4f,
                            # arm-cortex-m4-qemu, arm-cortex-m33, x86_64-freestanding, x86_64-pvh
opt = "2"                   # "0" | "2" | "z"
format = "elf"              # "elf" | "bin" | "hex"
# Optional custom target overrides (works with or without `board`):
# privilege = "supervisor"  # Target privilege mode: "machine"|"supervisor" (RISC-V), "el1"|"el2" (AArch64)
# smp = true                # Multi-core SMP mode: `critical` only guards `@per_core` statics
# triple = "riscv32-unknown-none-elf"
# ptr_bits = 32
# has_fpu = false
# march = "rv32imac"
# mcpu = "cortex-m33"
# mabi = "ilp32"
# mcmodel = "medany"
# output_arch = "riscv"
# clang_flags = ["-mno-red-zone"]
# irq_hw_frame_bytes = 36
# runner = ["probe-rs", "run", "--chip", "ESP32-C3", "{elf}"]

[build]
# extra_objects = ["vendor/startup.o"]
# libs = ["vendor/libdsp.a"]

[dependencies]
# Local path or pinned-rev git packages (writes deterministic `mantle.lock`):
# core = { path = "../core" }
# drv = { git = "https://example.com/drv.git", rev = "0123456789abcdef" }
# Import with package prefix (honoring `pub` visibility): `import ring from "core/ring.mantle";`

[memory]
# flash = { origin = 0x0800_0000, length = "512K" }
ram = { origin = 0x8000_0000, length = "128M" }
stack = "64K"
# linker_script = "custom.ld"

# Optional extra declarative memory regions (emits MEMORY/SECTIONS, __<name>_start/__<name>_end, & `mantle size` accounting):
# [memory.dma]
# origin = 0x8800_0000
# length = "4M"
# perms = "rw"
# noload = true
# sections = [".dma"]

# Optional per-package `[test]` target override (used strictly by `mantle test`; ignored by
# `check`, `build`, `run`, `size`, and `disasm`):
# [test]
# entry = "tests/tests.mantle"       # defaults to `[package].entry`
# board = "x86_64-pvh"               # when different from `[target].board`, starts from that board's
#                                    # default BoardProfile and clears base `linker_script`/`extra_objects`
# opt = "2"                          # "0" | "2" | "z"
# ram = { origin = 0x0010_0000, length = "64M" }
# # flash = { origin = ..., length = "..." }
# stack = "64K"
# # linker_script = "test.ld"        # set to "" to clear base linker_script on same board
# # extra_objects = ["test_stub.o"]  # or `libs = [...]`
# # runner = ["qemu-system-x86_64", ...]
# # privilege = "supervisor"
# # smp = false
# # clang_flags = ["-mno-red-zone"]
# # timeout = 60                     # positive integer seconds (default: 30; overridden by `--timeout`)
#
# [test.dependencies]
# # Inherits `[dependencies]` and merges test-only deps on top (locked with POSIX-relative paths):
# # testkit = { path = "../../testkit" }
```

Test builds write artifacts and caches under `.mantle/build/test/` so `mantle test` never clobbers the package's normal `.mantle/build/<stem>.elf`. Memory sizes accept hex (`0x8000_0000`), plain bytes, or suffixes (`K`/`KiB`, `M`/`MiB`, `G`/`GiB`). Any CLI flag (`--board`, `--host`, `--privilege`, `--opt`, `--format`, `--linker-script`, `--link-obj`, `--filter`, `--timeout`, `-o`) takes highest precedence over both `[target]`/`[memory]` and `[test]`.

### Multi-Package Workspaces (`[workspace]`)

A root `mantle.toml` can group multiple packages into a workspace:

```toml
[workspace]
members = [
    "abi",
    "kernel",
    "user/*",       # trailing `/*` expands sorted immediate subdirectories containing `mantle.toml`
]
# exclude = ["user/experimental"]
```

- `members` accepts explicit relative paths (`"abi"`, `"user/netd"`) and simple trailing `/*` globs (`"user/*"`, `"*"`), deduplicated in declaration order (glob matches sorted lexicographically). Optional `exclude` filters out matching paths.
- Running `mantle check`, `mantle build`, `mantle test`, `mantle size [--json]`, or `mantle clean` against a workspace directory or workspace `mantle.toml` (or passing `--workspace` / `-p <name-or-path>` / `--member <name-or-path>` from any subdirectory inside a workspace) operates across the selected members in parallel using pure-Rust `std::thread` workers (`-j <N>` / `--jobs <N>`, defaulting to CPU count) with deterministic, non-interleaved member-ordered output.
- **`mantle test` on a workspace** runs each member using its `[test]` override (including per-member `[test].timeout`, overridden by CLI `--timeout <secs>`), respects `--filter <substr>` across all members, and cleanly skips library-only/no-test members without failing (an unmatched `--filter` across the whole workspace still exits non-zero).
- **`mantle size --json` on a workspace** emits a single valid JSON object `{ "members": [ { "name": "...", "path": "...", "size": { ... } }, ... ] }`.
