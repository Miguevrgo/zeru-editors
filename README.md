# Zeru Editor Support

Highlighting, indentation and a language server for the
[Zeru](https://github.com/Miguevrgo/Zeru) programming language.

| Editor | Highlighting | Indentation | Language server |
|---|---|---|---|
| [Neovim 0.11+](#neovim) | yes | yes | yes, set up by the plugin |
| [Emacs](#emacs) | yes | yes | yes, through eglot |
| [Kakoune](#kakoune) | yes | yes | yes, through kakoune-lsp |
| [Vim](#vim) | yes | no | no |
| [VS Code](#vs-code) | yes | brackets and comments | yes |
| [Helix](#helix) | yes | basic | yes |

## The language server

`zeru-lsp`, built from `server/`, gives:

- syntax errors as you type, and the compiler's own errors when a file is opened or saved,
  with its help and, when it names one edit, a quick fix that makes it
- hover with signatures and documentation, go to definition, references and rename
- inferred types shown after each name, as `var n = 3` getting `: i32`, and parameter
  names before arguments
- completion with signatures, documentation and argument placeholders: only types where
  a type goes, module names inside `import std.`, and only what may be called from the
  current file. Matching types rank first in annotated initializers, assignments to locals,
  return values and call arguments
- std modules, types and functions not imported yet: accepting `HashMap` adds
  `import std.collections.hashmap::{HashMap};`
- signature help, document symbols, highlighting by meaning, and formatting with `zeru fmt`

- workspace symbol search, references and rename across unopened project files
- code actions to add an inferred type to a local or generate a constructor on a
  non-generic struct with fields and no existing `new` method

The server takes incremental UTF-16 edits. It reparses the edited file, reuses
unchanged modules and the standard library, and rebuilds import links when
module paths change. Project-wide requests index the workspace folders the
client sends, skipping hidden directories, build outputs and symlinks.

It needs `zeru` in `~/.zeru/bin` or on the `PATH`, installed with the
[Zeru installer](https://github.com/Miguevrgo/Zeru#-installation), to report the compiler's
errors and to format. `zeru update --stable` installs the latest release, and
`zeru update` the latest build of main. Building from source requires Rust and Cargo.

## Installation

Neovim users can skip directly to [Neovim](#neovim). For other editors on
Linux and macOS (x64 or ARM64), install the server on your PATH:

```sh
git clone https://github.com/Miguevrgo/zeru-editors ~/zeru-editors
sh ~/zeru-editors/install.sh
```

The installer uses curl, tar and sha256sum or shasum. It downloads the
[nightly release](https://github.com/Miguevrgo/zeru-editors/releases/tag/nightly),
rebuilt from each commit to main whose tests pass, and checks the archive
against its `SHA256SUMS` before installing `~/.local/bin/zeru-lsp` and
`~/.local/parser/zeru.so`. Run it again to update; it downloads only when the
nightly changed. Pass another prefix as the first argument if needed. Add the
prefix's `bin` directory to PATH. For a manual install, download the archive
for your platform from the nightly and extract the executables. To build just the server from source:

```sh
cargo install --locked --path ~/zeru-editors/server
```

## Neovim

With [lazy.nvim](https://github.com/folke/lazy.nvim):

```lua
{ "Miguevrgo/zeru-editors", lazy = false }
```

Restart Neovim and open a `.zr` file. On first use the plugin downloads and
verifies the nightly into `stdpath("data")/zeru`. Later starts use the local
copy and check in the background for a newer nightly, which the next start uses. No Rust, Node or Tree-sitter CLI is required.
Flash's existing Treesitter mapping (`S` in LazyVim) uses the grammar to
select nested statements, blocks, functions and types. No keys are remapped.

Set `vim.g.zeru_auto_install = false` before loading the plugin to disable
downloads. You can then use a local Cargo release build or `zeru-lsp` on PATH
and a parser on the runtime path. Vim syntax remains available without it.

The plugin sets the filetype, highlighting,
indentation and the language server. With LazyVim's keys, `K` shows the documentation,
`gd` goes to the definition, `gr` lists references, `<leader>cr` renames, and completion
pops up as you type. `:Lazy update zeru-editors` updates the plugin.

With blink.cmp, set `signature = { enabled = true }` in its options to
show call signatures automatically.

### If something does not work

- **Everything is white:** lazy is still on an older version of the plugin, pinned by
  `lazy-lock.json`. Run `:Lazy update zeru-editors` and restart.
- **Only syntax errors, none from the compiler:** the server cannot find `zeru`. Update
  Zeru, or point the server at it (setting `ZERU_PATH` in the environment does the same):

  ```lua
  vim.lsp.config("zeru", { init_options = { zeruPath = "/path/to/zeru" } })
  ```

- **No types after names:** inlay hints are off; `:lua vim.lsp.inlay_hint.enable()` turns
  them on.
- **No completion or hover at all:** `:checkhealth vim.lsp` should show the `zeru` client
  attached. Check `:messages` for installer errors. Reopen Neovim to retry.

## Emacs

Install the server as above, then add this to your init file:

```elisp
(add-to-list 'load-path "~/zeru-editors/emacs")
(require 'zeru-mode)

(with-eval-after-load 'eglot
  (add-to-list 'eglot-server-programs
               '(zeru-mode . ("zeru-lsp"))))
(add-hook 'zeru-mode-hook #'eglot-ensure)
```

`zeru-mode` highlights `.zr` files and indents one level per open bracket. The last three
lines start the language server through eglot, built into Emacs 29 and later; without
them the mode works on its own.

## Kakoune

Install the server as above, then load the script with
[kakoune-lsp](https://github.com/kakoune-lsp):

```kak
source ~/zeru-editors/kakoune/zeru.kak
hook global WinSetOption filetype=zeru %{ lsp-enable-window }
```

The mode also works without kakoune-lsp. Omit the hook in that case.

## Vim

Highlighting only. With [vim-plug](https://github.com/junegunn/vim-plug):

```vim
Plug 'Miguevrgo/zeru-editors'
```

Or copy `ftdetect/zeru.vim` and `syntax/zeru.vim` into the same folders under `~/.vim`.

## VS Code

Install the server as above and install `zeru.vsix` from the same
[nightly](https://github.com/Miguevrgo/zeru-editors/releases/tag/nightly) using
**Extensions: Install from VSIX**. The client starts `zeru-lsp` from PATH in
trusted workspaces. Set `zeru.serverPath` to an absolute executable path to
override it. For development, run `npm ci` in `vscode/` before packaging.

## Helix

Install the server, merge [helix/languages.toml](helix/languages.toml) into
`~/.config/helix/languages.toml`, then install the parser and highlighting:

```sh
mkdir -p ~/.config/helix/runtime/grammars ~/.config/helix/runtime/queries/zeru
cp ~/.local/parser/zeru.so ~/.config/helix/runtime/grammars/
cp ~/zeru-editors/queries/zeru/highlights.scm ~/.config/helix/runtime/queries/zeru/
```

## Building the archives

Run `./package.sh` from Linux with Zig, Node, Tree-sitter CLI 0.26.9 and
Rust's x86_64 and aarch64 targets for Linux musl and Apple Darwin. The script
generates the structural grammar, runs its corpus and writes the four
archives to `dist/` and their checksums to `dist/SHA256SUMS`, as the nightly
workflow does on each push to main. The grammar
identifies declarations, statements and delimiters for editing. The LSP
and compiler handle expression validation.

## Layout

| Path | What it is |
|---|---|
| `tree-sitter/`, `queries/` | grammar, highlighting, folds, indentation and text objects |
| `server/` | the language server, in Rust |
| `ftdetect/`, `syntax/` | filetype and highlighting for Vim and Neovim |
| `ftplugin/`, `indent/`, `lsp/`, `plugin/` | Neovim settings, indentation and server setup |
| `emacs/` | `zeru-mode` |
| `kakoune/` | highlighting, indentation and server setup for Kakoune |
| `vscode/` | the VS Code extension |
