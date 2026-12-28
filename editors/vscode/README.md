# ZIL for Visual Studio Code

Lightweight VS Code client connecting to the official `zil-lsp` stdio server.

## Build `zil-lsp`

```sh
cargo build --locked --release -p zil-ide --features lsp --bin zil-lsp
```

Place `target/release/zil-lsp` (or `zil-lsp.exe` on Windows) on your `PATH`, or configure `"zil.server.path"` in VS Code settings. No external proof tools (Lean, Z3, cvc5) are required.

## Local Development Launch

1. Install the LSP client library inside `editors/vscode/`:
   ```sh
   npm install --no-save vscode-languageclient
   ```
2. Open `editors/vscode/` in VS Code and press `F5` (Extension Development Host).
3. Open any ZIL project containing `Zil.toml` (for example `examples/mainline/zui-integrated`).

## Capabilities

- Multi-file unsaved Layer-1 diagnostics with structured related locations
- Go to definition, hover, and semantic completion (non-blocking during background Verify)
- Cross-file semantic references, safe rename (preserving `.zilp` sidecar and inline contract bindings), and verified deterministic quick fixes
- Full text-buffer editing support for `.zil` and `.zilp` files
