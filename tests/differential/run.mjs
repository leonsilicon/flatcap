#!/usr/bin/env node
// Differential check: runs the JavaScript plugin (under Oxlint) and the Rust checker over the same files of
// one workspace and requires identical findings: file, rule, message and byte span.
//
//   node tests/differential/run.mjs --root <dir> [--settings <json file>] [--ignore <pattern>]... [--show 20]
import { execFileSync, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const repo = path.resolve(here, "../..");
const require = createRequire(import.meta.url);

export function compare({ root, settings = {}, ignore = [], binary, oxlint, show = 20 }) {
  const work = fs.mkdtempSync(path.join(os.tmpdir(), "flatcap-diff-"));
  try {
    const settingsFile = path.join(work, "settings.json");
    fs.writeFileSync(settingsFile, JSON.stringify(settings));
    const ignoreArgs = ignore.map((pattern) => `--ignore-pattern=${pattern}`);
    // Both tools run from the scratch directory with absolute paths, so a read-only checkout is never written to.
    const files = execFileSync(binary, ["--cwd", root, "--settings", `@${settingsFile}`, ...ignoreArgs, "--list-files"], {
      cwd: work,
      encoding: "utf8",
      maxBuffer: 1 << 28,
    })
      .split("\n")
      .filter(Boolean);

    const plugin = path.join(repo, "npm/eslint-plugin-flatcap/src/index.js");
    const rules = JSON.parse(
      execFileSync(
        process.execPath,
        ["--input-type=module", "-e", `import p from ${JSON.stringify(plugin)}; console.log(JSON.stringify(Object.keys(p.rules)))`],
        { encoding: "utf8" },
      ),
    );
    const config = path.join(work, "oxlintrc.json");
    fs.writeFileSync(
      config,
      JSON.stringify({
        categories: { correctness: "off" },
        jsPlugins: [{ name: "flatcap", specifier: plugin }],
        settings: { flatcap: settings },
        rules: Object.fromEntries(rules.map((name) => [`flatcap/${name}`, "error"])),
      }),
    );

    const expected = [];
    for (let index = 0; index < files.length; index += 1500) {
      const chunk = files.slice(index, index + 1500);
      const result = spawnSync(oxlint, ["-c", config, "-f", "json", ...chunk], {
        cwd: work,
        encoding: "utf8",
        maxBuffer: 1 << 29,
      });
      let parsed;
      try {
        parsed = JSON.parse(result.stdout);
      } catch {
        throw new Error(`oxlint produced no JSON (status ${result.status}):\n${result.stdout.slice(0, 500)}${result.stderr.slice(0, 2000)}`);
      }
      for (const d of parsed.diagnostics) {
        const match = /^flatcap\((.+)\)$/.exec(d.code ?? "");
        if (!match) continue;
        const span = d.labels?.[0]?.span ?? { offset: 0, length: 0 };
        expected.push(key(path.resolve(work, d.filename), `flatcap/${match[1]}`, span.offset, span.offset + span.length, d.message));
      }
    }

    const run = spawnSync(binary, ["--cwd", root, "--settings", `@${settingsFile}`, ...ignoreArgs, "--format", "json"], {
      cwd: work,
      encoding: "utf8",
      maxBuffer: 1 << 29,
    });
    if (run.status !== 0 && run.status !== 1) throw new Error(`flatcap-check failed (${run.status}): ${run.stderr}`);
    // The binary also has rules of its own (the Rust name-resolution rules), which the plugin has no part in.
    const actual = JSON.parse(run.stdout)
      .filter((f) => rules.includes(f.ruleId.replace(/^flatcap\//, "")))
      .map((f) => key(f.file, f.ruleId, f.start, f.end, f.message));

    const count = (list) => list.reduce((map, k) => map.set(k, (map.get(k) ?? 0) + 1), new Map());
    const want = count(expected);
    const got = count(actual);
    const missing = [];
    const extra = [];
    for (const [k, n] of want) for (let i = got.get(k) ?? 0; i < n; i++) missing.push(k);
    for (const [k, n] of got) for (let i = want.get(k) ?? 0; i < n; i++) extra.push(k);
    return { files: files.length, expected: expected.length, actual: actual.length, missing, extra, show };
  } finally {
    fs.rmSync(work, { recursive: true, force: true });
  }
}

const key = (file, rule, start, end, message) => [file, rule, start, end, message].join("\t");

export function defaultBinary() {
  return path.join(repo, "target/release/flatcap-check");
}
export function defaultOxlint() {
  return path.join(path.dirname(require.resolve("oxlint/package.json")), "bin/oxlint");
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const args = process.argv.slice(2);
  const option = (name) => args.flatMap((a, i) => (a === name ? [args[i + 1]] : []));
  const root = path.resolve(option("--root")[0] ?? ".");
  const settingsFile = option("--settings")[0];
  const settings = settingsFile ? JSON.parse(fs.readFileSync(settingsFile, "utf8")) : {};
  const result = compare({
    root,
    settings,
    ignore: option("--ignore"),
    binary: option("--binary")[0] ?? defaultBinary(),
    oxlint: option("--oxlint")[0] ?? defaultOxlint(),
    show: Number(option("--show")[0] ?? 20),
  });
  console.log(`${root}: ${result.files} files, JS plugin ${result.expected} findings, Rust ${result.actual} findings`);
  for (const [label, list] of [["only in JS plugin", result.missing], ["only in Rust", result.extra]]) {
    if (!list.length) continue;
    console.log(`${label}: ${list.length}`);
    for (const k of list.slice(0, result.show)) console.log(`  ${k.replaceAll("\t", " | ")}`);
  }
  process.exitCode = result.missing.length || result.extra.length ? 1 : 0;
}
