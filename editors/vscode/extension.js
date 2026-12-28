"use strict";

const os = require("node:os");
const path = require("node:path");
const vscode = require("vscode");
const { LanguageClient } = require("vscode-languageclient/node");

/** @type {LanguageClient | undefined} */
let client;

/** @type {vscode.OutputChannel | undefined} */
let outputChannel;

/** @type {vscode.FileSystemWatcher | undefined} */
let manifestWatcher;

function expandHome(filePath) {
  if (filePath.startsWith("~/") || filePath === "~") {
    return path.join(os.homedir(), filePath.slice(1));
  }
  return filePath;
}

async function startClient() {
  const cfg = vscode.workspace.getConfiguration("mantle");
  if (!cfg.get("server.enabled", true)) {
    return;
  }

  const rawPath = (cfg.get("server.path", "mantle") || "mantle").trim();
  const command = expandHome(rawPath);
  const board = (cfg.get("server.board", "") || "").trim();
  const args = ["lsp"];
  if (board.length > 0) {
    args.push("--board", board);
  }

  const serverOptions = {
    command,
    args,
  };

  const clientOptions = {
    documentSelector: [
      { scheme: "file", language: "mantle" },
      { scheme: "untitled", language: "mantle" },
    ],
    synchronize: {
      fileEvents: manifestWatcher,
    },
    outputChannel,
  };

  client = new LanguageClient(
    "mantle",
    "Mantle Language Server",
    serverOptions,
    clientOptions
  );

  try {
    await client.start();
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    outputChannel.appendLine(`Failed to start Mantle Language Server (${command} ${args.join(" ")}): ${msg}`);
    vscode.window.showWarningMessage(
      `Mantle Language Server could not start using "${rawPath}". Syntax highlighting remains active. Check "mantle.server.path" or ensure \`mantle\` is on PATH.`
    );
    client = undefined;
  }
}

async function stopClient() {
  if (!client) {
    return;
  }
  const active = client;
  client = undefined;
  try {
    await active.stop();
  } catch {
    // Ignore errors during shutdown if the server never finished starting.
  }
}

/**
 * @param {vscode.ExtensionContext} context
 */
async function activate(context) {
  outputChannel = vscode.window.createOutputChannel("Mantle Language Server");
  manifestWatcher = vscode.workspace.createFileSystemWatcher("**/{*.mantle,mantle.toml}");
  context.subscriptions.push(outputChannel, manifestWatcher);

  context.subscriptions.push(
    vscode.commands.registerCommand("mantle.restartServer", async () => {
      await stopClient();
      await startClient();
    })
  );

  context.subscriptions.push(
    vscode.workspace.onDidChangeConfiguration(async (event) => {
      if (event.affectsConfiguration("mantle.server")) {
        await stopClient();
        await startClient();
      }
    })
  );

  await startClient();
}

async function deactivate() {
  await stopClient();
}

module.exports = {
  activate,
  deactivate,
};
