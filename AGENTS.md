# AGENTS.md — Mantle Bare-Metal Programming Language

## Contributing to `mantle`

- **Minimal dependencies:** Keep `Cargo.toml` free of heavy third-party dependencies (currently zero external crates, pure Rust `std`) and 100% free of C++ `libLLVM` bindings. Native codegen stays pure-Rust MIR → textual `.ll` (opaque pointers) → external `clang` + `ld.lld`.
- **Verification commands:** Before finishing changes, run:
  ```sh
  cargo fmt --all --check
  cargo clippy --all-targets -- -D warnings
  RUSTFLAGS="-D warnings" cargo test
  cargo build --release
  ./target/release/mantle run examples/hello_uart.mantle
  ```
- **Compiler & bare-metal invariants:**
  - **Strict MMIO hygiene:** Every `mmio` load/store must emit exact-width LLVM `load volatile`/`store volatile` at `base + offset`. `w1c` bitfield writes MUST emit a direct volatile store without a prior read. `wo` reads and `wo` bitfield writes MUST remain compile errors (`E0102`/`E0103`).
  - **Zero hidden runtime calls:** All emitted LLVM functions carry `nounwind nobuiltin`, `clang` runs with `-ffreestanding -fno-builtin -nostdlib`, and aggregate initializers (especially `[val; N]`) must lower in-place via explicit MIR loops rather than large SSA aggregates that trigger stealth `memset`/`memcpy`. Never weaken `BANNED_RUNTIME_SYMBOLS` in `src/stack_audit.rs`.
  - **Exact `.stack_sizes` verification:** Keep `-fstack-size-section` enabled in `src/driver.rs` and preserve `.stack_sizes` parsing + call-graph stack-budget enforcement in `src/stack_audit.rs` (including `@allow(recursion; max_depth = N)` multiplication and `asm` tail/call edge discovery).
  - **RISC-V code model:** Keep `-mcmodel=medany` on `riscv64-qemu-virt` (RAM starts at `0x8000_0000`, which exceeds `medlow`'s signed 32-bit range).
  - **`@naked` functions:** Must contain only `asm(...)` statements and emit zero `alloca` instructions in `src/codegen_llvm.rs`.
  - **Attribute & module conventions:** Safety opt-outs use stackable `@allow(<rule>[; k = v, ...])` (e.g. `@allow(recursion; max_depth = 16)`). Multi-file inclusion uses explicit relative file paths (`import "drivers/uart.mantle";`) with `FileMap` per-file span diagnostics—do **not** reintroduce `mod.mantle` or implicit directory-to-submodule discovery.
  - **Docs in sync:** Whenever syntax, attributes, error codes, CLI flags, or `mantle.toml` fields change, update `docs/language-guide.md`, `docs/bare-metal-safety.md`, `skills/mantle/SKILL.md`, and `DESIGN.md`.
- **Commit messages:** Keep commits concise and descriptive (Conventional Commits style such as `feat:`, `fix:`, `docs:`, `test:`, `refactor:` preferred).

## Writing Direct-to-Hardware Software in Mantle

1. **Check the environment first:** Ensure `clang`, `ld.lld`, and `qemu-system-riscv64` are on `PATH` (see `README.md` if `ld.lld` needs symlinking from the Rust sysroot).
2. **Load authoritative docs before writing `.mantle` code:** Read `skills/mantle/SKILL.md` (or `llms.txt`), `docs/language-guide.md`, and `docs/bare-metal-safety.md`.
3. **Iterate with the fast loop:**
   - `mantle check <target>` — millisecond frontend + MMIO/`wait`/effect/SMP/recursion checks (no linker/QEMU needed).
   - `mantle build <target> --emit-ll --emit-ld` — inspect generated LLVM IR, generated `link.ld`, `.text` size, and worst-case `.stack_sizes` stack usage.
   - `mantle run <target>` / `mantle test <target>` — compile, link, audit, and boot or run `@test` suites in QEMU in ~80 ms.
4. **Respect Mantle's safety rules (don't fight them with C habits):**
   - Declare hardware registers in `mmio` blocks with accurate `ro`/`wo`/`rw`/`w1c` modes rather than raw integer casts.
   - Use `wait <cond>;` for hardware status polling (not `while !cond {}`); `<cond>` must read an `mmio` register, atomic, or `*volatile`/`[]volatile` location directly or via a helper.
   - Prefer turnkey `@entry fn kmain() -> !` (or combine `@entry` + `@naked` on `_start() -> !` with `asm("la sp, __stack_top; tail kmain", options(noreturn));` for manual assembly boot).
   - Use `@allow(recursion; max_depth = N)` for intentional bounded recursion instead of trying to hide recursion from the call graph.
   - Use explicit relative `import "path/to/file.mantle";` or `[dependencies]` package imports (e.g. `core/ring.mantle`), mark public module APIs/fields with `export` (and `export const fn` for `static` constructors), and configure `[target]`, `[memory.<name>]`, and stack budgets in `mantle.toml`.
