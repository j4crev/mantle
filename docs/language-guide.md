# Mantle Language Guide

This guide covers the Mantle syntax and semantics implemented in the current compiler (`src/`). Source files use the `.mantle` extension.

---

## 1. Types

### Primitives
- **Unsigned integers:** `u8`, `u16`, `u32`, `u64`, `usize` (64-bit on `riscv64`)
- **Signed integers:** `i8`, `i16`, `i32`, `i64`, `isize`
- **Core scalars:** `bool`, `()` (unit), `!` (never / diverging)

Arithmetic uses deterministic two's-complement wrap with no hidden panic runtime calls. Implicit widening or narrowing is rejected; convert explicitly with `as`:

```rust
let byte: u8 = (value & 0xff) as u8;
let wide: u64 = byte as u64;
```

Untyped integer literals (`42`, `0x1000_0000`, `0b1010_0101`, `0o755`, `'A'`, `'\n'`) coerce to their contextual integer type and are range-checked against it.

### Slices & String Literals
- Slices: `[]const T` and `[]T`, represented as `{ ptr, len: usize }`.
- String literals (`"hello from mantle\n"`) have type `[]const u8` stored in `.rodata` (no implicit NUL terminator).
- Access length with `s.len`, index with `s[i]`, or iterate with `for b in s { ... }`.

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

### Constants (`const`)
Top-level integer constants:

```rust
const UART_BAUD_DIV: u16 = 3;
```

---

## 2. First-Class `mmio` Blocks

Hardware peripheral registers are declared with a base address, access mode, exact bus width (`u8`/`u16`/`u32`/`u64`), byte offset, and optional named bitfields:

```rust
mmio Uart0 at 0x1000_0000 {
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

mmio Irq at 0x2000_0000 {
    status: w1c u32 @ 0x00 {
        tx_done: bit 0,
        rx_done: bit 1,
    },
}
```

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

## 3. Control Flow & `wait`

Standard statements: `let`, `let mut`, `if` / `else if` / `else`, `while`, `for x in slice_or_array`, `loop`, `break`, `continue`, `return`, and compound assignments (`+=`, `-=`, `&=`, `|=`, `^=`).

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
    asm("la sp, __stack_top; tail kmain" : : : "noreturn");
}

fn halt() -> ! {
    loop {
        asm("wfi");
    }
}
```

- `asm(...)` always lowers with `sideeffect` so the optimizer never deletes barriers or `wfi`.
- Pass `"noreturn"` in the options section when control never returns past the instruction (required in `@entry` / `-> !` trampolines).

---

## 5. Function Attributes

| Attribute | Purpose |
| :--- | :--- |
| `@entry` | Marks the linker entry point (placed in `.text.entry` at RAM/Flash origin, must take no params and return `!`). |
| `@naked` | Suppresses compiler prologue/epilogue; body may only contain `asm(...)` statements. |
| `@irq` | Hardware interrupt handler: must be `() -> ()`, implies `@irq_safe` (`@no_fp` + `@no_alloc`), included as a `.stack_sizes` root, and emits `"interrupt"="machine"` + `align 4` on RISC-V. |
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
board = "riscv64-qemu-virt" # or "aarch64-qemu-virt", "arm-cortex-m4"
opt = "2"                   # "0" | "2" | "z"
format = "elf"              # "elf" | "bin" | "hex"

[memory]
ram = { origin = 0x8000_0000, length = "128M" }
stack = "64K"
# linker_script = "custom.ld"
```

Memory sizes accept hex (`0x8000_0000`), plain bytes, or suffixes (`K`/`KiB`, `M`/`MiB`, `G`/`GiB`). Any CLI flag (`--board`, `--opt`, `--format`, `--linker-script`, `-o`) overrides the manifest value.
