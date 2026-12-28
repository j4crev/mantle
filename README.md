<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="assets/logo-light.svg" />
    <img alt="Mantle logo" src="assets/logo-light.svg" width="96" height="96" />
  </picture>
</p>

<h1 align="center">mantle</h1>

A direct-to-hardware systems programming language built from scratch in Rust—scaling from single-core MCU firmware to multi-core SoCs, microkernels, cloud unikernels (`x86_64-pvh`), drivers, and DPDK-style I/O engines with compile-time hardware safety and a sub-100ms edit → QEMU boot loop, without a borrow checker, linker-script boilerplate, or C++ `libLLVM` build dependencies.

- **Static bare-metal safety without a borrow checker:** Compile-time effect tracking (`@no_fp`, `@irq_safe`, `@no_alloc`, `@alloc`, `@naked`), SMP awareness (`[target] smp = true`, `@per_core`), effect-typed function pointers with sound closed-world indirect call analysis, per-task `@task(stack = ...)` & preemptive `.stack_sizes` stack-budget enforcement, and a post-link ELF audit guaranteeing zero hidden runtime calls (`memcpy`/`memset`/soft-float).
- **Hardware-first & ruthlessly simple:** First-class `mmio` register & bitfield blocks (`ro`/`wo`/`rw`/`w1c`) with width and alignment checks, `wait <cond>;` volatile polling, explicit atomic `Order::*` memory orderings + `cpu_relax()` + cache intrinsics (`dcache_*`/`icache_invalidate`), minimal monomorphized generics (`struct Ring<T, const N: usize>`) + `MaybeUninit<T>`, `pub` module/field visibility, `?` error propagation, flat struct layout attributes (`@packed`, `@align(N)`, `@transparent`, `@big_endian`/`@little_endian`, `@bitfield(T)`), and explicit file-path & `[dependencies]` package imports (`import ring from "core/ring.mantle";`).
- **Zero-boilerplate DX:** Built-in board profiles (`riscv64-qemu-virt`, `aarch64-qemu-virt`, `arm-cortex-m4`, `x86_64-pvh` Firecracker/QEMU unikernel, and more) generate `link.ld` automatically (including custom `[memory.<name>]` regions) and boot straight into QEMU via `mantle run` / `mantle test`.
- **Fast pure-Rust compiler:** Zero external crate dependencies, zero-copy lexer, arena-indexed AST/HIR/MIR, and clean textual LLVM IR (`.ll`) compiled with `clang` + `ld.lld`.

## Example: Bare-Metal UART Hello (`riscv64` QEMU `virt`)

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
        asm("wfi");
    }
}
```

Run it directly—no linker script or QEMU flags required:

```sh
mantle run examples/hello_uart.mantle
# hello from mantle
```

## Measured Benchmarks (`cargo bench`)

Reproducible zero-dependency benchmarks live in [benches/bench.rs](benches/bench.rs) (`cargo bench`, or `cargo bench --bench bench -- --suite compile|size|runtime`). Measured on `riscv64-qemu-virt` & `arm-cortex-m4` (`clang 19.1.7`, `ld.lld 23.1.5`, QEMU `9.2.4` with `-icount shift=0` for exact retired instruction counts):

### Compiler & Developer Loop

| Metric | Measured |
| :--- | ---: |
| `hello_uart` frontend + MIR + `.ll` emit | **0.20 ms** (`61 ms` cold build, **0.26 ms** cached rebuild) |
| `hello_uart` edit → QEMU boot (`mantle run --opt 2`) | **86.6 ms** cold / **30.9 ms** cached (`72 B` `.text`, `0 B` stack) |
| `timer_scheduler` headless tests (`mantle test`) | **107.0 ms** cold / **31.4 ms** cached |
| Frontend & editor scaling (`5,514 LOC` synthetic firmware) | **1.3–1.5 MLOC/s** `check` (`3.7–4.3 ms`), **8.0 ms** `FE+IR+dbg`, **1.01 ms** `fmt` (`5.5 MLOC/s`), `3.9 ms` LSP `json+open`, `2.68 ms` `semTok`, `415 µs` inlay hints, **5 µs** cached hover |
| 500-fn HAL firmware cold build (`5,514 LOC`) | **63.3 ms** (`-O0`) / **69.2 ms** (`-O2`) |
| `mantle svd` (200 registers, 57 KB XML) | **0.47 ms** (**124 MB/s**) |

### Mantle vs. Freestanding C (Same `clang -O2`/`-Oz` + `ld.lld` Backend, QEMU `minstret`)

| Benchmark | Mantle `.text` / `minstret` | C `.text` / `minstret` | Ratio / Delta |
| :--- | ---: | ---: | ---: |
| `hello_uart` (`riscv64`, `-O2` / `-Oz`) | `72 B` / `74 B` (`0 B` stack) | `72 B` / `74 B` (`0 B` stack) | **+0 B / +0 B** |
| `crc32` code size (`riscv64 -O2` / `cortex-m4 -Oz`) | `184 B` / `176 B` (`0 B` stack) | `184 B` / `212 B` (`8 B` stack) | **+0 B / -36 B** |
| CRC32 4 KiB (`minstret`, checked math) | `180,228` | `180,235` | **1.00x** |
| Ring buffer 1k (`AtomicUsize`, `minstret`) | `19,466` | `19,470` | **1.00x** |
| Ring buffer 1k (`critical` IRQ mask, `minstret`) | `17,414` | `17,420` | **1.00x** |
| FSM `match` / `switch` 2 KiB (`minstret`) | `16,389` | `16,394` | **1.00x** |
| Volatile DMA ring + 1 KiB slice (`minstret`) | `4,108` | `4,112` | **1.00x** |
| Stack buffer zero-init `[0; 512]` (16×, `minstret`) | `3,252` | `3,258` | **1.00x** |
| Array copy `[u8; 256]` (16×, `minstret`) | `2,741` | `2,748` | **1.00x** |
| Struct embedded `[0; 512]` (16×, `minstret`) | `3,269` | `3,274` | **1.00x** |

## Installation & Prerequisites

### 1. Install the `mantle` Binary

**Linux & macOS (prebuilt release binary with SHA-256 verification):**

```sh
curl -fsSL https://raw.githubusercontent.com/j4crev/mantle/main/install.sh | sh
```

Or download prebuilt archives (`x86_64`/`aarch64` for Linux and macOS) directly from [GitHub Releases](https://github.com/j4crev/mantle/releases).

### 2. Install Bare-Metal Toolchain Prerequisites

Mantle compiles via external `clang` (17+) + `ld.lld` (zero `libLLVM` build deps) and optionally boots/tests images in QEMU:

- **Ubuntu / Debian:**
  ```sh
  sudo apt-get update && sudo apt-get install -y clang lld llvm qemu-system-misc qemu-system-x86 qemu-system-arm
  ```
- **macOS (Homebrew):**
  ```sh
  brew install llvm lld qemu
  export PATH="$(brew --prefix llvm)/bin:$(brew --prefix lld)/bin:$PATH"
  ```
- **Arch Linux:**
  ```sh
  sudo pacman -S clang lld llvm qemu-system-riscv qemu-system-x86 qemu-system-arm
  ```

*(If `ld.lld` is not installed system-wide and you have Rust installed, you can also symlink `$(rustc --print sysroot)/lib/rustlib/<host>/bin/gcc-ld/ld.lld` onto your `PATH`.)*

### 3. Build from Source (Optional)

Requires Rust (`edition = "2024"`, zero external crates):

```sh
cargo build --release
cargo test
```

### 4. Editor Support (VS Code / Cursor / Neovim / Helix)

Install **Mantle Language Support** (`mantle-lang.mantle`) from the VS Code Marketplace or Open VSX, or see [editors/README.md](editors/README.md) for Neovim, Helix, `bat`, and Shiki setup.

## CLI Usage

```sh
mantle new   <name> [--board <name>]   # Create a new Mantle project directory with starter code
mantle init  [--board <name>]          # Initialize mantle.toml + src/main.mantle in `.`
mantle check [target]                  # Lex, parse, typecheck, and run static safety checks
mantle build [target] [options]        # Compile, link, and run ELF + .stack_sizes audit
mantle run   [target] [options]        # Build and boot in QEMU (or custom target.runner)
mantle test  [target] [options]        # Build and run @test functions headlessly in QEMU
mantle size  [target] [--json]         # Display Flash/RAM section sizes & .stack_sizes call tree
mantle disasm [target] [options]       # Build and disassemble linked ELF via llvm-objdump/objdump
mantle clean [target]                  # Remove .mantle/ build artifacts
mantle fmt   [--check] [paths...]      # Format .mantle files in-place (or verify with --check)
mantle lsp   [--board <name>]          # Run the Mantle Language Server over stdio (JSON-RPC 2.0; includes semantic tokens)
mantle svd   <chip.svd> [-o out.mantle] # Generate mmio blocks, enums, & IRQ constants from SVD
```

For editor integration and syntax highlighting (VS Code extension in [editors/vscode/](editors/vscode/), plus Neovim, Helix, Zed, `bat`, and Shiki), see [editors/README.md](editors/README.md) and the standalone TextMate grammar at [editors/syntaxes/mantle.tmLanguage.json](editors/syntaxes/mantle.tmLanguage.json).

`[target]` can be a single `.mantle` file, a project directory, a `mantle.toml` path, or omitted (auto-loads `./mantle.toml`).

Common options:
- `--board <name>` — target board profile (`riscv64-qemu-virt`, `riscv64-qemu-virt-fp`, `riscv32-esp32c3`, `aarch64-qemu-virt`, `arm-cortex-m0+`, `arm-cortex-m4`, `arm-cortex-m4f`, `arm-cortex-m4-qemu`, `arm-cortex-m33`, `x86_64-freestanding`, `x86_64-pvh`; default: `riscv64-qemu-virt`)
- `--opt <0|2|z>` — optimization level (default: `2`)
- `--format <elf|bin|hex>` — output image format for `build` (`elf`, flat binary `bin`, or Intel HEX `hex`; default: `elf`)
- `--json` — for `size`, emit machine-readable JSON for CI footprint/stack tracking
- `--link-obj <path>` — link an additional external `.o`/`.a` object or archive (repeatable; also configurable via `extra_objects` / `libs` in `mantle.toml`)
- `--filter <substr>` — for `test`, run only `@test` / `@test(should_trap)` functions matching substring
- `-g`, `--debug` — emit DWARF debug info (`.debug_info` / `.debug_line`)
- `--gdb` — for `run`, enable DWARF debug info and pause QEMU with `-s -S` on `tcp::1234`
- `--emit-ll` — print generated LLVM IR (`.ll`)
- `--emit-ld` — print generated linker script (`.ld`)
- `--linker-script <path>` — override auto-generated `link.ld` with a custom script
- `-o <path>` — output path
- `-V`, `--version` — print version information

## Multi-File Projects (`mantle.toml`)

Create a `mantle.toml` at your project root:

```toml
[package]
name = "my_firmware"
entry = "src/main.mantle"

[target]
board = "riscv64-qemu-virt"
opt = "2"

[memory]
# flash = { origin = 0x0800_0000, length = "512K" }
ram = { origin = 0x8000_0000, length = "128M" }
stack = "64K"
# linker_script = "custom.ld"
```

Include other source files using explicit relative paths—either namespaced (`import uart from ...;` for `uart.puts(...)`) or flat (`import "...";`), with no `mod.mantle` convention or implicit directory discovery:

```rust
import uart from "drivers/uart.mantle";
import "arch/riscv64/trap.mantle";
```

Then run `mantle check`, `mantle build`, or `mantle run` from the project directory.

## Building with an AI Agent

Point your coding agent at [`skills/mantle/SKILL.md`](skills/mantle/SKILL.md) (standard Agent Skill) or [`llms.txt`](llms.txt) for a concise map of Mantle's language syntax, bare-metal safety rules, error codes, and common C/Rust muscle-memory pitfalls. Contributors working on the Mantle compiler itself should read [`AGENTS.md`](AGENTS.md).

## Documentation

- [Language Guide](docs/language-guide.md) — types, `mmio` blocks, `wait`, structs, enums, fixed arrays, inline `asm`, imports, and `mantle.toml`
- [Bare-Metal Safety & Audits](docs/bare-metal-safety.md) — MMIO rules, volatile polling, effect tracking, `@allow(...)`, `.stack_sizes` budget enforcement, and zero-hidden-runtime-call auditing
- [Architecture & Design](DESIGN.md) — compiler pipeline, MIR/LLVM IR lowering, linker generation, and roadmap
- [Roadmap & Gap Tracker](docs/roadmap.md) — Tier 1/2/3 safety hardening, language expansions, and tooling progress
- [Examples](examples/README.md) — flagship programs (`hello_uart`, `timer_scheduler`, `uart_shell`, `cortex_m4_blinky`, `aarch64_uart`, `hello_unikernel`, `virtio_unikernel`) and inspection recipes
- [`core/` Library](core/) — zero-bloat auditable `Option`, `Result`, `Ring<T, N>`, `Slab<T, N>`, `Arena`, `SpinLock`/`IrqSpinLock`, `PhysAddr`/`VirtAddr`/`UserPtr<T>`, `BufWriter`, and VirtIO MMIO/queue reference building blocks (run `mantle test core`)

## License

Licensed under the [MIT License](LICENSE).
