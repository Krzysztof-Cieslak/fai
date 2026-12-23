# Fai for Visual Studio Code

Project dependencies restore in the background. The status bar shows restoration
progress or failure and opens the Fai output channel for details. Saved manifests
and locks trigger refreshed graphs; unsaved `fai.toml`/`fai.local.toml` buffers get
syntax feedback without publishing lockfiles.

Editor support for the [Fai](https://github.com/Krzysztof-Cieslak/fai) language:
syntax highlighting (a TextMate grammar) and full language intelligence through
the `fai lsp` language server.

The client is intentionally thin — all intelligence (diagnostics, hover,
go-to-definition, completion, signature help, symbols, references, rename, code
actions, inlay hints, semantic tokens, formatting) comes from the server, which
shares the same engine as `fai check` and `fai query`.

Go-to-definition on standard-library symbols opens real, read-only source files
from a versioned cache maintained by the server. No virtual-document provider or
additional editor configuration is needed.

## Requirements

The extension launches the `fai` executable. Install it (or build it from
source) and either put it on your `PATH` or point `fai.server.path` at it.

## Settings

| Setting | Default | Description |
| --- | --- | --- |
| `fai.server.path` | `fai` | Path to the launcher or the `bin/fai` client in a complete compiler installation. |
| `fai.server.args` | `[]` | Extra arguments appended to `fai lsp`. |
| `fai.examples` | `true` | Evaluate a file's closed `example` contracts on save, reporting a failing one as `FAI6001` without running `fai test`. Disable for a pure type-check. |
| `fai.trace.server` | `off` | Trace LSP traffic in the **Fai Language Server** output channel (`off`/`messages`/`verbose`). |

## Commands

- **Fai: Restart Language Server** (`fai.restartServer`) — restart the server(s),
  e.g. after rebuilding the `fai` binary.

## Multi-root workspaces

The extension starts one `fai lsp` server per workspace folder (each folder is a
separate Fai workspace with its own warm session), and starts/stops servers as
folders are added or removed. A `.fai` file that is **not** inside any workspace
folder still gets syntax highlighting, but no language-server features.

## Developing this extension

```sh
npm install
npm run check-types     # tsc --noEmit
npm run build           # esbuild → dist/extension.cjs
npm test                # tokenize samples/ and assert the grammar has no gaps
npm run package         # produce fai.vsix with @vscode/vsce
```

Press <kbd>F5</kbd> in VS Code (with this folder open) to launch an Extension
Development Host. The grammar is `syntaxes/fai.tmLanguage.json`; it mirrors the
Fai lexer in `compiler/src/syntax/` and is pinned by `npm test` against the repository's
`samples/` corpus so it cannot silently drift.

Required repository CI runs these checks and VSIX packaging for extension-only
changes without building the compiler. Full compiler changes also run the
grammar checks. CI uses Node 24 and `npm ci`; the manual Editors workflow runs the
same action. The packaged extension is uploaded as `fai-vscode-extension`.

### Smoke test

1. From the repository root, run `python3 scripts/compiler.py fetch-producer`
   and `python3 scripts/compiler.py ensure --profile ci`.
2. Set `fai.server.path` to the absolute path printed by `ensure`. Keep the
   adjacent `libexec/` and `sdk/` directories with the client.
3. Open the repository's `samples/` folder and open any `.fai` file.
4. Confirm syntax highlighting, and that edits produce diagnostics.
