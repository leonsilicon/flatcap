#!/usr/bin/env node
// One-time setup for the flatcap-check packages (run once, by hand, by someone logged in to npm).
//
// npm only lets you configure a trusted publisher for a package that already exists, and the Release
// workflow publishes through trusted publishing only. So for each new package this publishes a 0.0.0
// placeholder, then registers .github/workflows/release.yml of leonsilicon/flatcap as its trusted
// publisher. Afterwards `git push origin main:production` publishes the real versions.
//
//   node scripts/bootstrap-flatcap-check-packages.mjs
//   DRY_RUN=1 node scripts/bootstrap-flatcap-check-packages.mjs   # print the commands, change nothing
//
// Requires npm >= 11.5.1 and `npm login` as an owner of the packages' scope (they are unscoped, so as
// the account that should own them). Safe to run again: a package that is already on npm is not
// republished, and its trust step is repeated.
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const repository = "leonsilicon/flatcap";
const workflow = "release.yml";
const packages = ["flatcap-check", "flatcap-check-darwin-arm64", "flatcap-check-linux-x64-gnu"];
const dryRun = Boolean(process.env.DRY_RUN);

function npm(args, options = {}) {
  console.log(`$ npm ${args.join(" ")}`);
  if (dryRun) return "";
  return execFileSync("npm", args, { stdio: options.capture ? ["inherit", "pipe", "inherit"] : "inherit", encoding: "utf8", ...options });
}

function onNpm(name) {
  try {
    execFileSync("npm", ["view", name, "version"], { stdio: "ignore" });
    return true;
  } catch {
    return false;
  }
}

const [major, minor, patch] = execFileSync("npm", ["--version"], { encoding: "utf8" }).trim().split(".").map(Number);
if (!(major > 11 || (major === 11 && (minor > 5 || (minor === 5 && patch >= 1)))))
  throw new Error(`npm >= 11.5.1 is required for \`npm trust\` (found ${major}.${minor}.${patch}).`);

const failures = [];
for (const name of packages) {
  try {
    if (onNpm(name)) {
      console.log(`${name} is already on npm; skipping the placeholder.`);
    } else {
      const directory = fs.mkdtempSync(path.join(os.tmpdir(), `${name}-placeholder-`));
      try {
        fs.writeFileSync(
          path.join(directory, "package.json"),
          `${JSON.stringify(
            {
              name,
              version: "0.0.0",
              description: "Placeholder; the real package is published by the leonsilicon/flatcap Release workflow.",
              license: "MIT",
              repository: { type: "git", url: `git+https://github.com/${repository}.git` },
              publishConfig: { access: "public" },
            },
            null,
            2,
          )}\n`,
        );
        fs.writeFileSync(path.join(directory, "README.md"), `# ${name}\n\nPlaceholder. See https://github.com/${repository}.\n`);
        npm(["publish", directory]);
      } finally {
        fs.rmSync(directory, { recursive: true, force: true });
      }
    }
    npm(["trust", "github", name, "--repo", repository, "--file", workflow, "--allow-publish", "--yes"]);
  } catch (error) {
    failures.push(name);
    console.error(`${name}: ${error.message}`);
  }
}
if (failures.length) {
  console.error(`\nFailed: ${failures.join(", ")}. Fix the error above and run the script again.`);
  process.exitCode = 1;
} else {
  console.log(dryRun ? "\nDry run: nothing was published or changed." : "\nDone. Push main to production to publish the real versions.");
}
