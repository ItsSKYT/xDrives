import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const cargoHome = process.env.CARGO_HOME || path.join(os.homedir(), ".cargo");
const cargoBin = path.join(cargoHome, "bin");
const cargoExe = path.join(
  cargoBin,
  process.platform === "win32" ? "cargo.exe" : "cargo",
);
const localBin = path.join(root, "node_modules", ".bin");

process.env.CARGO_HOME = cargoHome;
process.env.PATH = [cargoBin, localBin, process.env.PATH ?? ""].join(
  path.delimiter,
);

const [cmd, ...args] = process.argv.slice(2);
if (!cmd) {
  console.error("usage: with-cargo <command> [args...]");
  process.exit(1);
}

if (!existsSync(cargoExe)) {
  console.error(
    `cargo not found at ${cargoExe}\nInstall Rust from https://rustup.rs and reopen the terminal.`,
  );
  process.exit(1);
}

function resolve(command) {
  if (command === "cargo") {
    return { file: cargoExe, argv: args };
  }
  if (command === "tauri") {
    const cli = path.join(root, "node_modules", "@tauri-apps", "cli", "tauri.js");
    if (!existsSync(cli)) {
      console.error(`Tauri CLI not found at ${cli}\nRun npm install.`);
      process.exit(1);
    }
    return { file: process.execPath, argv: [cli, ...args] };
  }
  return { file: command, argv: args };
}

const { file, argv } = resolve(cmd);
const child = spawn(file, argv, {
  stdio: "inherit",
  env: process.env,
  windowsHide: false,
});

child.on("error", (err) => {
  console.error(err.message);
  process.exit(1);
});
child.on("exit", (code, signal) => {
  if (signal) process.kill(process.pid, signal);
  process.exit(code ?? 1);
});
