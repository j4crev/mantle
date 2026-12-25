# Mantle Language Guide

This guide covers the Mantle syntax and semantics implemented in the current compiler (`src/`). Source files use the `.mantle` extension.

---

## 1. Types

### Primitives
- **Unsigned integers:** `u8`, `u16`, `u32`, `u64`, `usize` (64-bit on `riscv64`)
- **Signed integers:** `i8`, `i16`, `i32`, `i64`, `isize`
- **Core scalars:** `bool`, `()` (unit), `!` (never / diverging)

Arithmetic operators (`+`, `-`, `*`, `+=`, `-=`, `*=`, unary `-`) trap via `@llvm.trap()` (single hardware trap instruction, zero runtime calls) on integer overflow, as do `/` and `%` on division by zero or signed `INT_MIN / -1`. Use explicit wrapping or saturating operators when wrap-around or clamping is intended:
- **Wrapping (two's-complement):** `+%`, `-%`, `*%`, `+%=`, `-%=`, `*%=` (e.g., timer deltas `now -% start` or ring-buffer indices)
- **Saturating (clamped to min/max):** `+|`, `-|`, `*|`, `+|=`, `-|=`, `*|=`, e.g., PWM duty cycles or sensor counters

Implicit widening or narrowing is rejected; convert explicitly with `as`:

```rust
let byte: u8 = (value & 0xff) as u8;
let wide: u64 = byte as u64;
```

Untyped integer literals (`42`, `0x1000_0000`, `0b1010_0101`, `0o755`, `'A'`, `'\n'`) coerce to their contextual integer type and are range-checked against it.

### Slices, Sub-Slicing & String Literals
- Slices: `[]const T`, `[]T`, `[]volatile T`, and `[]const volatile T`, represented as `{ ptr, len: usize }`. Mutable slices implicitly widen to `const` (preserving `volatile`).
- String literals (`"hello from mantle\n"`) have type `[]const u8` stored in `.rodata` (no implicit NUL terminator).
- Access length with `s.len`, index with `s[i]`, iterate with `for b in s { ... }`, and sub-slice arrays, slices, or raw pointers with `buf[lo..hi]`, `buf[..hi]`, `buf[lo..]`, or `buf[..]` (pointer slicing requires an explicit upper bound `ptr[lo..hi]`).
- Literal sub-slice bounds against `[T; N]` are checked at compile time (`E0502`); dynamic out-of-bounds slices trap via `@llvm.trap()` (single target trap instruction, zero runtime calls).

### Pointers (`*const T`, `*T`, `*volatile T`, `*const volatile T`) & Linker Symbols
- Take addresses with `&place` (`*const T`) and `&mut place` (`*T`, requires mutable base); dereference with `*p`.
- Mutable pointers implicitly widen to `const` (preserving `volatile`). Auto-deref field access (`p.field`) works on `*Struct` / `*volatile Struct`, and element indexing (`p[i]`) works on all pointer types.
- **Volatile DMA pointers & slices:** Reads/writes through `*volatile T` or `[]volatile T` always emit LLVM `load volatile` / `store volatile`, satisfy `wait <cond>;`, preserve `volatile` when taking `&p.field`, and cannot silently coerce to non-volatile pointers/slices (`E0073`).
- Pointer casts use explicit `as` (`*T` ↔ `*volatile U`, `*T` / `*const T` ↔ `usize`; `[]T as []volatile T`).
- Taking `&` of an `mmio` block or register is a compile error (`E0114`), and directly returning `&local` or `local[..]` is rejected (`E0501`).
- **Linker symbols (`extern static`):** Declare linker-exported symbols with `extern static __bss_start: u8;` or `extern static __stack_top: u8;` (always unmangled) and take their address via `&__bss_start as usize`.

### Fixed-Size Arrays (`[T; N]`)
Fixed-size stack arrays have compile-time length `N >= 1`:

```rust
let digits: [u8; 4] = ['0', '1', '2', '3'];
let mut buf: [u8; 64] = [0; 64];
buf[0] = digits[2];
let n: usize = buf.len;

for b in digits {
    uart_putc(b);
}
```

Repeat initializers (`[val; N]`) lower to an explicit in-place MIR loop rather than an aggregate copy, guaranteeing zero hidden `memset`/`memcpy` runtime calls even for large arrays.

### Structs (`struct`)
```rust
@packed
struct FrameHeader {
    kind: u8,
    len: u16,
}

@repr(C)
struct Descriptor {
    addr: u64,
    flags: u32,
}

fn demo() -> u16 {
    let mut h = FrameHeader { kind: 1, len: 10 };
    h.len += 4;
    return h.len;
}
```

- Every field must be supplied in struct literals (no partial initialization).
- `@packed` emits a packed LLVM struct (`<{ ... }>`) with no inter-field padding; `@repr(C)` preserves declared field order.

### Enums (`enum`)
Enums always declare an explicit integer backing type:

```rust
enum Mode: u8 {
    Off,        // 0
    Read,       // 1
    Write = 4,  // 4
    Flush,      // 5
}

fn is_write(m: Mode) -> bool {
    return m == Mode::Write;
}

fn code(m: Mode) -> u8 {
    return m as u8;
}
```

### Atomic Types (`AtomicBool`, `AtomicU8`, `AtomicU16`, `AtomicU32`, `AtomicU64`, `AtomicUsize`)
Built-in lock-free atomic types for sharing flags and counters with `@irq` handlers without disabling interrupts. Initialize directly with constant literals (no constructor ceremony or `mut` required):

```rust
static TICKS: AtomicU64 = 0;
static RX_READY: AtomicBool = false;
```

Methods:
- `.load() -> T` (`acquire` load; automatically counts as volatile for `wait`)
- `.store(val: T)` (`release` store)
- `.swap(val: T) -> T` (`acq_rel` atomic exchange, returns previous value)
- `.cas(expected: T, new: T) -> bool` (`acq_rel`/`acquire` compare-and-swap, returns `true` on swap)
- `.add(val: T) -> T`, `.sub(val: T) -> T`, `.or(val: T) -> T`, `.and(val: T) -> T` (`acq_rel` atomic RMW on integer atomics, returns previous value)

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

- `static` initializers must be compile-time constant expressions (zero runtime `.init_array` constructors).
- All-zero `static mut` initializers emit LLVM `zeroinitializer` so `ld.lld` places them in `.bss`.
- Optional `@section(".name")`, `@no_mangle`, and `@allow(irq_race)` attributes are supported on `static` declarations.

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

## 3. Control Flow, `match`, & `wait`

Standard statements: `let`, `let mut`, `if` / `else if` / `else`, `match`, `while`, `for x in slice_or_array`, `loop`, `break`, `continue`, `return`, and compound assignments (`+=`, `-=`, `&=`, `|=`, `^=`).

### Exhaustive `match`
`match` works as both a statement and an expression on enums, `bool`, and integers, supporting OR patterns (`|`), inclusive ranges (`lo..=hi`), and wildcards (`_`):

```rust
let kind: u8 = match byte {
    '0'..='9' => 1,
    'a'..='z' | 'A'..='Z' => 2,
    _ => 0,
};

match mode {
    Mode::Off => return,
    Mode::Read | Mode::Write => handle(mode),
    Mode::Flush => { flush_fifo(); }
}
```

- Missing enum variants, uncovered integer/bool cases (`E0091`), and duplicate/unreachable patterns (`E0092`) are compile errors.
- Lowers to native LLVM `switch` (jump tables / binary search), with compact range guards for wide integer ranges.

### Critical Sections (`critical { ... }`)
Use `critical { ... }` to guard multi-word `static mut` state shared with `@irq` handlers:

```rust
critical {
    RING.buf[RING.head] = c;
    RING.head = (RING.head +% 1) & 63;
}
```

- Automatically saves, disables, and restores target-native interrupt masks (`mstatus.MIE` on `riscv64`, `primask` on `arm-cortex-m4`, `daif` on `aarch64`) with compiler memory barriers, so nested `critical` blocks and early `return`/`break`/`continue` exits always restore prior interrupt state safely.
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
```

- Named `{placeholder}` operands map cleanly to CPU registers and are validated at compile time (`E0313` for unknown placeholders, `E0312` for non-constant `in(imm)`):
  - `out(reg)` defaults to **early-clobber** (`=&r`) to prevent silent output/input register aliasing; use `lateout(reg)` for `"=r"`.
  - `inout(reg)` reads and writes the same register; `in(reg)` passes a register value; `in(imm)` passes a compile-time constant immediate.
- Use `clobber("memory", ...)` for memory/register clobbers and `options(noreturn, nomem, pure)` for control-flow/memory options (`sideeffect` is emitted by default unless `pure` is set).
- `@naked` functions may only contain operand-free `asm(...)` statements (`E0301`).

---

## 5. Function Attributes

| Attribute | Purpose |
| :--- | :--- |
| `@entry` | Marks the program entry point (`() -> !`). Non-naked `@entry` automatically emits a target-native `__mantle_reset` startup trampoline (SP setup, `.data` copy from Flash, `.bss` zeroing, jump to entry); combine with `@naked` for a 100% manual assembly entry. |
| `@naked` | Suppresses compiler prologue/epilogue; body may only contain `asm(...)` statements. |
| `@irq` / `@irq(priority = N, vector = ...)` | Hardware interrupt handler: must be `() -> ()`, implies `@irq_safe` (`@no_fp` + `@no_alloc`), accounted for preemptively in `.stack_sizes` by priority group (default priority `0`), emits `"interrupt"="machine"` + `align 4` on RISC-V, and on Cortex-M installs into `.vectors` via `vector = "systick" \| "nmi" \| "hard_fault" \| "svcall" \| "pendsv" \| "irqN" \| N` (`N >= 2`). |
| `@test` | Bare-metal unit test (`() -> ()`, cannot combine with `@entry`/`@irq`/`@naked`). Dead-stripped from normal builds; executed headlessly in QEMU via `mantle test` alongside built-in `assert(cond)` and `assert_eq(a, b)`. |
| `@no_fp` | Statically forbids calls to non-`@no_fp` functions. |
| `@irq_safe` | Implies `@no_fp` + `@no_alloc`; statically forbids calls to non-`@irq_safe` functions. |
| `@no_alloc` | Marks no dynamic allocation (default across v1). |
| `@no_mangle` | Preserves unmangled symbol linkage. |
| `@section(".name")` | Places function in a custom ELF section. |
| `@allow(<rule>[; k = v, ...])` | Stackable explicit safety opt-out, e.g. `@allow(recursion)` or `@allow(recursion; max_depth = 16)`. |

---

## 6. Explicit File-Path Imports & `mantle.toml`

Multi-file projects include other `.mantle` files using explicit relative paths—either **namespaced** or **flat**:

```rust
// Namespaced import: call via `uart.puts(...)`, access `uart.Uart0`, `uart.Mode::Fast`, etc.
import uart from "drivers/uart.mantle";

// Flat import: brings items directly into the importing file's scope
import "arch/riscv64/trap.mantle";
```

- Paths resolve strictly relative to the importing file's directory and are deduplicated by canonical path.
- Namespaced imports isolate each module's functions, `mmio` blocks, constants, structs, and enums so different drivers can define `puts(...)`, `init()`, or `Mode` without colliding.
- Directories are ordinary folders—there is no `mod.mantle` convention and no implicit submodule auto-discovery.

Project configuration lives in an optional `mantle.toml`:

```toml
[package]
name = "my_firmware"
entry = "src/main.mantle"

[target]
board = "riscv64-qemu-virt" # or "aarch64-qemu-virt", "arm-cortex-m4", "arm-cortex-m4-qemu"
opt = "2"                   # "0" | "2" | "z"
format = "elf"              # "elf" | "bin" | "hex"

[memory]
# flash = { origin = 0x0800_0000, length = "512K" }
ram = { origin = 0x8000_0000, length = "128M" }
stack = "64K"
# linker_script = "custom.ld"
```

Memory sizes accept hex (`0x8000_0000`), plain bytes, or suffixes (`K`/`KiB`, `M`/`MiB`, `G`/`GiB`). Any CLI flag (`--board`, `--opt`, `--format`, `--linker-script`, `-o`) overrides the manifest value.
