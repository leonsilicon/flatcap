#!/usr/bin/env node
// Launcher: finds the native binary in the installed platform package and runs it.
import { spawnSync } from "node:child_process";
import { createRequire } from "node:module";
import path from "node:path";

const require = createRequire(import.meta.url);
const targets = {
  "darwin arm64": "flatcap-darwin-arm64",
  "linux x64": "flatcap-linux-x64-gnu",
};

function binaryPath() {
  if (process.env.FLATCAP_BINARY) return process.env.FLATCAP_BINARY;
  const platform = `${process.platform} ${process.arch}`;
  const target = targets[platform];
  if (!target) fail(`flatcap has no binary for ${platform}. Supported: ${Object.keys(targets).join(", ")}.`);
  if (process.platform === "linux" && !process.report.getReport().header.glibcVersionRuntime)
    fail("flatcap's Linux binary needs glibc; this system uses another C library.");
  try {
    return path.join(path.dirname(require.resolve(`${target}/package.json`)), "bin", "flatcap");
  } catch {
    return fail(`The ${target} package is not installed. Reinstall flatcap without --no-optional / --omit=optional.`);
  }
}

function fail(message) {
  console.error(`flatcap: ${message}`);
  process.exit(2);
}

const result = spawnSync(binaryPath(), process.argv.slice(2), { stdio: "inherit" });
if (result.error) fail(result.error.message);
process.exit(result.status ?? (result.signal ? 128 : 1));
