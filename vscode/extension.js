const vscode = require("vscode");
const { LanguageClient } = require("vscode-languageclient/node");

let client;

async function activate(context) {
    const command = vscode.workspace.getConfiguration("zeru").get("serverPath");
    const watcher = vscode.workspace.createFileSystemWatcher("**/*.zr");
    context.subscriptions.push(watcher);
    client = new LanguageClient("zeru", "Zeru", { command }, {
        documentSelector: [{ language: "zeru", scheme: "file" }],
        synchronize: { fileEvents: watcher },
    });
    await client.start();
}

function deactivate() {
    return client?.stop();
}

module.exports = { activate, deactivate };
