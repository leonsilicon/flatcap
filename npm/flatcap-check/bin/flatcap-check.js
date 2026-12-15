#!/usr/bin/env node
// Launcher: finds the native binary in the installed platform package and runs it.
import { spawnSync } from "node:child_process";
import { createRequire } from "node:module";
import path from "node:path";

const require = createRequire(import.meta.url);
const targets = {
  "darwin arm64": "flatcap-check-darwin-arm64",
  "linux x64": "flatcap-check-linux-x64-gnu",
};

function binaryPath() {
  if (process.env.FLATCAP_CHECK_BINARY) return process.env.FLATCAP_CHECK_BINARY;
  const target = targets[`${process.platform} ${process.arch}`];
  const platform = `${process.platform} ${process.arch}`;
  if (!target) fail(`flatcap-check has no binary for ${platform}. Supported: ${Object.keys(targets).join(", ")}.`);
  if (process.platform === "linux" && !process.report.getReport().header.glibcVersionRuntime)
    fail("flatcap-check's Linux binary needs glibc; this system uses another C library.");
  try {
    return path.join(path.dirname(require.resolve(`${target}/package.json`)), "bin", "flatcap-check");
  } catch {
    return fail(
      `The ${target} package is not installed. Reinstall flatcap-check without --no-optional / --omit=optional.`,
    );
  }
}

function fail(message) {
  console.error(`flatcap-check: ${message}`);
  process.exit(2);
}

const result = spawnSync(binaryPath(), process.argv.slice(2), { stdio: "inherit" });
if (result.error) fail(result.error.message);
process.exit(result.status ?? (result.signal ? 128 : 1));
