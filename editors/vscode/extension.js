// Minimal VS Code client for `zil-lsp` (uses `vscode-languageclient` when installed).
// Provides multi-file diagnostics, navigation, completion, references, safe rename
// (including `.zilp` sidecar text editing and contract binding), and verified quick fixes.
'use strict';

const vscode = require('vscode');

let client;

async function activate(context) {
  let LanguageClient;
  let TransportKind;
  try {
    ({ LanguageClient, TransportKind } = require('vscode-languageclient/node'));
  } catch (err) {
    vscode.window.showErrorMessage(
      'ZIL extension requires `vscode-languageclient` (`npm install vscode-languageclient` in `editors/vscode`).'
    );
    return;
  }

  const config = vscode.workspace.getConfiguration('zil');
  const command = config.get('server.path') || process.env.ZIL_LSP_BIN || 'zil-lsp';

  const serverOptions = {
    command,
    args: [],
    transport: TransportKind.stdio,
  };

  const clientOptions = {
    documentSelector: [
      { scheme: 'file', language: 'zil' },
      { scheme: 'file', language: 'zilp' },
    ],
    synchronize: {
      fileEvents: [
        vscode.workspace.createFileSystemWatcher('**/*.zil'),
        vscode.workspace.createFileSystemWatcher('**/*.zilp'),
        vscode.workspace.createFileSystemWatcher('**/Zil.toml'),
      ],
    },
  };

  client = new LanguageClient('zil-lsp', 'ZIL Language Server', serverOptions, clientOptions);

  const statusBar = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 10);
  statusBar.text = 'ZIL: Ready';
  statusBar.show();
  context.subscriptions.push(statusBar);

  await client.start();
}

function deactivate() {
  return client ? client.stop() : undefined;
}

module.exports = { activate, deactivate };
