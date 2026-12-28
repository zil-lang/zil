// Minimal VS Code client for `zil-lsp` (uses `vscode-languageclient` when installed).
// Ordinary typing, navigation, references, rename, and quick fixes use standard LSP.
// Formal verification (`zil/prove`, `zil/cancelProve`) is strictly explicit.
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

  client.onNotification('zil/proofStatus', (params) => {
    if (!params) return;
    statusBar.text = `ZIL Prove: ${params.status || 'Unknown'}`;
  });

  const runProve = async (strictOverride) => {
    const editor = vscode.window.activeTextEditor;
    if (!editor) return;
    const cfg = vscode.workspace.getConfiguration('zil');
    const level = cfg.get('prove.level') || 'smt';
    const solver = cfg.get('prove.solver') || 'z3';
    statusBar.text = 'ZIL Prove: Running...';
    try {
      const res = await client.sendRequest('zil/prove', {
        uri: editor.document.uri.toString(),
        level,
        solver,
        strict: Boolean(strictOverride),
      });
      statusBar.text = `ZIL Prove: ${res.status} (${res.level})`;
    } catch (err) {
      statusBar.text = 'ZIL Prove: Cancelled/Error';
      vscode.window.showWarningMessage(`ZIL Prove: ${err.message || err}`);
    }
  };

  context.subscriptions.push(
    vscode.commands.registerCommand('zil.prove', () => runProve(false)),
    vscode.commands.registerCommand('zil.proveStrict', () => runProve(true)),
    vscode.commands.registerCommand('zil.cancelProve', async () => {
      await client.sendRequest('zil/cancelProve', {});
      statusBar.text = 'ZIL Prove: Cancelled';
    })
  );

  await client.start();
}

function deactivate() {
  return client ? client.stop() : undefined;
}

module.exports = { activate, deactivate };
