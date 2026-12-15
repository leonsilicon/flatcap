import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { after, test } from "node:test";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";
import { ESLint } from "eslint";
import parser from "@typescript-eslint/parser";
import plugin from "../npm/eslint-plugin-flatcap/src/index.js";
import { environment } from "../npm/eslint-plugin-flatcap/src/workspace.js";
import { scan, stats } from "../npm/eslint-plugin-flatcap/src/scan.js";

// Workspace scans (package walk, manifests, crate index, root Cargo.toml) are shared between files
// and re-collected only when a path they read has changed.

const base = fs.mkdtempSync(path.join(os.tmpdir(), "flatcap-scan-"));
after(() => fs.rmSync(base, { recursive: true, force: true }));
const write = (file, text) => {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, text);
  return file;
};
const json = (file, value) => write(file, JSON.stringify(value));
const turn = () => new Promise((resolve) => setImmediate(resolve));

let counter = 0;
// A fresh workspace per test, so scans of one never serve another.
function workspace() {
  const root = path.join(base, `ws${counter++}`);
  json(path.join(root, "package.json"), { private: true, type: "module", workspaces: ["packages/**"] });
  write(path.join(root, "eslint.config.js"), "export default [];\n");
  write(path.join(root, "Cargo.toml"), "[workspace]\nmembers = []\n");
  const crates = [];
  function crate(location, cargoName) {
    const dir = path.join(root, "packages", location);
    const name = `@-/${location.split("/").join(".")}`;
    json(path.join(dir, "package.json"), { name, type: "module" });
    write(path.join(dir, "README.md"), `# ${name}\n`);
    write(
      path.join(dir, "Cargo.toml"),
      `[package]\nname = "${cargoName ?? location.split("/").join("-")}"\nversion = "0.1.0"\n`,
    );
    write(path.join(dir, "src/lib.rs"), "pub fn ok() {}\n");
    const file = write(path.join(dir, "probe.ts"), "export {};\n");
    crates.push(location);
    cargo();
    return { dir, name, file };
  }
  function plain(location) {
    const dir = path.join(root, "packages", location);
    const name = `@-/${location.split("/").join(".")}`;
    json(path.join(dir, "package.json"), {
      name,
      type: "module",
      imports: {},
      exports: { ".": "./+.ts" },
    });
    write(path.join(dir, "README.md"), `# ${name}\n`);
    write(path.join(dir, "+.ts"), "export {};\n");
    return { dir, name, file: path.join(dir, "+.ts") };
  }
  function cargo() {
    const members = crates.map((loc) => `  "packages/${loc}"`).join(",\n");
    const deps = crates
      .map(
        (loc) =>
          `[workspace.dependencies.${loc.split("/").join("-")}]\npath = "packages/${loc}"`,
      )
      .join("\n\n");
    write(path.join(root, "Cargo.toml"), `[workspace]\nmembers = [\n${members}\n]\n\n${deps}\n`);
  }
  return { root, crate, plain, cargo, crates };
}

// What a rule sees for one file: the environment, and the context an engine passes.
function call(root, file, sourceCode = { text: "" }) {
  const env = environment({
    sourceCode,
    cwd: root,
    filename: file,
    settings: { flatcap: {} },
  });
  return scan(env);
}

async function messages(root, file) {
  const eslint = new ESLint({
    cwd: root,
    overrideConfigFile: true,
    overrideConfig: [
      {
        files: ["**/*.{js,ts}"],
        languageOptions: { parser },
        plugins: { flatcap: plugin },
        rules: { "flatcap/package-manifest": "error" },
      },
    ],
  });
  const [result] = await eslint.lintText("", { filePath: file });
  assert.equal(result.fatalErrorCount, 0, JSON.stringify(result.messages));
  return result.messages.map((m) => m.message).join("\n");
}

test("files in one turn that share a SourceCode share one scan and one check", async () => {
  const ws = workspace();
  const first = ws.crate("org/one");
  const second = ws.crate("org/two");
  await turn();
  const context = { text: "" };
  const before = { ...stats };
  const a = call(ws.root, first.file, context);
  const b = call(ws.root, second.file, context);
  const c = call(ws.root, first.file, context);
  assert.equal(a, b);
  assert.equal(a, c);
  assert.equal(stats.collects - before.collects, 1);
  assert.ok(stats.checks - before.checks <= 1);
  assert.deepEqual(a.packages.map((p) => p.name).sort(), [first.name, second.name]);
});

test("a later turn checks the paths the scan read, and reuses the scan when they are unchanged", async () => {
  const ws = workspace();
  const crate = ws.crate("org/one");
  const context = { text: "" };
  const snapshot = call(ws.root, crate.file, context);
  await turn();
  const before = { ...stats };
  assert.equal(call(ws.root, crate.file, context), snapshot);
  assert.equal(stats.checks - before.checks, 1);
  assert.equal(stats.collects - before.collects, 0);
});

test("a new SourceCode never inherits a trusted scan, as with ESLint's per-file SourceCodes", () => {
  const ws = workspace();
  const crate = ws.crate("org/one");
  call(ws.root, crate.file, { text: "" });
  const before = { ...stats };
  call(ws.root, crate.file, { text: "" });
  call(ws.root, crate.file, { text: "" });
  assert.equal(stats.checks - before.checks, 2);
  assert.equal(stats.collects - before.collects, 0);
});

test("packages without Cargo.toml and files outside packages never collect a scan", async () => {
  const ws = workspace();
  const plain = ws.plain("org/plain");
  const before = { ...stats };
  for (let index = 0; index < 5; index++) {
    assert.equal(await messages(ws.root, plain.file), "");
    assert.equal(await messages(ws.root, path.join(ws.root, "apps/site/index.ts")), "");
  }
  assert.equal(stats.collects - before.collects, 0);
  assert.equal(stats.checks - before.checks, 0);
});

// Each edit below happens between lints, as an editor's would. The next lint must see it.
test("edits to any manifest, an added package and a removed package are seen by the next lint", async () => {
  const ws = workspace();
  const one = ws.crate("org/one");
  const two = ws.crate("org/two");
  const root = path.join(ws.root, "eslint.config.js");
  assert.equal(await messages(ws.root, one.file), "");
  assert.equal(await messages(ws.root, root), "");
  const collects = stats.collects;
  assert.equal(await messages(ws.root, one.file), "");
  assert.equal(stats.collects, collects, "an unchanged workspace is not scanned again");

  // Cargo.toml of another package takes over this package's library name.
  write(
    path.join(two.dir, "Cargo.toml"),
    '[package]\nname = "org-one"\nversion = "0.1.0"\n',
  );
  assert.match(await messages(ws.root, one.file), /crate library name collides with .*org\/two/);
  write(path.join(two.dir, "Cargo.toml"), '[package]\nname = "org-two"\nversion = "0.1.0"\n');
  assert.equal(await messages(ws.root, one.file), "");

  // A package directory is added: its Cargo.toml collides, then the directory is removed.
  const three = ws.crate("org/three", "org-one");
  assert.match(await messages(ws.root, one.file), /crate library name collides with .*org\/three/);
  fs.rmSync(three.dir, { recursive: true });
  ws.crates.pop();
  ws.cargo();
  assert.equal(await messages(ws.root, one.file), "");

  // The package.json of another package changes its name, which the crate index carries.
  json(path.join(two.dir, "package.json"), { name: "@-/org.__two", type: "module" });
  write(
    path.join(one.dir, "Cargo.toml"),
    '[package]\nname = "org-one"\nversion = "0.1.0"\n\n[dependencies]\norg-two.workspace = true\n',
  );
  assert.match(await messages(ws.root, one.file), /org-two is private to/);
  json(path.join(two.dir, "package.json"), { name: "@-/org.two", type: "module" });
  assert.doesNotMatch(await messages(ws.root, one.file), /private to/);

  // The root Cargo.toml loses the workspace dependency.
  write(path.join(ws.root, "Cargo.toml"), "[workspace]\nmembers = []\n");
  assert.match(await messages(ws.root, one.file), /workspace dependency org-two is missing/);
  ws.cargo();
  assert.doesNotMatch(await messages(ws.root, one.file), /missing from root/);

  // The root config reports a stray Cargo.toml, even in a directory the package walk skips.
  write(path.join(ws.root, "packages/@asset/readme.txt"), "assets\n");
  assert.doesNotMatch(await messages(ws.root, root), /must sit beside/);
  write(
    path.join(ws.root, "packages/@asset/Cargo.toml"),
    '[package]\nname = "stray"\nversion = "0.0.0"\n',
  );
  assert.match(await messages(ws.root, root), /must sit beside package\.json/);
  fs.rmSync(path.join(ws.root, "packages/@asset/Cargo.toml"));
  assert.doesNotMatch(await messages(ws.root, root), /must sit beside/);

  // The root config also sees a package added or removed.
  write(path.join(ws.root, "packages/org/four/Cargo.toml"), '[package]\nname = "org-four"\n');
  assert.match(await messages(ws.root, root), /packages\/org\/four\/Cargo\.toml: Cargo\.toml with \[package\] must sit beside/);
});

test("within a turn a trusted scan is reused even after an edit, and the next turn sees it", async () => {
  const ws = workspace();
  const one = ws.crate("org/one");
  const context = { text: "" };
  await turn();
  const snapshot = call(ws.root, one.file, context);
  json(path.join(one.dir, "package.json"), { name: "@-/org.renamed", type: "module" });
  assert.equal(call(ws.root, one.file, context), snapshot);
  await turn();
  const next = call(ws.root, one.file, context);
  assert.notEqual(next, snapshot);
  assert.deepEqual(
    next.packages.map((p) => p.name),
    ["@-/org.renamed"],
  );
});

test("Oxlint collects one workspace scan for a whole run", () => {
  const require = createRequire(import.meta.url);
  const binary = path.join(path.dirname(require.resolve("oxlint/package.json")), "bin/oxlint");
  const src = (file) => fileURLToPath(new URL(`../npm/eslint-plugin-flatcap/src/${file}`, import.meta.url));
  const ws = workspace();
  const files = [];
  for (let index = 0; index < 24; index++) {
    const crate = ws.crate(`org/crate${index}`);
    for (let n = 0; n < 5; n++) files.push(write(path.join(crate.dir, `file${n}.ts`), "export {};\n"));
  }
  const out = path.join(ws.root, "stats.json");
  const probe = write(
    path.join(ws.root, "probe-plugin.mjs"),
    `import fs from "node:fs";
import plugin from ${JSON.stringify(src("index.js"))};
import { stats } from ${JSON.stringify(src("scan.js"))};
process.on("exit", () => fs.writeFileSync(${JSON.stringify(out)}, JSON.stringify(stats)));
export default plugin;
`,
  );
  const config = json(path.join(ws.root, ".oxlintrc.json"), {
    jsPlugins: [{ name: "flatcap", specifier: probe }],
    rules: { "flatcap/package-manifest": "error" },
  });
  const result = spawnSync(binary, ["-c", config, path.join(ws.root, "packages")], {
    cwd: ws.root,
    encoding: "utf8",
  });
  assert.equal(result.status, 0, result.stdout + result.stderr);
  const counted = JSON.parse(fs.readFileSync(out, "utf8"));
  assert.equal(counted.collects, 1, JSON.stringify(counted));
  assert.ok(counted.checks < files.length, `${JSON.stringify(counted)} for ${files.length} files`);
});

test("an import target behind a symlinked directory still cannot leave its package", async () => {
  const ws = workspace();
  const outside = ws.plain("org/outside");
  const inner = ws.plain("org/inner");
  json(path.join(inner.dir, "package.json"), {
    name: inner.name,
    type: "module",
    imports: { "#secret": "./linked/+.ts", "#own": "./+.ts" },
    exports: { ".": "./+.ts" },
  });
  fs.symlinkSync(outside.dir, path.join(inner.dir, "linked"));
  assert.match(await messages(ws.root, inner.file), /imports\[#secret\] escapes its package/);
  assert.doesNotMatch(await messages(ws.root, inner.file), /#own/);
});
