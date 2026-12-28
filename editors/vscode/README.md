# ZIL for Visual Studio Code

Lightweight VS Code client connecting to the official `zil-lsp` stdio server.

## Build `zil-lsp`

```sh
cargo build --locked --release -p zil-ide --features lsp --bin zil-lsp
```

Place `target/release/zil-lsp` (or `zil-lsp.exe` on Windows) on your `PATH`, or configure `"zil.server.path"` in VS Code settings.

## Local Development Launch

1. Install the LSP client library inside `editors/vscode/`:
   ```sh
   npm install --no-save vscode-languageclient
   ```
2. Open `editors/vscode/` in VS Code and press `F5` (Extension Development Host).
3. Open any ZIL project containing `Zil.toml` (for example `examples/mainline/zui-integrated`).

## Available Commands

- **ZIL: Prove Current File / Project** (`zil.prove`) — explicitly invokes Layer-2 formal verification over unsaved `.zil` and `.zilp` buffers.
- **ZIL: Prove Strict** (`zil.proveStrict`) — requires independently checked proof objects (`--strict`).
- **ZIL: Cancel Active Proof** (`zil.cancelProve`) — immediately cancels an in-flight proof and terminates external solver subprocesses.
