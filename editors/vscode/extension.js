// Starts `dtective lsp` for devicetree sources and C, again when `dtective.path` changes, shows the
// build it reads in the status bar and opens the dtective explorer on the line under the cursor.
const fs = require('fs');
const path = require('path');
const vscode = require('vscode');
const { LanguageClient } = require('vscode-languageclient/node');

let client;
const builds = new Map(); // document URI -> the last dtective/build notification for it

// `dtective.path` when set, else the binary that the platform's package of the extension carries in bin/,
// else dtective on the PATH.
function program(context) {
  const set = vscode.workspace.getConfiguration('dtective').get('path');
  if (set) return set;
  const own = context.asAbsolutePath(path.join('bin', process.platform === 'win32' ? 'dtective.exe' : 'dtective'));
  if (!fs.existsSync(own)) return 'dtective';
  if (process.platform !== 'win32') fs.chmodSync(own, 0o755); // a vsix may not keep the mode
  return own;
}

function activate(context) {
  // A client that failed to start cannot start again, so a new path takes a new client.
  const start = () => {
    const cfg = vscode.workspace.getConfiguration('dtective');
    client = new LanguageClient(
      'dtective',
      'dtective',
      { command: program(context), args: ['lsp'] },
      {
        // In C and C++ the server only answers hovers on node macros.
        documentSelector: [
          { scheme: 'file', pattern: '**/*.{dts,dtsi,dtso,overlay}' },
          { scheme: 'file', language: 'c' },
          { scheme: 'file', language: 'cpp' },
        ],
        initializationOptions: { dtective: { builds: cfg.get('builds'), inlayHints: cfg.get('inlayHints') } },
        synchronize: { configurationSection: 'dtective' },
        markdown: { isTrusted: { enabledCommands: ['dtective.open'] } },
      },
    );
    client.onNotification('dtective/build', (b) => {
      builds.set(vscode.Uri.parse(b.uri).toString(), b);
      show();
    });
    client.start().catch(() => {}); // the client shows the error itself
  };

  const bar = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Right, 100);
  bar.command = 'dtective.pickBuild';
  const show = () => {
    const ed = vscode.window.activeTextEditor;
    const b = ed && builds.get(ed.document.uri.toString());
    if (!b || !b.build) return bar.hide();
    const what = b.stale ? 'built before this file changed' : b.build.board;
    bar.text = `$(search) dtective: ${b.build.name} · ${what}`;
    bar.tooltip = b.build.dir;
    bar.backgroundColor = b.stale ? new vscode.ThemeColor('statusBarItem.warningBackground') : undefined;
    bar.show();
  };

  context.subscriptions.push(
    bar,
    vscode.window.onDidChangeActiveTextEditor(show),
    vscode.workspace.onDidChangeConfiguration(async (e) => {
      if (!e.affectsConfiguration('dtective.path')) return;
      await client.dispose().catch(() => {});
      start();
    }),
    vscode.commands.registerCommand('dtective.pickBuild', async () => {
      const ed = vscode.window.activeTextEditor;
      const b = ed && builds.get(ed.document.uri.toString());
      if (!b) return;
      const items = b.builds.map((c) => ({
        label: c.name,
        description: c.board,
        detail: c.dir,
        picked: b.build && c.dir === b.build.dir,
      }));
      const title = `Builds that read ${path.basename(ed.document.uri.fsPath)}`;
      const pick = await vscode.window.showQuickPick(items, { title });
      if (pick) await vscode.commands.executeCommand('dtective.useBuild', pick.detail);
    }),
    // From a hover link with {build, file, line}, else at the cursor.
    vscode.commands.registerCommand('dtective.open', (at) => {
      const ed = vscode.window.activeTextEditor;
      if (!at || !at.file) {
        if (!ed) return;
        const b = builds.get(ed.document.uri.toString());
        at = {
          build: b && b.build && b.build.dir,
          file: ed.document.uri.fsPath,
          line: ed.selection.active.line + 1,
        };
      }
      const args = ['--at', `${at.file}:${at.line}`];
      if (at.build) args.push('--build', at.build);
      const term = vscode.window.createTerminal({
        name: 'dtective',
        shellPath: program(context),
        shellArgs: args,
      });
      term.show();
    }),
  );
  start();
}

function deactivate() {
  return client && client.stop();
}

module.exports = { activate, deactivate };
