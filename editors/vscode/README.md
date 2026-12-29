# Mantle Language Support for VS Code

Syntax highlighting and full Language Server Protocol (LSP) integration for the [Mantle](https://github.com/j4crev/mantle) bare-metal systems programming language.

## Features

- **TextMate Syntax Highlighting** (`syntaxes/mantle.tmLanguage.json`) for `.mantle` files, plus comment toggling, auto-closing brackets, and indentation rules.
- **Compiler-Accurate Semantic Tokens** via `mantle lsp` (`mmio` blocks, registers, bitfields, `@attributes`, `struct` vs `enum`, `extern symbol`, and intrinsics).
- **Hardware-Aware Hover** showing resolved MMIO register addresses (`base + offset`), access modes (`ro`/`wo`/`rw`/`w1c`), bitfield ranges, function attributes/signatures, and struct layouts.
- **Live Diagnostics** for MMIO access rules, `wait` polling safety, `@irq`/`@no_fp`/`@no_alloc` effects, SMP rules, and type errors.
- **Inlay Hints** for computed MMIO register addresses and `.stack_sizes` function stack usage.
- **Completions, Go-to-Definition, References, Document Symbols, and Formatting** (`mantle fmt`).

## Requirements

- The `mantle` CLI must be installed on your `PATH` (or configured via `mantle.server.path`). TextMate syntax highlighting still works even if `mantle` is not installed.

## Settings

| Setting | Default | Description |
| --- | --- | --- |
| `mantle.server.enabled` | `true` | Enable or disable `mantle lsp`. |
| `mantle.server.path` | `"mantle"` | Path to the `mantle` executable (supports `~/`). |
| `mantle.server.board` | `""` | Optional `--board <name>` fallback when no `mantle.toml` is found. |

## Commands

- **Mantle: Restart Language Server** (`mantle.restartServer`) — restart `mantle lsp` (useful after rebuilding the `mantle` binary).

## Local Installation & Testing

1. Install dependencies:
   ```sh
   cd editors/vscode
   npm install
   ```
2. Install locally into VS Code (choose one):
   - **VS Code Remote-SSH (Linux host):**
     ```sh
     ln -sfn "$(pwd)" ~/.vscode-server/extensions/mantle-lang.mantle-0.2.0
     ```
   - **Local desktop VS Code:**
     ```sh
     ln -sfn "$(pwd)" ~/.vscode/extensions/mantle-lang.mantle-0.2.0
     ```
   - **Package as `.vsix` (works anywhere via `Extensions: Install from VSIX...`):**
     ```sh
     npx @vscode/vsce package
     ```
3. Run **Developer: Reload Window** in VS Code and open any `.mantle` file (for example `examples/hello_uart.mantle`).

## Publishing to VS Code Marketplace & Open VSX

1. Claim the `mantle-lang` publisher (or update `"publisher"` in `package.json`) on:
   - [Visual Studio Marketplace](https://marketplace.visualstudio.com/manage) (create an Azure DevOps PAT with *Marketplace → Manage* scope)
   - [Open VSX Registry](https://open-vsx.org/) (used by Cursor, Windsurf, VSCodium, etc.; create namespace `mantle-lang` and an access token)
2. Package and verify locally (`vscode:prepublish` automatically syncs the TextMate grammar):
   ```sh
   npx @vscode/vsce package
   ```
3. Publish the verified `.vsix` to both registries:
   ```sh
   npx @vscode/vsce publish -p "$VSCE_PAT"
   npx ovsx publish mantle-*.vsix -p "$OVSX_PAT"
   ```
