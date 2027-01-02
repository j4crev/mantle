# Editor Integration & Syntax Highlighting

Mantle provides **editor-agnostic highlighting and IDE intelligence** through two open standards:

1. **LSP Semantic Tokens + Full IDE Features (`mantle lsp`)** — works in any LSP-capable editor (Neovim, Helix, Zed, Emacs, Sublime, VS Code/Cursor, etc.) with compiler-accurate highlighting for `mmio` blocks, registers, bitfields, `struct` vs `enum`, `@attributes`, `extern symbol`, and intrinsics, plus live diagnostics, hover, completions, go-to-definition, references, document symbols, inlay hints, and formatting.
2. **Standalone TextMate Grammar ([syntaxes/mantle.tmLanguage.json](syntaxes/mantle.tmLanguage.json))** — a single zero-dependency JSON grammar usable by Shiki, Monaco, GitHub, `bat`, Sublime Text, JetBrains TextMate bundles, and VS Code/forks.

---

## VS Code / Cursor ([vscode/](vscode/))

Install **Mantle Language Support** (`mantle-lang.mantle`) from the [VS Code Marketplace](https://marketplace.visualstudio.com/items?itemName=mantle-lang.mantle) or [Open VSX](https://open-vsx.org/extension/mantle-lang/mantle), grab the `.vsix` from [GitHub Releases](https://github.com/j4crev/mantle/releases), or install locally from [editors/vscode/](vscode/). It bundles the TextMate grammar, language configuration, and a `vscode-languageclient` wrapper for `mantle lsp` (semantic tokens, live diagnostics, hardware-aware hover, inlay hints, completions, go-to-definition, references, document symbols, and formatting).

```sh
cd editors/vscode
npm install
# Symlink into your VS Code extensions dir (or ~/.vscode-server/extensions for Remote-SSH):
ln -sfn "$(pwd)" ~/.vscode/extensions/mantle-lang.mantle-0.4.0
```

Then run **Developer: Reload Window** in VS Code. See [editors/vscode/README.md](vscode/README.md) for settings, `.vsix` packaging, and Marketplace publishing steps.

## Neovim (`nvim-lspconfig` / built-in `vim.lsp`)

```lua
vim.filetype.add({ extension = { mantle = "mantle" } })
vim.api.nvim_create_autocmd("FileType", {
  pattern = "mantle",
  callback = function()
    vim.lsp.start({
      name = "mantle-lsp",
      cmd = { "mantle", "lsp" },
      root_dir = vim.fs.root(0, { "mantle.toml", ".git" }),
    })
  end,
})
```

Neovim 0.9+ automatically applies `textDocument/semanticTokens/full` from `mantle lsp` for syntax highlighting.

## Helix (`~/.config/helix/languages.toml`)

```toml
[language-server.mantle-lsp]
command = "mantle"
args = ["lsp"]

[[language]]
name = "mantle"
scope = "source.mantle"
file-types = ["mantle"]
roots = ["mantle.toml"]
comment-token = "//"
language-servers = ["mantle-lsp"]
auto-format = true
```

## `bat` (CLI Syntax Highlighting)

```sh
mkdir -p "$(bat --config-dir)/syntaxes"
cp editors/syntaxes/mantle.tmLanguage.json "$(bat --config-dir)/syntaxes/"
bat cache --build
bat examples/hello_uart.mantle
```

## Shiki (Web Docs & Code Viewers)

```ts
import fs from "node:fs";
import { createHighlighter } from "shiki";

const mantleGrammar = JSON.parse(
  fs.readFileSync("editors/syntaxes/mantle.tmLanguage.json", "utf8"),
);
const highlighter = await createHighlighter({
  themes: ["github-dark"],
  langs: [mantleGrammar],
});
const html = highlighter.codeToHtml(code, { lang: "mantle", theme: "github-dark" });
```
