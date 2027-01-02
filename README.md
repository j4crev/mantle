<p align="center">
  <img alt="Mantle logo" src="assets/logo-badge.svg" width="96" height="96" />
</p>

<h1 align="center">mantle</h1>

<p align="center">
  A bare-metal systems programming language built for direct-to-hardware work—from MCUs and drivers to microkernels and cloud unikernels.
</p>

- **Static safety, no borrow checker:** Enforces MMIO access modes, `@linear` move-only handles (must-consume-once resource handles with zero runtime drop glue), interrupt and SMP safety, built-in (`no-FP`/`no-alloc`) and user-defined (`@effect`/`@forbid`/`@requires`/`@provides`) static call-graph effects, worst-case stack budgets, and zero hidden runtime calls at compile and link time.
- **Hardware-first ergonomics:** Native register/bitfield blocks, volatile polling, explicit atomics, cache/TLB/wait intrinsics, pinned-register inline `asm`, predictable C-ordered layouts with `let Struct { ... } = val;` destructuring, lexical effect scope blocks, effect-typed function pointers, and lightweight generics without trait-solver bloat.
- **Zero-boilerplate workflow:** Built-in RISC-V (`machine`/`supervisor`), ARM, AArch64 (`el1`/`el2`), and x86_64 unikernel profiles auto-generate linker scripts and boot directly into QEMU in under 100ms via `mantle run` and `mantle test`.
- **Pure-Rust, zero-dependency compiler:** Emits readable LLVM IR compiled with `clang` and `ld.lld`—no C++ `libLLVM` build step.

## Example: Bare-Metal UART Hello (`riscv64` QEMU `virt`)

```rust
// Turnkey bare-metal entry: zero assembly, zero linker script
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
fn kmain() -> ! {
    uart_puts("hello from mantle\n");
    Power.finisher = 0x5555;
    loop {
        cpu_wait();
    }
}
```

Run it directly—no linker script or QEMU flags required (see [examples/hello_uart.mantle](examples/hello_uart.mantle) for the manual `@entry @naked` variant, or [examples/bootloader/](examples/bootloader/README.md) for a full 2-stage M-mode → S-mode bootloader receiving `@entry(hartid, dtb)`):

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

Install **Mantle Language Support** (`mantle-lang.mantle`) from the [VS Code Marketplace](https://marketplace.visualstudio.com/items?itemName=mantle-lang.mantle) or [Open VSX](https://open-vsx.org/extension/mantle-lang/mantle) (Cursor, Windsurf, VSCodium), or see [editors/README.md](editors/README.md) for Neovim, Helix, `bat`, and Shiki setup.

## CLI Usage

```sh
mantle new   <name> [--board <name>]   # Create a new Mantle project directory with starter code
mantle init  [--board <name>]          # Initialize mantle.toml + src/main.mantle in `.`
mantle check [target] [--host]         # Lex, parse, typecheck, and run static safety checks
mantle build [target] [options]        # Compile, link, and run ELF + .stack_sizes audit (or host `.o` with `--host`)
mantle run   [target] [options]        # Build and boot in QEMU (or custom target.runner)
mantle test  [target] [options]        # Build and run @test functions in QEMU (or natively with `--host`)
mantle size  [target] [--json]         # Display Flash/RAM section sizes & .stack_sizes call tree
mantle disasm [target] [options]       # Build and disassemble linked ELF via llvm-objdump/objdump
mantle clean [target]                  # Remove .mantle/ build artifacts
mantle fmt   [--check] [paths...]      # Format .mantle files in-place (or verify with --check)
mantle lsp   [--board <name>]          # Run the Mantle Language Server over stdio (JSON-RPC 2.0; includes semantic tokens)
mantle svd   <chip.svd> [-o out.mantle] # Generate mmio blocks, enums, & IRQ constants from SVD
```

For editor integration and syntax highlighting (VS Code extension in [editors/vscode/](editors/vscode/), plus Neovim, Helix, Zed, `bat`, and Shiki), see [editors/README.md](editors/README.md) and the standalone TextMate grammar at [editors/syntaxes/mantle.tmLanguage.json](editors/syntaxes/mantle.tmLanguage.json).

`[target]` can be a single `.mantle` file, a project or `[workspace]` directory, a `mantle.toml` path, or omitted (auto-loads `./mantle.toml`).

Common options:
- `--board <name>` — target board profile (`riscv64-qemu-virt`, `riscv64-qemu-virt-fp`, `riscv32-esp32c3`, `aarch64-qemu-virt`, `arm-cortex-m0+`, `arm-cortex-m4`, `arm-cortex-m4f`, `arm-cortex-m4-qemu`, `arm-cortex-m33`, `x86_64-freestanding`, `x86_64-pvh`; default: `riscv64-qemu-virt`)
- `--host` — compile/test natively on the host CPU (auto-detects Linux/macOS `x86_64`/`aarch64` triple) for `test`, `build --format obj`, and `check`; skips QEMU, linker scripts, and bare-metal ELF audits while rejecting hardware-only constructs (`E0801`)
- `--privilege <mode>` — target privilege mode (`machine` or `supervisor` on RISC-V, `el1` or `el2` on AArch64)
- `--opt <0|2|z>` — optimization level (default: `2`)
- `--format <elf|bin|hex|obj>` — output format for `build` (`elf`, flat binary `bin`, Intel HEX `hex`, or relocatable host object `obj` with `--host`; default: `elf`, or `obj` when `--host` is passed)
- `--json` — for `size`, emit machine-readable JSON for CI footprint/stack tracking (`{ "members": [...] }` for workspaces)
- `--link-obj <path>` — link an additional external `.o`/`.a` object or archive (repeatable; also configurable via `extra_objects` / `libs` in `mantle.toml`)
- `--filter <substr>` — for `test`, run only `@test` / `@test(should_trap)` functions matching substring
- `--timeout <secs>` — for `test`, set runner timeout in seconds (default: `30`; overrides `[test].timeout`)
- `--workspace` — run `check`/`build`/`test`/`size`/`clean` across all members of the enclosing `[workspace]`
- `-p`, `--member <name-or-path>` — target specific workspace member(s) by package name or path (repeatable)
- `-j`, `--jobs <N>` — parallel worker threads for workspace commands (default: available CPU parallelism)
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
# privilege = "supervisor"   # "machine"|"supervisor" (RISC-V), "el1"|"el2" (AArch64)
opt = "2"

[memory]
# flash = { origin = 0x0800_0000, length = "512K" }
ram = { origin = 0x8000_0000, length = "128M" }
stack = "64K"
# linker_script = "custom.ld"

# Optional per-package `[test]` override (used only by `mantle test`, isolated in `.mantle/build/test/`):
# [test]
# entry = "tests/tests.mantle"
# board = "x86_64-pvh"
# ram = { origin = 0x0010_0000, length = "64M" }
# stack = "64K"
# timeout = 60               # runner timeout in seconds (default: 30)
```

Multi-package repositories can declare a root `[workspace]` manifest (`members = ["abi", "kernel", "user/*"]`, optional `exclude = [...]`) to run `mantle check`, `build`, `test`, `size [--json]`, and `clean` across members in parallel (`-j <N>`, `--workspace`, `-p <member>`).

Include other source files using explicit relative paths—either namespaced (`import uart from ...;` for `uart.puts(...)`) or flat (`import "...";`):

```rust
import uart from "drivers/uart.mantle";
import "arch/riscv64/trap.mantle";
```

Then run `mantle check`, `mantle build`, or `mantle run` from the project directory.

## Building with an AI Agent

Point your coding agent at [`skills/mantle/SKILL.md`](skills/mantle/SKILL.md) (standard Agent Skill) or [`llms.txt`](llms.txt) for a concise map of Mantle's language syntax, bare-metal safety rules, error codes, and common C/Rust muscle-memory pitfalls. Contributors working on the Mantle compiler itself should read [`AGENTS.md`](AGENTS.md).

## Documentation

- [Language Guide](docs/language-guide.md) — types, `mmio` blocks, `wait`, structs & `let Struct { ... } = val;` destructuring, `@linear` move-only handles, enums, fixed arrays, user-defined static effects (`@effect`/`@forbid`/`@requires`/`@provides`, scoped blocks, effect-typed `fn` pointers), inline `asm`, imports, and `mantle.toml`
- [Bare-Metal Safety & Audits](docs/bare-metal-safety.md) — MMIO rules, volatile polling, `@linear` must-consume-once resource handle checking, built-in & user-defined static call-graph effects, `@allow(...)`, `--host` guardrails, `.stack_sizes` budget enforcement, and zero-hidden-runtime-call auditing
- [Architecture & Design](DESIGN.md) — compiler pipeline, MIR/LLVM IR lowering, linker generation, and roadmap
- [Roadmap & Gap Tracker](docs/roadmap.md) — Tier 1/2/3 safety hardening, language expansions, and tooling progress
- [Examples](examples/README.md) — flagship programs (`hello_uart`, `timer_scheduler`, `uart_shell`, `cortex_m4_blinky`, `aarch64_uart`, `hello_unikernel`, `virtio_unikernel`, `virtio_net`, `bootloader`) and inspection recipes
- [`core/` Library](core/) — zero-bloat auditable `Option`, `Result`, `Ring<T, N>`, `Slab<T, N>`, `Arena`, `SpinLock`/`IrqSpinLock`, `PhysAddr`/`VirtAddr`/`UserPtr<T>`, `BufWriter`, and VirtIO MMIO/queue reference building blocks (run `mantle test core` or `mantle test --host core`)
- [`examples/host_model_check.mantle`](examples/host_model_check.mantle) — native host bounded model checking & 70k-step property testing (`mantle test --host examples/host_model_check.mantle`) plus relocatable host `.o` C-ABI interop (`mantle build --host --format obj`)

## License

Licensed under the [MIT License](LICENSE).
