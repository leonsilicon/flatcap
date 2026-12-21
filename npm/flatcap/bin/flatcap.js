#!/usr/bin/env node
// Launcher: finds the native binary in the installed platform package and becomes it.
import { spawnSync } from "node:child_process";
import { accessSync, constants, existsSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";

const targets = {
  "darwin arm64": "flatcap-darwin-arm64",
  "linux x64": "flatcap-linux-x64-gnu",
};

function binaryPath() {
  if (process.env.FLATCAP_BINARY) return process.env.FLATCAP_BINARY;
  const platform = `${process.platform} ${process.arch}`;
  const target = targets[platform];
  if (!target) fail(`flatcap has no binary for ${platform}. Supported: ${Object.keys(targets).join(", ")}.`);
  try {
    const manifest = createRequire(import.meta.url).resolve(`${target}/package.json`);
    return path.join(path.dirname(manifest), "bin", "flatcap");
  } catch {
    return fail(`The ${target} package is not installed. Reinstall flatcap without --no-optional / --omit=optional.`);
  }
}

function fail(message) {
  console.error(`flatcap: ${message}`);
  process.exit(2);
}

/** Whether the binary is sure to start: a failed `execve` ends the process without a message of ours. */
function starts(binary) {
  // The loader of glibc, which the Linux binary needs.
  if (process.platform === "linux" && !existsSync("/lib64/ld-linux-x86-64.so.2")) return false;
  try {
    accessSync(binary, constants.X_OK);
    return path.isAbsolute(binary);
  } catch {
    return false;
  }
}

const binary = binaryPath();
const args = process.argv.slice(2);
// Replacing this process saves waiting for a second one, and signals reach the binary itself.
if (typeof process.execve === "function" && starts(binary)) {
  process.execve(binary, [binary, ...args], process.env);
}
const result = spawnSync(binary, args, { stdio: "inherit" });
if (result.error) {
  const { code, message } = result.error;
  if (code === "ENOENT" && process.platform === "linux" && existsSync(binary)) {
    fail("flatcap's Linux binary needs glibc; this system uses another C library.");
  }
  fail(message);
}
process.exit(result.status ?? (result.signal ? 128 : 1));
